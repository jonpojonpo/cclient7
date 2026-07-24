//! A streaming markdown renderer for the terminal.
//!
//! The constraint that shapes this module: tokens arrive a few characters at a
//! time from an SSE stream, and we want output on screen immediately rather
//! than after the message completes. So the renderer is a line-oriented state
//! machine — it buffers only up to the next newline, renders that line against
//! carried block state, and emits it.
//!
//! Two constructs can't be rendered from a single line and are buffered until
//! they end: tables (column widths need every row) and fenced code (the
//! closing fence determines the box). Everything else streams.
//!
//! Inline styling is resolved into styled *words* before layout rather than
//! into a pre-coloured string. Wrapping a string that already contains SGR
//! escapes means measuring around them and re-opening styles after each break;
//! carrying style alongside the text makes both fall out for free.

use super::highlight::{self, Carry};
use super::theme::*;
use super::{display_width, truncate};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link: bool,
}

/// One display word: a run of non-whitespace, possibly spanning style changes
/// (`un**bold**ing` is a single word with three runs).
#[derive(Debug, Default)]
struct Word(Vec<(String, Style)>);

impl Word {
    fn width(&self) -> usize {
        self.0.iter().map(|(s, _)| display_width(s)).sum()
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(|(s, _)| s.is_empty())
    }

    fn render(&self, theme: &Theme, base: Rgb, out: &mut String) {
        for (text, st) in &self.0 {
            out.push_str(&sgr_for(*st, theme, base));
            out.push_str(text);
            out.push_str(RESET);
        }
    }
}

fn sgr_for(st: Style, theme: &Theme, base: Rgb) -> String {
    let mut s = String::new();
    if st.code {
        // Inline code gets a background chip; it must win over other styles or
        // the chip edges end up mismatched.
        s.push_str(&theme.code_bg.bg().to_string());
        s.push_str(&theme.accent2.fg().to_string());
        return s;
    }
    let colour = if st.link {
        theme.accent2
    } else if st.bold {
        base.mix(theme.accent, 0.35)
    } else if st.strike {
        theme.muted
    } else {
        base
    };
    s.push_str(&colour.fg().to_string());
    if st.bold {
        s.push_str(BOLD);
    }
    if st.italic {
        s.push_str(ITALIC);
    }
    if st.strike {
        s.push_str(STRIKE);
    }
    if st.link {
        s.push_str(UNDER);
    }
    s
}

// ---------------------------------------------------------------------------
// Inline parsing
// ---------------------------------------------------------------------------

/// Split inline markdown into styled words.
///
/// Deliberately forgiving: an unclosed `**` renders as literal asterisks
/// rather than swallowing the rest of the message, because half-written
/// emphasis is the normal state of a streaming token.
fn parse_inline(src: &str) -> Vec<Word> {
    let ch: Vec<char> = src.chars().collect();
    let mut st = Style::default();
    let mut words: Vec<Word> = Vec::new();
    let mut cur = Word::default();
    let mut i = 0usize;

    // Append text to the current word, merging into the last run when the
    // style is unchanged so we don't emit one SGR per character.
    fn push_text(cur: &mut Word, text: &str, st: Style) {
        match cur.0.last_mut() {
            Some((buf, last)) if *last == st => buf.push_str(text),
            _ => cur.0.push((text.to_string(), st)),
        }
    }

    while i < ch.len() {
        let c = ch[i];

        if c.is_whitespace() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }

        // Escapes: `\*` is a literal asterisk.
        if c == '\\' && i + 1 < ch.len() {
            push_text(&mut cur, &ch[i + 1].to_string(), st);
            i += 2;
            continue;
        }

        // Inline code spans win over every other marker, so `` `**x**` ``
        // renders the asterisks literally.
        if c == '`' && !st.code {
            if let Some(end) = find(&ch, i + 1, "`") {
                let mut code_st = st;
                code_st.code = true;
                let inner: String = ch[i + 1..end].iter().collect();
                // Pad so the background chip doesn't touch the glyphs.
                push_text(&mut cur, &format!(" {inner} "), code_st);
                i = end + 1;
                continue;
            }
        }

        // Links: [text](url). The URL is dropped from the flow and appended in
        // parentheses only when it carries information the text doesn't.
        if c == '[' {
            if let Some(close) = find(&ch, i + 1, "]") {
                if ch.get(close + 1) == Some(&'(') {
                    if let Some(paren) = find(&ch, close + 2, ")") {
                        let text: String = ch[i + 1..close].iter().collect();
                        let url: String = ch[close + 2..paren].iter().collect();
                        let mut link_st = st;
                        link_st.link = true;
                        let label = if text.is_empty() { url.clone() } else { text };
                        for (n, w) in label.split_whitespace().enumerate() {
                            if n > 0 {
                                words.push(std::mem::take(&mut cur));
                            }
                            push_text(&mut cur, w, link_st);
                        }
                        if !url.is_empty() && !label.contains(&url) {
                            words.push(std::mem::take(&mut cur));
                            let u = Style {
                                italic: true,
                                ..Default::default()
                            };
                            push_text(&mut cur, &format!("({})", truncate(&url, 60)), u);
                        }
                        i = paren + 1;
                        continue;
                    }
                }
            }
        }

        // Emphasis markers, longest first so `***` doesn't parse as `*` + `**`.
        let mut consumed = false;
        for (marker, len) in [
            ("***", 3usize),
            ("~~", 2),
            ("**", 2),
            ("__", 2),
            ("*", 1),
            ("_", 1),
        ] {
            if !starts_at(&ch, i, marker) {
                continue;
            }
            let open = !st_flag(st, marker);
            // `_` inside a word is snake_case, not emphasis. Only applies when
            // opening; a closing underscore legitimately follows a letter.
            if open && (marker == "_" || marker == "__") {
                let prev_wordy = i > 0 && (ch[i - 1].is_alphanumeric() || ch[i - 1] == '_');
                if prev_wordy {
                    continue;
                }
            }
            if open {
                // An opening marker must be followed by content (CommonMark's
                // left-flanking rule), and must actually close later on this
                // line. Without the second check, partially-streamed `**bold`
                // would swallow the rest of the message; without the first,
                // the `*` arm of `**x` matches its own second asterisk and
                // renders an empty span.
                match ch.get(i + len) {
                    None => continue,
                    Some(next) if next.is_whitespace() => continue,
                    _ => {}
                }
                match find(&ch, i + len, marker) {
                    None => continue,
                    Some(close) if close == i + len => continue,
                    _ => {}
                }
            }
            match marker {
                "***" => {
                    st.bold = !st.bold;
                    st.italic = !st.italic;
                }
                "~~" => st.strike = !st.strike,
                "**" | "__" => st.bold = !st.bold,
                _ => st.italic = !st.italic,
            }
            i += len;
            consumed = true;
            break;
        }
        if consumed {
            continue;
        }

        push_text(&mut cur, &c.to_string(), st);
        i += 1;
    }

    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Whether `marker` is currently open, so a second occurrence closes it.
fn st_flag(st: Style, marker: &str) -> bool {
    match marker {
        "***" => st.bold && st.italic,
        "~~" => st.strike,
        "**" | "__" => st.bold,
        _ => st.italic,
    }
}

fn starts_at(ch: &[char], i: usize, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    i + p.len() <= ch.len() && ch[i..i + p.len()] == p[..]
}

fn find(ch: &[char], from: usize, pat: &str) -> Option<usize> {
    let p: Vec<char> = pat.chars().collect();
    if p.is_empty() || ch.len() < p.len() || from > ch.len() - p.len() {
        return None;
    }
    (from..=ch.len() - p.len()).find(|&i| ch[i..i + p.len()] == p[..])
}

/// Greedily wrap styled words into lines of at most `width` cells.
fn layout(words: &[Word], width: usize, indent: &str, theme: &Theme, base: Rgb) -> Vec<String> {
    let ind_w = display_width(indent);
    let avail = width.saturating_sub(ind_w).max(8);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_w = 0usize;

    for w in words {
        let ww = w.width();
        if line_w > 0 && line_w + 1 + ww > avail {
            lines.push(format!("{indent}{line}"));
            line = String::new();
            line_w = 0;
        }
        if line_w > 0 {
            line.push(' ');
            line_w += 1;
        }
        w.render(theme, base, &mut line);
        line_w += ww;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(format!("{indent}{line}"));
    }
    lines
}

// ---------------------------------------------------------------------------
// Block state machine
// ---------------------------------------------------------------------------

#[derive(PartialEq, Eq, Debug)]
enum Block {
    Normal,
    Fence,
    Table,
}

pub struct Renderer {
    theme: Theme,
    width: usize,
    /// Base colour for prose; callers set this to distinguish assistant text
    /// from thinking summaries or tool output.
    base: Rgb,
    buf: String,
    block: Block,
    fence_lang: String,
    fence_marker: String,
    carry: Carry,
    table: Vec<Vec<String>>,
}

impl Renderer {
    pub fn new(theme: Theme, width: usize) -> Renderer {
        Renderer {
            base: theme.assistant,
            theme,
            width: width.max(20),
            buf: String::new(),
            block: Block::Normal,
            fence_lang: String::new(),
            fence_marker: String::new(),
            carry: Carry::None,
            table: Vec::new(),
        }
    }

    pub fn with_base(mut self, base: Rgb) -> Renderer {
        self.base = base;
        self
    }

    /// Render a whole string in one shot. Convenience for non-streaming call
    /// sites (help text, tool results, `/` command output).
    pub fn render_all(theme: Theme, width: usize, src: &str) -> String {
        let mut r = Renderer::new(theme, width);
        let mut out = r.push(src);
        out.push_str(&r.finish());
        out
    }

    /// Feed a chunk of markdown. Returns whatever became renderable.
    ///
    /// A chunk may end mid-line, mid-word, or even mid-UTF-8-character as far
    /// as the caller is concerned; only complete lines are emitted.
    pub fn push(&mut self, chunk: &str) -> String {
        self.buf.push_str(chunk);
        let mut out = String::new();
        while let Some(nl) = self.buf.find('\n') {
            let line: String = self.buf[..nl].trim_end_matches('\r').to_string();
            self.buf.drain(..=nl);
            out.push_str(&self.line(&line));
        }
        out
    }

    /// Flush trailing partial content and close any open block.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            out.push_str(&self.line(&line));
        }
        if self.block == Block::Table {
            out.push_str(&self.flush_table());
        }
        if self.block == Block::Fence {
            // The model stopped mid-block. Close the box so the frame isn't
            // left dangling across the rest of the session.
            out.push_str(&self.fence_bottom());
            self.block = Block::Normal;
            self.carry = Carry::None;
        }
        out
    }

    /// Usable width inside the terminal. One cell is held back so a full-width
    /// box never triggers the terminal's own soft wrap.
    fn inner_width(&self) -> usize {
        self.width.saturating_sub(1)
    }

    fn fence_top(&self, lang: &str) -> String {
        let t = &self.theme;
        let w = self.inner_width();
        let label = if lang.is_empty() { "text" } else { lang };
        let label = truncate(label, w.saturating_sub(6));
        // "╭─ " + label + " " is four cells plus the label.
        let dashes = w.saturating_sub(display_width(&label) + 4);
        format!(
            "{}╭─ {}{label}{} {}{}\n",
            t.muted.fg(),
            t.accent.fg(),
            t.muted.fg(),
            "─".repeat(dashes),
            RESET
        )
    }

    fn fence_bottom(&self) -> String {
        let t = &self.theme;
        format!(
            "{}╰{}{}\n",
            t.muted.fg(),
            "─".repeat(self.inner_width().saturating_sub(1)),
            RESET
        )
    }

    fn line(&mut self, raw: &str) -> String {
        let t = self.theme;

        // --- inside a fenced code block -----------------------------------
        if self.block == Block::Fence {
            let trimmed = raw.trim_start();
            if trimmed.starts_with(&self.fence_marker)
                && trimmed
                    .trim_end()
                    .chars()
                    .all(|c| c == self.fence_marker.as_bytes()[0] as char)
            {
                self.block = Block::Normal;
                self.carry = Carry::None;
                return self.fence_bottom();
            }
            let lang = self.fence_lang.clone();
            // Clip to the box, but advance the lexer's carry over the *whole*
            // line: a block comment opened past the right edge still has to
            // colour the lines that follow.
            let mut carry_after = self.carry;
            let _ = highlight::tokenize(raw, &lang, &mut carry_after);
            let inner = self.inner_width().saturating_sub(2);
            let shown = truncate(raw, inner);
            let mut carry_shown = self.carry;
            let body = highlight::highlight(&shown, &lang, &mut carry_shown, &t);
            self.carry = carry_after;
            let pad = inner.saturating_sub(display_width(&shown));
            return format!(
                "{}│{} {}{}{}\n",
                t.muted.fg(),
                t.code_bg.bg(),
                body,
                t.code_bg.bg(),
                " ".repeat(pad) + RESET
            );
        }

        // --- table accumulation -------------------------------------------
        let is_table_row = raw.trim_start().starts_with('|');
        if self.block == Block::Table && !is_table_row {
            let flushed = self.flush_table();
            return flushed + &self.line(raw);
        }
        if is_table_row {
            self.block = Block::Table;
            self.table.push(split_row(raw));
            return String::new();
        }

        // --- fence open ----------------------------------------------------
        let trimmed = raw.trim_start();
        for marker in ["```", "~~~"] {
            if let Some(rest) = trimmed.strip_prefix(marker) {
                self.fence_marker = marker.to_string();
                self.fence_lang = rest.trim().to_string();
                self.block = Block::Fence;
                self.carry = Carry::None;
                let lang = self.fence_lang.clone();
                return self.fence_top(&lang);
            }
        }

        // --- horizontal rule ----------------------------------------------
        let squished: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if squished.len() >= 3
            && (squished.chars().all(|c| c == '-')
                || squished.chars().all(|c| c == '*')
                || squished.chars().all(|c| c == '_'))
        {
            return format!(
                "{}\n",
                gradient(&t, &"─".repeat(self.width.saturating_sub(1)))
            );
        }

        // --- headings -------------------------------------------------------
        if let Some(hashes) = trimmed.strip_prefix('#') {
            let level = 1 + hashes.chars().take_while(|c| *c == '#').count();
            let text = hashes.trim_start_matches('#').trim();
            if level <= 6 && (text.is_empty() || hashes.starts_with(' ') || hashes.starts_with('#'))
            {
                return self.heading(level, text);
            }
        }

        // --- blockquote -----------------------------------------------------
        if let Some(rest) = trimmed.strip_prefix('>') {
            let words = parse_inline(rest.trim_start());
            let bar = format!("{}▌{} ", t.accent3.fg(), RESET);
            let lines = layout(&words, self.width, "", &t, t.muted);
            return lines.iter().map(|l| format!("{bar}{l}\n")).collect();
        }

        // --- lists -----------------------------------------------------------
        let indent_cols = raw.len() - trimmed.len();
        let depth = (indent_cols / 2).min(4);
        if let Some((bullet, rest)) = list_item(trimmed) {
            let marker = match bullet {
                ListKind::Unordered => ["●", "◆", "▸", "·", "∙"][depth].to_string(),
                ListKind::Ordered(n) => format!("{n}."),
                ListKind::TaskOpen => "☐".to_string(),
                ListKind::TaskDone => "☑".to_string(),
            };
            let colour = match bullet {
                ListKind::TaskDone => t.ok,
                ListKind::TaskOpen => t.warn,
                _ => t.accent,
            };
            let pad = "  ".repeat(depth);
            let head = format!("{pad}{}{marker}{} ", colour.fg(), RESET);
            let cont = " ".repeat(display_width(&pad) + display_width(&marker) + 1);
            let words = parse_inline(rest);
            let lines = layout(&words, self.width, "", &t, self.base);
            let mut out = String::new();
            for (n, l) in lines.iter().enumerate() {
                if n == 0 {
                    out.push_str(&format!("{head}{l}\n"));
                } else {
                    out.push_str(&format!("{cont}{l}\n"));
                }
            }
            return out;
        }

        // --- blank line -------------------------------------------------------
        if trimmed.is_empty() {
            return "\n".to_string();
        }

        // --- paragraph ---------------------------------------------------------
        let words = parse_inline(trimmed);
        let base = self.base;
        layout(&words, self.width, "", &t, base)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect()
    }

    fn heading(&self, level: usize, text: &str) -> String {
        let t = self.theme;
        let mut out = String::new();
        match level {
            1 => {
                // H1 gets full banner treatment when it fits, because a chat
                // transcript benefits from one unmistakable anchor per topic.
                let b = super::ascii::banner(text, &t);
                if b.first().is_some_and(|row| display_width(row) < self.width) {
                    for row in b {
                        out.push_str(&row);
                        out.push('\n');
                    }
                    return out;
                }
                out.push_str(&format!(
                    "{}{}\n",
                    gradient(&t, &text.to_uppercase()),
                    RESET
                ));
                out.push_str(&format!(
                    "{}\n",
                    gradient(&t, &"━".repeat(display_width(text).min(self.width)))
                ));
            }
            2 => {
                out.push_str(&format!("{BOLD}{}{RESET}\n", gradient(&t, text)));
                out.push_str(&format!(
                    "{}{}{}\n",
                    t.muted.fg(),
                    "─".repeat(display_width(text).min(self.width)),
                    RESET
                ));
            }
            3 => out.push_str(&format!("{}{BOLD}{}{RESET}\n", t.accent.fg(), text)),
            _ => out.push_str(&format!("{}{BOLD}{}{RESET}\n", t.accent3.fg(), text)),
        }
        out
    }

    /// Render the buffered table and reset table state.
    fn flush_table(&mut self) -> String {
        let rows = std::mem::take(&mut self.table);
        self.block = Block::Normal;
        if rows.is_empty() {
            return String::new();
        }
        let t = self.theme;

        // A row of only dashes/colons is the header separator, not data.
        let sep_at = rows.iter().position(|r| {
            !r.is_empty()
                && r.iter().all(|c| {
                    let c = c.trim();
                    !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
                })
        });

        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        if cols == 0 {
            return String::new();
        }

        let data: Vec<&Vec<String>> = rows
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != sep_at)
            .map(|(_, r)| r)
            .collect();

        // Natural widths first.
        let mut w = vec![0usize; cols];
        for r in &data {
            for (i, cell) in r.iter().enumerate() {
                w[i] = w[i].max(display_width(cell.trim()));
            }
        }
        // Borders and padding: "│ " before each column, " " after, "│" at the
        // end — three cells per column plus one.
        let chrome = 3 * cols + 1;
        let available = self.width.saturating_sub(chrome);

        if available < cols {
            // No width left for even one cell per column. A box here would
            // overflow no matter how cells are sized, so drop the borders and
            // emit the rows as plain wrapped text.
            return self.table_as_text(&data, sep_at.is_some());
        }
        fit_columns(&mut w, available);

        let rule = |l: &str, m: &str, r: &str| {
            let mid: Vec<String> = w.iter().map(|x| "─".repeat(x + 2)).collect();
            format!("{}{l}{}{r}{}\n", t.muted.fg(), mid.join(m), RESET)
        };

        let mut out = rule("╭", "┬", "╮");
        let header_rows = if sep_at.is_some() { 1 } else { 0 };
        for (i, r) in data.iter().enumerate() {
            let is_header = i < header_rows;
            let mut line = format!("{}│{RESET}", t.muted.fg());
            for (c, width) in w.iter().enumerate() {
                let cell = r.get(c).map(|s| s.trim()).unwrap_or("");
                let cell = truncate(cell, *width);
                let pad = width.saturating_sub(display_width(&cell));
                let colour = if is_header { t.accent } else { self.base };
                let bold = if is_header { BOLD } else { "" };
                line.push_str(&format!(
                    " {bold}{}{cell}{RESET}{} {}│{RESET}",
                    colour.fg(),
                    " ".repeat(pad),
                    t.muted.fg()
                ));
            }
            out.push_str(&line);
            out.push('\n');
            if is_header && i + 1 == header_rows {
                out.push_str(&rule("├", "┼", "┤"));
            }
        }
        out.push_str(&rule("╰", "┴", "╯"));
        out
    }

    /// Fallback for terminals too narrow to box: one wrapped line per row.
    fn table_as_text(&self, data: &[&Vec<String>], has_header: bool) -> String {
        let t = self.theme;
        let mut out = String::new();
        for (i, row) in data.iter().enumerate() {
            let colour = if has_header && i == 0 {
                t.accent
            } else {
                self.base
            };
            let joined = row.iter().map(|c| c.trim()).collect::<Vec<_>>().join(" · ");
            for line in super::wrap(&joined, self.width) {
                out.push_str(&format!("{}{line}{}\n", colour.fg(), RESET));
            }
        }
        out
    }
}

/// Shrink column widths to fit `available` cells.
///
/// Proportional shrinking is the obvious approach and is wrong: it clips a
/// narrow column that already fits in order to save a wide one that does not.
/// Instead every column keeps its natural width if that is at or below an
/// equal share, and the columns that exceed their share divide what is left.
fn fit_columns(w: &mut [usize], available: usize) {
    let cols = w.len();
    if cols == 0 || w.iter().sum::<usize>() <= available {
        return;
    }
    let fair = available / cols;
    let fixed: usize = w.iter().filter(|x| **x <= fair).sum();
    let greedy: Vec<usize> = (0..cols).filter(|i| w[*i] > fair).collect();
    let greedy_total: usize = greedy.iter().map(|i| w[*i]).sum();
    let mut budget = available.saturating_sub(fixed);

    for (n, i) in greedy.iter().enumerate() {
        // Give the last column the exact remainder so integer division does
        // not silently lose cells.
        let share = if n + 1 == greedy.len() {
            budget
        } else {
            (w[*i] as f64 / greedy_total.max(1) as f64 * budget as f64).floor() as usize
        };
        w[*i] = share.max(1);
        budget = budget.saturating_sub(w[*i]);
    }

    // Rounding can still leave the total a cell or two over; trim the widest.
    while w.iter().sum::<usize>() > available {
        let widest = (0..cols).max_by_key(|i| w[*i]).unwrap_or(0);
        if w[widest] <= 1 {
            break;
        }
        w[widest] -= 1;
    }
}

enum ListKind {
    Unordered,
    Ordered(u32),
    TaskOpen,
    TaskDone,
}

fn list_item(s: &str) -> Option<(ListKind, &str)> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(m) {
            if let Some(r) = rest.strip_prefix("[ ] ") {
                return Some((ListKind::TaskOpen, r));
            }
            if let Some(r) = rest
                .strip_prefix("[x] ")
                .or_else(|| rest.strip_prefix("[X] "))
            {
                return Some((ListKind::TaskDone, r));
            }
            return Some((ListKind::Unordered, rest));
        }
    }
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() <= 3 {
        let rest = &s[digits.len()..];
        for m in [". ", ") "] {
            if let Some(r) = rest.strip_prefix(m) {
                return Some((ListKind::Ordered(digits.parse().unwrap_or(1)), r));
            }
        }
    }
    None
}

/// Split a `| a | b |` row into cells, tolerating missing outer pipes.
fn split_row(raw: &str) -> Vec<String> {
    let s = raw.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    let s = s.strip_suffix('|').unwrap_or(s);
    s.split('|').map(|c| c.trim().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::tests_support::strip_ansi;

    fn render(src: &str) -> String {
        strip_ansi(&Renderer::render_all(Theme::default_theme(), 60, src))
    }

    fn words_text(src: &str) -> String {
        parse_inline(src)
            .iter()
            .map(|w| w.0.iter().map(|(s, _)| s.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn plain_paragraph_survives_round_trip() {
        assert_eq!(render("hello world\n").trim_end(), "hello world");
    }

    #[test]
    fn emphasis_markers_are_removed_from_output() {
        assert_eq!(
            words_text("**bold** and *em* and ~~gone~~"),
            "bold and em and gone"
        );
    }

    #[test]
    fn unclosed_emphasis_is_rendered_literally() {
        // Mid-stream text constantly looks like this; swallowing the rest of
        // the line would make the whole message vanish.
        assert_eq!(words_text("a **partial"), "a **partial");
    }

    #[test]
    fn snake_case_underscores_are_not_emphasis() {
        assert_eq!(
            words_text("call some_long_name now"),
            "call some_long_name now"
        );
    }

    #[test]
    fn escaped_markers_are_literal() {
        assert_eq!(words_text(r"\*not em\*"), "*not em*");
    }

    #[test]
    fn inline_code_suppresses_inner_markers() {
        assert!(words_text("`**x**`").contains("**x**"));
    }

    #[test]
    fn links_render_label_and_url() {
        let t = words_text("see [docs](https://example.com)");
        assert!(t.contains("docs"), "{t}");
        assert!(t.contains("example.com"), "{t}");
    }

    #[test]
    fn link_url_is_not_repeated_when_it_is_the_label() {
        let t = words_text("[https://example.com](https://example.com)");
        assert_eq!(t.matches("example.com").count(), 1, "{t}");
    }

    #[test]
    fn headings_render_their_text() {
        assert!(render("### Section\n").contains("Section"));
        assert!(render("## Two\n").contains("Two"));
    }

    #[test]
    fn code_fence_is_boxed_and_closed() {
        let out = render("```rust\nlet x = 1;\n```\n");
        assert!(out.contains("rust"), "{out}");
        assert!(out.contains("let x = 1;"), "{out}");
        assert!(out.contains('╭') && out.contains('╰'), "{out}");
    }

    #[test]
    fn unterminated_fence_is_closed_on_finish() {
        let out = render("```go\nfmt.Println()\n");
        assert!(
            out.contains('╰'),
            "open fence must be closed by finish(): {out}"
        );
    }

    #[test]
    fn every_line_of_a_code_block_is_the_same_width() {
        // The box only looks like a box if the borders and the padded content
        // lines agree; they were two cells apart before this was pinned down.
        let src = "```rust\nlet x = 1;\nlet much_longer_line = compute(a, b, c);\n```\n";
        let out = strip_ansi(&Renderer::render_all(Theme::default_theme(), 60, src));
        let widths: Vec<usize> = out.lines().map(display_width).collect();
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "ragged box: {widths:?}"
        );
        assert!(widths[0] <= 60);
    }

    #[test]
    fn code_lines_wider_than_the_terminal_are_clipped_to_the_box() {
        let src = format!("```rust\nlet x = \"{}\";\n```\n", "y".repeat(300));
        let out = strip_ansi(&Renderer::render_all(Theme::default_theme(), 50, &src));
        for line in out.lines() {
            assert!(
                display_width(line) <= 50,
                "overflow: {}",
                display_width(line)
            );
        }
    }

    #[test]
    fn a_comment_opened_past_the_right_edge_still_colours_later_lines() {
        // Clipping is a display concern; the lexer must still see the whole
        // line or the rest of the block loses its highlighting.
        let mut r = Renderer::new(Theme::default_theme(), 30);
        let mut out = r.push("```c\n");
        out.push_str(&r.push(&format!("code(); {} /* open\n", "x".repeat(60))));
        out.push_str(&r.push("still inside the comment\n"));
        let plain = strip_ansi(&out);
        assert!(plain.contains("still inside"), "{plain}");
        out.push_str(&r.finish());
    }

    #[test]
    fn fence_content_is_not_treated_as_markdown() {
        let out = render("```md\n# not a heading\n- not a list\n```\n");
        assert!(out.contains("# not a heading"), "{out}");
        assert!(out.contains("- not a list"), "{out}");
    }

    #[test]
    fn lists_get_bullets_and_task_boxes() {
        let out = render("- one\n- [ ] todo\n- [x] done\n1. first\n");
        assert!(out.contains('●'), "{out}");
        assert!(out.contains('☐'), "{out}");
        assert!(out.contains('☑'), "{out}");
        assert!(out.contains("1."), "{out}");
    }

    #[test]
    fn blockquotes_get_a_bar() {
        assert!(render("> quoted\n").contains('▌'));
    }

    #[test]
    fn tables_are_boxed_with_a_header_rule() {
        let out = render("| a | b |\n|---|---|\n| 1 | 2 |\n\n");
        assert!(
            out.contains('╭') && out.contains('┼') && out.contains('╯'),
            "{out}"
        );
        assert!(out.contains('a') && out.contains('2'), "{out}");
        // The dashed separator row must not be rendered as data.
        assert!(!out.contains("---"), "{out}");
    }

    #[test]
    fn table_is_flushed_by_finish_without_a_trailing_blank_line() {
        let out = render("| a |\n|---|\n| 1 |");
        assert!(out.contains('╰'), "{out}");
    }

    #[test]
    fn table_wider_than_terminal_is_shrunk() {
        let wide = format!("| {} | {} |\n|---|---|\n", "x".repeat(80), "y".repeat(80));
        let out = strip_ansi(&Renderer::render_all(Theme::default_theme(), 40, &wide));
        for line in out.lines() {
            assert!(display_width(line) <= 40, "line overflows: {line:?}");
        }
    }

    #[test]
    fn horizontal_rules_render() {
        assert!(render("---\n").contains('─'));
        assert!(render("***\n").contains('─'));
    }

    #[test]
    fn long_paragraphs_wrap_within_width() {
        let src = "word ".repeat(60);
        let out = strip_ansi(&Renderer::render_all(
            Theme::default_theme(),
            40,
            &format!("{src}\n"),
        ));
        for line in out.lines() {
            assert!(display_width(line) <= 40, "line overflows: {line:?}");
        }
    }

    #[test]
    fn streaming_in_tiny_chunks_matches_one_shot() {
        // The core streaming guarantee. If this drifts, output depends on the
        // network's chunk boundaries, which is the worst kind of bug to chase.
        let src = "# Title\n\nSome **bold** text and `code`.\n\n\
                   - a\n- b\n\n```rust\nfn f() {}\n```\n\n| x | y |\n|---|---|\n| 1 | 2 |\n\n";
        let one_shot = Renderer::render_all(Theme::default_theme(), 60, src);

        for chunk_size in [1usize, 2, 3, 7, 17] {
            let mut r = Renderer::new(Theme::default_theme(), 60);
            let mut streamed = String::new();
            let chars: Vec<char> = src.chars().collect();
            for piece in chars.chunks(chunk_size) {
                streamed.push_str(&r.push(&piece.iter().collect::<String>()));
            }
            streamed.push_str(&r.finish());
            assert_eq!(streamed, one_shot, "drift at chunk size {chunk_size}");
        }
    }

    #[test]
    fn renderer_never_panics_on_adversarial_input() {
        let nasties = [
            "```",
            "```\n```",
            "|",
            "||||",
            "|---|",
            "#",
            "######",
            "#######x",
            "- ",
            "> ",
            "***",
            "[",
            "[]()",
            "[a](",
            "`",
            "``",
            "~~~",
            "\\",
            "> > nested",
            "1.",
            "999999999999. x",
            "\u{0}\u{1}",
            "日本語 **太字**",
        ];
        for n in nasties {
            let _ = Renderer::render_all(Theme::default_theme(), 40, n);
            let _ = Renderer::render_all(Theme::default_theme(), 40, &format!("{n}\n"));
        }
    }

    #[test]
    fn narrow_terminals_do_not_underflow() {
        for w in [1usize, 2, 5, 10, 20] {
            let _ = Renderer::render_all(
                Theme::default_theme(),
                w,
                "# hi\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nsome text\n",
            );
        }
    }
}

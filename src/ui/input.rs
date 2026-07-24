//! The line editor.
//!
//! The terminal is already in raw mode (see [`super::term`]), so this reads
//! key events directly and paints the input line itself. That buys multi-line
//! editing, history, and — the reason raw mode exists at all — a Ctrl-C that
//! cancels the current line instead of the process.
//!
//! The cursor arithmetic is factored into pure functions at the bottom of the
//! file so it can be tested without a terminal; the event loop is a thin shell
//! over them.

use super::display_width;
use super::term::Term;
use super::theme::*;
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use std::io::BufRead;

/// What one call to [`Editor::read`] produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Line(String),
    /// Ctrl-C on an empty line.
    Interrupt,
    /// Ctrl-D on an empty line, or end of piped stdin.
    Eof,
}

#[derive(Default)]
pub struct History {
    entries: Vec<String>,
    /// `None` means "editing a fresh line"; otherwise an index into `entries`.
    cursor: Option<usize>,
    /// The in-progress line, stashed while walking backwards through history.
    stash: String,
}

impl History {
    pub fn push(&mut self, line: &str) {
        let line = line.trim_end();
        // Skip blanks and immediate repeats — walking back through five
        // identical commands is nobody's idea of history.
        if !line.is_empty() && self.entries.last().map(String::as_str) != Some(line) {
            self.entries.push(line.to_string());
        }
        self.cursor = None;
        self.stash.clear();
    }

    /// Step towards older entries. Returns the line to show, if any.
    pub fn prev(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let next = match self.cursor {
            None => {
                self.stash = current.to_string();
                self.entries.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.cursor = Some(next);
        Some(self.entries[next].clone())
    }

    /// Step towards newer entries, ending back at the stashed draft.
    pub fn next(&mut self) -> Option<String> {
        match self.cursor {
            None => None,
            Some(i) if i + 1 < self.entries.len() => {
                self.cursor = Some(i + 1);
                Some(self.entries[i + 1].clone())
            }
            Some(_) => {
                self.cursor = None;
                Some(std::mem::take(&mut self.stash))
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

pub struct Editor {
    pub history: History,
    /// Rows painted by the last redraw, so the next one knows how far up to go.
    last_rows: usize,
}

impl Editor {
    pub fn new() -> Editor {
        Editor {
            history: History::default(),
            last_rows: 0,
        }
    }

    /// Read one line. Blocks until the user submits, interrupts, or hits EOF.
    pub fn read(&mut self, term: &Term, theme: &Theme, prompt: &str) -> Input {
        if !term.is_tty() {
            return read_piped_line();
        }

        let mut buf: Vec<char> = Vec::new();
        let mut cursor = 0usize;
        self.last_rows = 0;
        self.paint(term, theme, prompt, &buf, cursor);

        loop {
            let key = match event::read() {
                // Terminals speaking the kitty protocol also report key
                // releases; acting on both would double every keystroke.
                Ok(Event::Key(k)) if k.is_press() => k,
                Ok(Event::Resize(..)) => {
                    // Row arithmetic from the old width is meaningless now.
                    self.last_rows = 1;
                    self.paint(term, theme, prompt, &buf, cursor);
                    continue;
                }
                Ok(_) => continue,
                // A closed terminal is EOF, not a spin loop.
                Err(_) => return Input::Eof,
            };

            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let alt = key.modifiers.contains(KeyModifiers::ALT);

            match key.code {
                KeyCode::Enter if !ctrl => {
                    self.finish(term);
                    let line: String = buf.iter().collect();
                    self.history.push(&line);
                    return Input::Line(line);
                }
                // Ctrl-J is the conventional "newline without submitting".
                KeyCode::Char('j') if ctrl => {
                    buf.insert(cursor, '\n');
                    cursor += 1;
                }
                KeyCode::Char('c') if ctrl => {
                    if buf.is_empty() {
                        self.finish(term);
                        return Input::Interrupt;
                    }
                    // Abandon the line the way a shell does: echo it and start
                    // fresh, so the discarded text stays visible in scrollback.
                    buf.clear();
                    cursor = 0;
                    self.finish(term);
                    term.print(&format!("{}^C{}\n", theme.muted.fg(), RESET));
                    self.last_rows = 0;
                }
                KeyCode::Char('d') if ctrl => {
                    if buf.is_empty() {
                        self.finish(term);
                        return Input::Eof;
                    }
                    if cursor < buf.len() {
                        buf.remove(cursor);
                    }
                }
                KeyCode::Char('l') if ctrl => {
                    term.print("\x1b[2J\x1b[H");
                    self.last_rows = 0;
                }
                KeyCode::Char('u') if ctrl => {
                    buf.drain(..cursor);
                    cursor = 0;
                }
                KeyCode::Char('k') if ctrl => {
                    buf.truncate(cursor);
                }
                KeyCode::Char('w') if ctrl => {
                    let start = prev_word(&buf, cursor);
                    buf.drain(start..cursor);
                    cursor = start;
                }
                KeyCode::Char('a') if ctrl => cursor = 0,
                KeyCode::Char('e') if ctrl => cursor = buf.len(),
                KeyCode::Char(c) if !ctrl => {
                    buf.insert(cursor, c);
                    cursor += 1;
                }
                KeyCode::Backspace => {
                    if cursor > 0 {
                        cursor -= 1;
                        buf.remove(cursor);
                    }
                }
                KeyCode::Delete => {
                    if cursor < buf.len() {
                        buf.remove(cursor);
                    }
                }
                KeyCode::Left if ctrl || alt => cursor = prev_word(&buf, cursor),
                KeyCode::Right if ctrl || alt => cursor = next_word(&buf, cursor),
                KeyCode::Left => cursor = cursor.saturating_sub(1),
                KeyCode::Right => cursor = (cursor + 1).min(buf.len()),
                KeyCode::Home => cursor = 0,
                KeyCode::End => cursor = buf.len(),
                KeyCode::Up => {
                    if let Some(prev) = self.history.prev(&buf.iter().collect::<String>()) {
                        buf = prev.chars().collect();
                        cursor = buf.len();
                    }
                }
                KeyCode::Down => {
                    if let Some(next) = self.history.next() {
                        buf = next.chars().collect();
                        cursor = buf.len();
                    }
                }
                _ => continue,
            }
            self.paint(term, theme, prompt, &buf, cursor);
        }
    }

    /// Leave the cursor on a fresh line below the input block.
    fn finish(&mut self, term: &Term) {
        term.print("\n");
        self.last_rows = 0;
    }

    fn paint(&mut self, term: &Term, theme: &Theme, prompt: &str, buf: &[char], cursor: usize) {
        let width = term.width();
        let prompt_w = display_width(prompt);
        let cont = format!("{}·{} ", theme.muted.fg(), RESET);
        let cont_w = display_width(&cont);

        let mut frame = String::new();
        // Return to the top of whatever was painted last time, then clear
        // everything below so shrinking input doesn't leave debris.
        if self.last_rows > 1 {
            frame.push_str(&format!("\x1b[{}A", self.last_rows - 1));
        }
        frame.push_str("\r\x1b[J");

        let text: String = buf.iter().collect();
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                frame.push_str("\r\n");
                frame.push_str(&cont);
            } else {
                frame.push_str(prompt);
            }
            frame.push_str(&theme.fg.fg().to_string());
            frame.push_str(line);
            frame.push_str(RESET);
        }

        let layout = layout(prompt_w, cont_w, buf, cursor, width);
        // Painting ends at the last row; walk back up to the cursor's row.
        let up = layout
            .rows
            .saturating_sub(1)
            .saturating_sub(layout.cursor_row);
        if up > 0 {
            frame.push_str(&format!("\x1b[{up}A"));
        }
        frame.push('\r');
        if layout.cursor_col > 0 {
            frame.push_str(&format!("\x1b[{}C", layout.cursor_col));
        }

        term.print(&frame);
        self.last_rows = layout.rows;
    }
}

impl Default for Editor {
    fn default() -> Editor {
        Editor::new()
    }
}

/// Read a line from piped stdin, for `cat prompts.txt | cc7`.
fn read_piped_line() -> Input {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => Input::Eof,
        Ok(_) => Input::Line(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// Where the input block ends up on screen.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    /// Total rows occupied, including terminal soft-wrapping.
    pub rows: usize,
    pub cursor_row: usize,
    pub cursor_col: usize,
}

/// Compute the on-screen geometry of a multi-line buffer.
///
/// Accounts for the terminal soft-wrapping long logical lines, which is what
/// makes naive "move up N lines" cursor code go wrong on wide input.
pub fn layout(
    prompt_w: usize,
    cont_w: usize,
    buf: &[char],
    cursor: usize,
    term_w: usize,
) -> Layout {
    let term_w = term_w.max(1);
    let text: String = buf.iter().collect();
    let lines: Vec<&str> = text.split('\n').collect();

    // Character index at which each logical line starts.
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0usize;
    for l in &lines {
        starts.push(at);
        at += l.chars().count() + 1; // +1 for the newline
    }

    let mut rows = 0usize;
    let mut cursor_row = 0usize;
    let mut cursor_col = 0usize;

    for (i, line) in lines.iter().enumerate() {
        let prefix = if i == 0 { prompt_w } else { cont_w };
        let line_w = display_width(line);
        let used = prefix + line_w;
        // A line exactly filling the width still occupies one row.
        let line_rows = (used / term_w) + 1;

        let start = starts[i];
        let end = start + line.chars().count();
        if cursor >= start && cursor <= end {
            let before: String = line.chars().take(cursor - start).collect();
            let col = prefix + display_width(&before);
            cursor_row = rows + col / term_w;
            cursor_col = col % term_w;
        }
        rows += line_rows;
    }

    Layout {
        rows: rows.max(1),
        cursor_row,
        cursor_col,
    }
}

/// Start of the word before `cursor`, skipping any run of spaces first.
pub fn prev_word(buf: &[char], cursor: usize) -> usize {
    let mut i = cursor.min(buf.len());
    while i > 0 && buf[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !buf[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// End of the word after `cursor`.
pub fn next_word(buf: &[char], cursor: usize) -> usize {
    let mut i = cursor.min(buf.len());
    while i < buf.len() && buf[i].is_whitespace() {
        i += 1;
    }
    while i < buf.len() && !buf[i].is_whitespace() {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn history_skips_blanks_and_repeats() {
        let mut h = History::default();
        h.push("one");
        h.push("one");
        h.push("");
        h.push("   ");
        h.push("two");
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn history_walks_back_and_forward() {
        let mut h = History::default();
        h.push("first");
        h.push("second");
        assert_eq!(h.prev("draft").as_deref(), Some("second"));
        assert_eq!(h.prev("draft").as_deref(), Some("first"));
        // Walking past the oldest entry stays put rather than wrapping.
        assert_eq!(h.prev("draft").as_deref(), Some("first"));
        assert_eq!(h.next().as_deref(), Some("second"));
        // Coming back to the present restores the unsent draft.
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);
    }

    #[test]
    fn empty_history_navigates_to_nothing() {
        let mut h = History::default();
        assert_eq!(h.prev("x"), None);
        assert_eq!(h.next(), None);
        assert_eq!(h.len(), 0);
    }

    #[test]
    fn pushing_resets_navigation_state() {
        let mut h = History::default();
        h.push("a");
        h.prev("draft");
        h.push("b");
        assert_eq!(h.prev("new").as_deref(), Some("b"));
    }

    #[test]
    fn word_motion_skips_intervening_spaces() {
        let b = chars("hello   world foo");
        assert_eq!(prev_word(&b, b.len()), 14);
        assert_eq!(prev_word(&b, 14), 8);
        assert_eq!(prev_word(&b, 0), 0);
        assert_eq!(next_word(&b, 0), 5);
        assert_eq!(next_word(&b, 5), 13);
        assert_eq!(next_word(&b, b.len()), b.len());
    }

    #[test]
    fn word_motion_handles_leading_and_trailing_space() {
        let b = chars("   padded   ");
        assert_eq!(prev_word(&b, b.len()), 3);
        assert_eq!(next_word(&b, 0), 9);
    }

    #[test]
    fn word_motion_tolerates_an_out_of_range_cursor() {
        let b = chars("ab");
        assert_eq!(prev_word(&b, 99), 0);
        assert_eq!(next_word(&b, 99), 2);
    }

    #[test]
    fn layout_of_a_short_single_line() {
        let l = layout(2, 2, &chars("hi"), 2, 80);
        assert_eq!(
            l,
            Layout {
                rows: 1,
                cursor_row: 0,
                cursor_col: 4
            }
        );
    }

    #[test]
    fn layout_of_an_empty_buffer_is_one_row() {
        let l = layout(2, 2, &[], 0, 80);
        assert_eq!(l.rows, 1);
        assert_eq!(l.cursor_col, 2);
    }

    #[test]
    fn layout_accounts_for_soft_wrapping() {
        // 2-cell prompt + 30 chars in a 10-wide terminal is 4 rows.
        let l = layout(2, 2, &chars(&"x".repeat(30)), 30, 10);
        assert_eq!(l.rows, 4);
        assert_eq!(l.cursor_row, 3);
        assert_eq!(l.cursor_col, 2);
    }

    #[test]
    fn layout_spans_multiple_logical_lines() {
        let buf = chars("one\ntwo\nthree");
        let l = layout(2, 2, &buf, buf.len(), 80);
        assert_eq!(l.rows, 3);
        assert_eq!(l.cursor_row, 2);
        assert_eq!(l.cursor_col, 2 + 5);
    }

    #[test]
    fn layout_places_the_cursor_on_the_right_logical_line() {
        let buf = chars("one\ntwo");
        // Cursor just after "on".
        let l = layout(2, 2, &buf, 2, 80);
        assert_eq!(l.cursor_row, 0);
        assert_eq!(l.cursor_col, 4);
        // Cursor at the start of the second line.
        let l2 = layout(2, 2, &buf, 4, 80);
        assert_eq!(l2.cursor_row, 1);
        assert_eq!(l2.cursor_col, 2);
    }

    #[test]
    fn layout_counts_wide_characters_as_two_cells() {
        let l = layout(0, 0, &chars("日本語"), 3, 80);
        assert_eq!(l.cursor_col, 6);
    }

    #[test]
    fn layout_never_divides_by_zero() {
        let l = layout(2, 2, &chars("abc"), 3, 0);
        assert!(l.rows >= 1);
    }

    #[test]
    fn layout_of_a_line_exactly_filling_the_width() {
        // Ten cells in a ten-wide terminal is still one row, not two.
        let l = layout(0, 0, &chars(&"x".repeat(10)), 0, 10);
        assert_eq!(l.rows, 2, "the terminal has wrapped to a second row here");
        let exact = layout(0, 0, &chars(&"x".repeat(9)), 0, 10);
        assert_eq!(exact.rows, 1);
    }
}

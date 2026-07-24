//! Terminal presentation: colour, lettering, markdown, chrome, line editing.

pub mod art_cmd;
pub mod ascii;
pub mod chrome;
pub mod highlight;
pub mod input;
pub mod markdown;
pub mod term;
pub mod theme;

/// Approximate rendered width of `s` in terminal cells, ignoring ANSI.
///
/// This is not a full Unicode width table — pulling one in for a chat client
/// is not worth the dependency. It covers what actually shows up in model
/// output: CJK and emoji are double-width, combining marks and zero-width
/// joiners are zero, everything else is one.
pub fn display_width(s: &str) -> usize {
    let mut w = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip the escape sequence; CSI ends at the first alphabetic byte.
            for c2 in chars.by_ref() {
                if c2.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        w += char_width(c);
    }
    w
}

fn char_width(c: char) -> usize {
    let cp = c as u32;
    match cp {
        // Control characters occupy no cells.
        0..=0x1f | 0x7f => 0,
        // Combining marks, ZWJ/ZWNJ, variation selectors.
        0x0300..=0x036f | 0x200b..=0x200f | 0xfe00..=0xfe0f | 0x1ab0..=0x1aff | 0x20d0..=0x20f0 => {
            0
        }
        // Wide: CJK, Hangul, Kana, fullwidth forms, most emoji blocks.
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x1fa70..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

/// Word-wrap plain (ANSI-free) text to `width` cells.
///
/// Words longer than `width` are hard-split rather than allowed to overflow,
/// which matters for URLs and long identifiers.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![s.to_string()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;

    for word in s.split(' ') {
        let ww = display_width(word);
        if cur_w > 0 && cur_w + 1 + ww > width {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        if ww > width {
            // Hard-split an over-long word across as many lines as it needs.
            for ch in word.chars() {
                let cw = char_width(ch);
                if cur_w + cw > width {
                    lines.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
            continue;
        }
        if cur_w > 0 {
            cur.push(' ');
            cur_w += 1;
        }
        cur.push_str(word);
        cur_w += ww;
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Truncate to `width` cells, appending an ellipsis when anything was cut.
pub fn truncate(s: &str, width: usize) -> String {
    if display_width(s) <= width {
        return s.to_string();
    }
    if width <= 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = char_width(c);
        if w + cw > width - 1 {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// Terminal size, falling back to a sane default when not a TTY (piped output,
/// CI). 100 columns is wide enough that wrapped prose still reads well.
pub fn term_size() -> (usize, usize) {
    crossterm::terminal::size()
        .map(|(w, h)| (w as usize, h as usize))
        .unwrap_or((100, 30))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_ignores_ansi() {
        assert_eq!(display_width("\x1b[31mred\x1b[0m"), 3);
        assert_eq!(display_width("\x1b[38;2;1;2;3mx\x1b[0m"), 1);
    }

    #[test]
    fn width_counts_wide_and_zero_width_chars() {
        assert_eq!(display_width("日本"), 4);
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width("ab"), 2);
    }

    #[test]
    fn wrap_respects_width() {
        let lines = wrap("the quick brown fox jumps", 10);
        for l in &lines {
            assert!(display_width(l) <= 10, "{l:?} is too wide");
        }
        assert_eq!(lines.join(" "), "the quick brown fox jumps");
    }

    #[test]
    fn wrap_hard_splits_overlong_words() {
        let lines = wrap("supercalifragilistic", 5);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(display_width(l) <= 5);
        }
        assert_eq!(lines.concat(), "supercalifragilistic");
    }

    #[test]
    fn wrap_of_empty_input_yields_one_empty_line() {
        assert_eq!(wrap("", 10), vec![String::new()]);
    }

    #[test]
    fn wrap_with_zero_width_does_not_hang() {
        assert_eq!(wrap("abc", 0), vec!["abc".to_string()]);
    }

    #[test]
    fn truncate_fits_within_width() {
        assert_eq!(truncate("hello", 10), "hello");
        let t = truncate("hello world", 8);
        assert!(display_width(&t) <= 8);
        assert!(t.ends_with('…'));
        assert_eq!(truncate("hello", 1), "…");
    }
}

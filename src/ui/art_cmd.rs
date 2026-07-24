//! The `/art` and `/banner` commands.
//!
//! Argument parsing lives here rather than in the command dispatcher so it can
//! be tested directly, and so the "what did I actually draw" caption is
//! generated from the same values that were used to draw it.

use super::ascii::{self, Art, ART_KINDS};
use super::theme::{Theme, RESET};

/// A parsed `/art` invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub kind: Art,
    pub seed: u64,
    pub height: usize,
}

/// Parse `/art` arguments: `[kind] [seed]`, both optional and order-tolerant.
///
/// `fallback_seed` supplies randomness when the user did not name one, so
/// repeated `/art` calls differ. Anything unrecognised is ignored rather than
/// rejected — this is a toy command and an error message would be worse than a
/// picture.
pub fn parse(args: &str, fallback_seed: u64) -> Request {
    let mut kind = None;
    let mut seed = None;
    let mut height = 14usize;

    for token in args.split_whitespace() {
        if let Some(k) = Art::by_name(token) {
            kind = Some(k);
        } else if let Ok(n) = token.parse::<u64>() {
            // A bare number is a seed, unless a seed was already given, in
            // which case it is a height — `/art julia 42 20`.
            if seed.is_none() {
                seed = Some(n);
            } else {
                height = (n as usize).clamp(1, 60);
            }
        }
    }

    let seed = seed.unwrap_or(fallback_seed);
    Request {
        kind: kind.unwrap_or_else(|| Art::pick(seed)),
        seed,
        height,
    }
}

/// Render an `/art` request, ending with a caption naming the kind and seed so
/// the picture can be reproduced.
pub fn render(req: Request, theme: &Theme, width: usize) -> String {
    let mut out = String::from("\n");
    for row in ascii::art(
        req.kind,
        width.saturating_sub(1),
        req.height,
        req.seed,
        theme,
    ) {
        out.push_str(&row);
        out.push('\n');
    }
    let caption = format!("  /art {} {}", req.kind.name(), req.seed);
    out.push_str(&format!(
        "{}{}{}\n\n",
        theme.muted.fg(),
        super::truncate(&caption, width),
        RESET
    ));
    out
}

/// Render `/banner <text>`, falling back to a gradient word when the block
/// letters would not fit.
pub fn banner(text: &str, theme: &Theme, width: usize) -> String {
    let text = text.trim();
    if text.is_empty() {
        return format!("{}  usage: /banner <text>{}\n", theme.muted.fg(), RESET);
    }
    let rows = ascii::banner(text, theme);
    let fits = rows
        .first()
        .is_some_and(|r| super::display_width(r) <= width);
    let mut out = String::from("\n");
    if fits {
        for row in rows {
            out.push_str(&row);
            out.push('\n');
        }
    } else {
        out.push_str(&super::theme::gradient(theme, &text.to_uppercase()));
        out.push('\n');
    }
    out.push('\n');
    out
}

/// The names accepted by `/art`, for help text and error messages.
pub fn kind_names() -> String {
    ART_KINDS
        .iter()
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::display_width;
    use crate::ui::theme::tests_support::strip_ansi;

    fn th() -> Theme {
        Theme::default_theme()
    }

    #[test]
    fn empty_arguments_still_produce_a_request() {
        let r = parse("", 7);
        assert_eq!(r.seed, 7);
        assert_ne!(r.kind, Art::Schizo, "the random pick excludes schizo");
    }

    #[test]
    fn a_named_kind_is_honoured() {
        assert_eq!(parse("julia", 1).kind, Art::Julia);
        assert_eq!(parse("SCHIZO", 1).kind, Art::Schizo);
    }

    #[test]
    fn a_bare_number_is_the_seed() {
        let r = parse("plasma 99", 1);
        assert_eq!(r.kind, Art::Plasma);
        assert_eq!(r.seed, 99);
    }

    #[test]
    fn argument_order_does_not_matter() {
        assert_eq!(parse("99 plasma", 1), parse("plasma 99", 1));
    }

    #[test]
    fn a_second_number_sets_the_height_and_is_clamped() {
        assert_eq!(parse("flow 1 20", 0).height, 20);
        assert_eq!(parse("flow 1 9999", 0).height, 60);
        assert_eq!(parse("flow 1 0", 0).height, 1);
    }

    #[test]
    fn unknown_tokens_are_ignored_rather_than_rejected() {
        let r = parse("banana julia sausage", 5);
        assert_eq!(r.kind, Art::Julia);
        assert_eq!(r.seed, 5);
    }

    #[test]
    fn rendered_art_fits_the_terminal_and_names_its_seed() {
        for w in [20usize, 40, 120] {
            let out = render(parse("plasma 42 6", 0), &th(), w);
            let plain = strip_ansi(&out);
            for line in plain.lines() {
                assert!(display_width(line) <= w, "overflow at width {w}: {line:?}");
            }
            assert!(plain.contains("/art plasma 42"), "caption missing: {plain}");
        }
    }

    #[test]
    fn the_caption_reproduces_the_picture() {
        let first = render(parse("julia 1234", 0), &th(), 60);
        let again = render(parse("julia 1234", 999), &th(), 60);
        assert_eq!(first, again, "the printed caption must be enough to redraw");
    }

    #[test]
    fn banner_renders_and_degrades_gracefully() {
        let wide = strip_ansi(&banner("HI", &th(), 100));
        assert_eq!(wide.trim_matches('\n').lines().count(), 5);

        // Too narrow for block letters: fall back rather than overflow.
        let narrow = strip_ansi(&banner("LONGWORD", &th(), 10));
        for line in narrow.lines() {
            assert!(display_width(line) <= 10, "{line:?}");
        }
        assert!(narrow.contains("LONGWORD"));
    }

    #[test]
    fn banner_with_no_text_explains_itself() {
        assert!(strip_ansi(&banner("   ", &th(), 80)).contains("usage"));
    }

    #[test]
    fn every_art_kind_is_named_in_the_help_string() {
        let names = kind_names();
        for (n, _) in ART_KINDS {
            assert!(names.contains(n), "{n} missing from the help string");
        }
    }

    #[test]
    fn every_kind_renders_at_every_reasonable_width() {
        for (name, _) in ART_KINDS {
            for w in [10usize, 40, 100] {
                let out = render(parse(&format!("{name} 3 4"), 0), &th(), w);
                for line in strip_ansi(&out).lines() {
                    assert!(
                        display_width(line) <= w,
                        "{name} overflowed at {w}: {line:?}"
                    );
                }
            }
        }
    }
}

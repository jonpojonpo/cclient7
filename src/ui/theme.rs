//! Truecolor palettes.
//!
//! Every visible surface pulls its colours from a [`Theme`], so a new palette
//! is a data change rather than a code change. Colours are stored as raw RGB
//! and emitted as 24-bit SGR sequences; terminals that only speak 256 colours
//! degrade on their own, which looks acceptable and costs us nothing.

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Rgb {
        Rgb(
            ((v >> 16) & 0xff) as u8,
            ((v >> 8) & 0xff) as u8,
            (v & 0xff) as u8,
        )
    }

    /// Linear blend towards `other`. `t` is clamped to `0.0..=1.0`.
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(f(self.0, other.0), f(self.1, other.1), f(self.2, other.2))
    }

    /// Scale brightness. Values above 1.0 saturate rather than wrap.
    pub fn scale(self, k: f32) -> Rgb {
        let f = |a: u8| ((a as f32 * k).round()).clamp(0.0, 255.0) as u8;
        Rgb(f(self.0), f(self.1), f(self.2))
    }

    pub fn fg(self) -> Sgr {
        Sgr { c: self, bg: false }
    }

    pub fn bg(self) -> Sgr {
        Sgr { c: self, bg: true }
    }
}

/// A colour that knows how to print itself as an SGR escape.
pub struct Sgr {
    c: Rgb,
    bg: bool,
}

impl fmt::Display for Sgr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lead = if self.bg { 48 } else { 38 };
        write!(f, "\x1b[{};2;{};{};{}m", lead, self.c.0, self.c.1, self.c.2)
    }
}

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const ITALIC: &str = "\x1b[3m";
pub const UNDER: &str = "\x1b[4m";
pub const STRIKE: &str = "\x1b[9m";

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub name: &'static str,
    /// Body text.
    pub fg: Rgb,
    /// De-emphasised text: timestamps, hints, box chrome.
    pub muted: Rgb,
    /// Primary brand colour — banner, prompt, user attribution.
    pub accent: Rgb,
    /// Secondary brand colour. `accent -> accent2` drives every gradient.
    pub accent2: Rgb,
    /// Third stop, used by three-stop ramps and the art engine.
    pub accent3: Rgb,
    pub ok: Rgb,
    pub warn: Rgb,
    pub err: Rgb,
    /// Assistant prose.
    pub assistant: Rgb,
    /// Thinking / reasoning summaries.
    pub thinking: Rgb,
    /// Code block background. Kept close to the terminal default so blocks
    /// read as inset rather than as a separate window.
    pub code_bg: Rgb,
    pub code_fg: Rgb,
    pub kw: Rgb,
    pub str_: Rgb,
    pub num: Rgb,
    pub comment: Rgb,
    pub func: Rgb,
    pub typ: Rgb,
    pub punct: Rgb,
}

pub const THEMES: &[Theme] = &[
    Theme {
        name: "vapor",
        fg: Rgb::hex(0xe8e3f0),
        muted: Rgb::hex(0x6b5f85),
        accent: Rgb::hex(0xff5fd2),
        accent2: Rgb::hex(0x5fe3ff),
        accent3: Rgb::hex(0xb45fff),
        ok: Rgb::hex(0x5fffaf),
        warn: Rgb::hex(0xffd75f),
        err: Rgb::hex(0xff5f7a),
        assistant: Rgb::hex(0xdcd3ee),
        thinking: Rgb::hex(0x8a7bb0),
        code_bg: Rgb::hex(0x1a1526),
        code_fg: Rgb::hex(0xd8d0e8),
        kw: Rgb::hex(0xff5fd2),
        str_: Rgb::hex(0x9dffb0),
        num: Rgb::hex(0xffb85f),
        comment: Rgb::hex(0x5f5478),
        func: Rgb::hex(0x5fe3ff),
        typ: Rgb::hex(0xc79fff),
        punct: Rgb::hex(0x8f84a8),
    },
    Theme {
        name: "matrix",
        fg: Rgb::hex(0xc8ffd4),
        muted: Rgb::hex(0x2f6b40),
        accent: Rgb::hex(0x00ff5f),
        accent2: Rgb::hex(0x006b2f),
        accent3: Rgb::hex(0x7dff9f),
        ok: Rgb::hex(0x00ff5f),
        warn: Rgb::hex(0xd7ff00),
        err: Rgb::hex(0xff3355),
        assistant: Rgb::hex(0xa8f5bd),
        thinking: Rgb::hex(0x4d8f60),
        code_bg: Rgb::hex(0x081108),
        code_fg: Rgb::hex(0xb5f0c2),
        kw: Rgb::hex(0x5fff87),
        str_: Rgb::hex(0xd7ff87),
        num: Rgb::hex(0xafff00),
        comment: Rgb::hex(0x2f5f3a),
        func: Rgb::hex(0x87ffd7),
        typ: Rgb::hex(0x5fd7af),
        punct: Rgb::hex(0x4f8f5f),
    },
    Theme {
        name: "ember",
        fg: Rgb::hex(0xf5e6da),
        muted: Rgb::hex(0x8a6650),
        accent: Rgb::hex(0xff7a2f),
        accent2: Rgb::hex(0xffd23f),
        accent3: Rgb::hex(0xff3d5a),
        ok: Rgb::hex(0x9fdf4f),
        warn: Rgb::hex(0xffd23f),
        err: Rgb::hex(0xff3d5a),
        assistant: Rgb::hex(0xf0ddcc),
        thinking: Rgb::hex(0xa87a5f),
        code_bg: Rgb::hex(0x1e1310),
        code_fg: Rgb::hex(0xecd9c8),
        kw: Rgb::hex(0xff7a2f),
        str_: Rgb::hex(0xd7d76f),
        num: Rgb::hex(0xffb347),
        comment: Rgb::hex(0x6f5344),
        func: Rgb::hex(0xffd23f),
        typ: Rgb::hex(0xff9e64),
        punct: Rgb::hex(0x9a7862),
    },
    Theme {
        name: "ice",
        fg: Rgb::hex(0xdfeaf5),
        muted: Rgb::hex(0x54708a),
        accent: Rgb::hex(0x4fc3ff),
        accent2: Rgb::hex(0xa8e0ff),
        accent3: Rgb::hex(0x7f8fff),
        ok: Rgb::hex(0x5fe0c0),
        warn: Rgb::hex(0xffd98a),
        err: Rgb::hex(0xff6b8a),
        assistant: Rgb::hex(0xd2e2f0),
        thinking: Rgb::hex(0x6f8aa8),
        code_bg: Rgb::hex(0x0f1620),
        code_fg: Rgb::hex(0xcfdeeb),
        kw: Rgb::hex(0x7f9fff),
        str_: Rgb::hex(0x9fe0c0),
        num: Rgb::hex(0xffc98a),
        comment: Rgb::hex(0x4a6076),
        func: Rgb::hex(0x4fc3ff),
        typ: Rgb::hex(0xa8c8ff),
        punct: Rgb::hex(0x74889c),
    },
    Theme {
        name: "mono",
        fg: Rgb::hex(0xdadada),
        muted: Rgb::hex(0x6a6a6a),
        accent: Rgb::hex(0xffffff),
        accent2: Rgb::hex(0x9a9a9a),
        accent3: Rgb::hex(0xc0c0c0),
        ok: Rgb::hex(0xd0d0d0),
        warn: Rgb::hex(0xb0b0b0),
        err: Rgb::hex(0xf0f0f0),
        assistant: Rgb::hex(0xcccccc),
        thinking: Rgb::hex(0x7a7a7a),
        code_bg: Rgb::hex(0x141414),
        code_fg: Rgb::hex(0xcccccc),
        kw: Rgb::hex(0xffffff),
        str_: Rgb::hex(0xb8b8b8),
        num: Rgb::hex(0xa8a8a8),
        comment: Rgb::hex(0x5a5a5a),
        func: Rgb::hex(0xe4e4e4),
        typ: Rgb::hex(0xcfcfcf),
        punct: Rgb::hex(0x8a8a8a),
    },
];

impl Theme {
    pub fn by_name(name: &str) -> Option<Theme> {
        THEMES
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .copied()
    }

    pub fn default_theme() -> Theme {
        THEMES[0]
    }

    /// Sample the accent ramp at `t` in `0.0..=1.0`.
    ///
    /// The ramp is three-stop (`accent -> accent3 -> accent2`) so gradients get
    /// a mid-tone instead of washing out through grey the way a two-stop RGB
    /// interpolation between complementary colours does.
    pub fn ramp(&self, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        if t < 0.5 {
            self.accent.mix(self.accent3, t * 2.0)
        } else {
            self.accent3.mix(self.accent2, (t - 0.5) * 2.0)
        }
    }
}

/// Paint `text` with the theme's accent ramp, one colour per character.
pub fn gradient(theme: &Theme, text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let n = chars.len().max(2) - 1;
    let mut out = String::with_capacity(text.len() * 20);
    for (i, ch) in chars.iter().enumerate() {
        out.push_str(&theme.ramp(i as f32 / n as f32).fg().to_string());
        out.push(*ch);
    }
    out.push_str(RESET);
    out
}

/// Test-only helpers shared across the `ui` modules.
#[cfg(test)]
pub mod tests_support {
    /// Drop CSI sequences so assertions can talk about visible characters.
    pub fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c2 in chars.by_ref() {
                    if c2.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::strip_ansi;
    use super::*;

    #[test]
    fn hex_roundtrip() {
        assert_eq!(Rgb::hex(0xff8000), Rgb(0xff, 0x80, 0x00));
    }

    #[test]
    fn mix_clamps_outside_unit_range() {
        let a = Rgb(0, 0, 0);
        let b = Rgb(100, 100, 100);
        assert_eq!(a.mix(b, -5.0), a);
        assert_eq!(a.mix(b, 5.0), b);
        assert_eq!(a.mix(b, 0.5), Rgb(50, 50, 50));
    }

    #[test]
    fn scale_saturates_instead_of_wrapping() {
        assert_eq!(Rgb(200, 200, 200).scale(4.0), Rgb(255, 255, 255));
    }

    #[test]
    fn ramp_hits_all_three_stops() {
        let t = Theme::default_theme();
        assert_eq!(t.ramp(0.0), t.accent);
        assert_eq!(t.ramp(0.5), t.accent3);
        assert_eq!(t.ramp(1.0), t.accent2);
    }

    #[test]
    fn gradient_of_empty_string_is_empty() {
        assert_eq!(gradient(&Theme::default_theme(), ""), "");
    }

    #[test]
    fn gradient_preserves_every_character() {
        let g = gradient(&Theme::default_theme(), "hello");
        let plain: String = strip_ansi(&g);
        assert_eq!(plain, "hello");
    }

    #[test]
    fn every_theme_has_a_unique_name() {
        let mut names: Vec<&str> = THEMES.iter().map(|t| t.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }

    #[test]
    fn lookup_is_case_insensitive() {
        assert!(Theme::by_name("VAPOR").is_some());
        assert!(Theme::by_name("nope").is_none());
    }
}

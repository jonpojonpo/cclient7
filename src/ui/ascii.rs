//! Banner lettering and the generative art engine.
//!
//! Two unrelated jobs live here because they share the same glyph-and-gradient
//! plumbing: a 5x5 block font for headline text, and a set of scalar-field
//! renderers that turn maths into coloured character soup.
//!
//! Every field renderer is deterministic given `(kind, width, height, seed)`.
//! That keeps `/art` reproducible — a seed printed in the caption is enough to
//! get the same picture back — and makes the whole module testable.

use super::theme::{Rgb, Theme, RESET};

// ---------------------------------------------------------------------------
// Block font
// ---------------------------------------------------------------------------

const GLYPH_W: usize = 5;
const GLYPH_H: usize = 5;

/// 5x5 bitmap font. `#` is ink, everything else is background.
#[rustfmt::skip]
const FONT: &[(char, [&str; GLYPH_H])] = &[
    ('A', [" ### ", "#   #", "#####", "#   #", "#   #"]),
    ('B', ["#### ", "#   #", "#### ", "#   #", "#### "]),
    ('C', [" ####", "#    ", "#    ", "#    ", " ####"]),
    ('D', ["#### ", "#   #", "#   #", "#   #", "#### "]),
    ('E', ["#####", "#    ", "#### ", "#    ", "#####"]),
    ('F', ["#####", "#    ", "#### ", "#    ", "#    "]),
    ('G', [" ####", "#    ", "#  ##", "#   #", " ####"]),
    ('H', ["#   #", "#   #", "#####", "#   #", "#   #"]),
    ('I', ["#####", "  #  ", "  #  ", "  #  ", "#####"]),
    ('J', ["#####", "   # ", "   # ", "#  # ", " ##  "]),
    ('K', ["#   #", "#  # ", "###  ", "#  # ", "#   #"]),
    ('L', ["#    ", "#    ", "#    ", "#    ", "#####"]),
    ('M', ["#   #", "## ##", "# # #", "#   #", "#   #"]),
    ('N', ["#   #", "##  #", "# # #", "#  ##", "#   #"]),
    ('O', [" ### ", "#   #", "#   #", "#   #", " ### "]),
    ('P', ["#### ", "#   #", "#### ", "#    ", "#    "]),
    ('Q', [" ### ", "#   #", "# # #", "#  # ", " ## #"]),
    ('R', ["#### ", "#   #", "#### ", "#  # ", "#   #"]),
    ('S', [" ####", "#    ", " ### ", "    #", "#### "]),
    ('T', ["#####", "  #  ", "  #  ", "  #  ", "  #  "]),
    ('U', ["#   #", "#   #", "#   #", "#   #", " ### "]),
    ('V', ["#   #", "#   #", "#   #", " # # ", "  #  "]),
    ('W', ["#   #", "#   #", "# # #", "## ##", "#   #"]),
    ('X', ["#   #", " # # ", "  #  ", " # # ", "#   #"]),
    ('Y', ["#   #", " # # ", "  #  ", "  #  ", "  #  "]),
    ('Z', ["#####", "   # ", "  #  ", " #   ", "#####"]),
    ('0', [" ### ", "#  ##", "# # #", "##  #", " ### "]),
    ('1', ["  #  ", " ##  ", "  #  ", "  #  ", "#####"]),
    ('2', [" ### ", "#   #", "   # ", "  #  ", "#####"]),
    ('3', ["#### ", "    #", " ### ", "    #", "#### "]),
    ('4', ["#  # ", "#  # ", "#####", "   # ", "   # "]),
    ('5', ["#####", "#    ", "#### ", "    #", "#### "]),
    ('6', [" ### ", "#    ", "#### ", "#   #", " ### "]),
    ('7', ["#####", "   # ", "  #  ", " #   ", " #   "]),
    ('8', [" ### ", "#   #", " ### ", "#   #", " ### "]),
    ('9', [" ### ", "#   #", " ####", "    #", " ### "]),
    ('.', ["     ", "     ", "     ", "     ", "  #  "]),
    ('-', ["     ", "     ", "#####", "     ", "     "]),
    ('/', ["    #", "   # ", "  #  ", " #   ", "#    "]),
    ('!', ["  #  ", "  #  ", "  #  ", "     ", "  #  "]),
    ('?', [" ### ", "#   #", "   # ", "     ", "  #  "]),
    (':', ["     ", "  #  ", "     ", "  #  ", "     "]),
    ('*', ["     ", "# # #", " ### ", "# # #", "     "]),
    ('+', ["     ", "  #  ", " ### ", "  #  ", "     "]),
    ('<', ["   # ", "  #  ", " #   ", "  #  ", "   # "]),
    ('>', [" #   ", "  #  ", "   # ", "  #  ", " #   "]),
    ('_', ["     ", "     ", "     ", "     ", "#####"]),
];

fn glyph(c: char) -> Option<&'static [&'static str; GLYPH_H]> {
    let up = c.to_ascii_uppercase();
    FONT.iter().find(|(k, _)| *k == up).map(|(_, g)| g)
}

/// Render `text` as block letters, painted with a horizontal accent gradient.
///
/// Unknown characters become blanks rather than being dropped, so the caller's
/// spacing survives. Returns one string per row, each already ANSI-terminated.
pub fn banner(text: &str, theme: &Theme) -> Vec<String> {
    let cells: Vec<Option<&[&str; GLYPH_H]>> = text
        .chars()
        .map(|c| if c == ' ' { None } else { glyph(c) })
        .collect();
    if cells.is_empty() {
        return Vec::new();
    }

    let total_w = cells.len() * (GLYPH_W + 1);
    let mut rows = Vec::with_capacity(GLYPH_H);

    for r in 0..GLYPH_H {
        let mut line = String::with_capacity(total_w * 24);
        let mut col = 0usize;
        for cell in &cells {
            for x in 0..GLYPH_W {
                let ink = cell.map(|g| g[r].as_bytes()[x] == b'#').unwrap_or(false);
                if ink {
                    // Bias the ramp downwards on lower rows so the banner reads
                    // as lit from the top rather than as flat colour columns.
                    let t = col as f32 / total_w.max(1) as f32;
                    let shade = 1.0 - (r as f32 / GLYPH_H as f32) * 0.35;
                    let c = theme.ramp(t).scale(shade);
                    line.push_str(&c.fg().to_string());
                    line.push('█');
                } else {
                    line.push(' ');
                }
                col += 1;
            }
            line.push(' ');
            col += 1;
        }
        line.push_str(RESET);
        rows.push(line);
    }
    rows
}

// ---------------------------------------------------------------------------
// Deterministic noise
// ---------------------------------------------------------------------------

/// xorshift64*. Small, fast, and good enough for pixels — not for crypto.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        // A zero state is a fixed point for xorshift, so fold it away.
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform in `0.0..1.0`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

/// Value noise with cosine interpolation. Cheap, tileable-ish, smooth enough
/// that flow fields built on it don't look like static.
fn hash2(x: i32, y: i32, seed: u64) -> f32 {
    let mut h = seed
        ^ (x as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (y as i64 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
    h ^= h >> 29;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 32;
    (h >> 40) as f32 / (1u32 << 24) as f32
}

fn smooth_noise(x: f32, y: f32, seed: u64) -> f32 {
    let xi = x.floor();
    let yi = y.floor();
    let fx = x - xi;
    let fy = y - yi;
    // Cosine easing gives C1 continuity, which matters when the gradient of
    // the field is used as a direction (flow fields) rather than a colour.
    let ux = (1.0 - (fx * std::f32::consts::PI).cos()) * 0.5;
    let uy = (1.0 - (fy * std::f32::consts::PI).cos()) * 0.5;
    let (xi, yi) = (xi as i32, yi as i32);
    let a = hash2(xi, yi, seed);
    let b = hash2(xi + 1, yi, seed);
    let c = hash2(xi, yi + 1, seed);
    let d = hash2(xi + 1, yi + 1, seed);
    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    top + (bot - top) * uy
}

fn fbm(x: f32, y: f32, seed: u64, octaves: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut freq = 1.0;
    let mut norm = 0.0;
    for o in 0..octaves {
        sum += smooth_noise(x * freq, y * freq, seed ^ (o as u64) << 17) * amp;
        norm += amp;
        amp *= 0.5;
        freq *= 2.0;
    }
    if norm > 0.0 {
        sum / norm
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Density ramps
// ---------------------------------------------------------------------------

/// Character ramps ordered light -> heavy. The renderer picks one per art kind;
/// the ramp is what makes the same scalar field read as smoke, as circuitry, or
/// as static.
pub const RAMPS: &[(&str, &str)] = &[
    ("blocks", " ░▒▓█"),
    ("classic", " .:-=+*#%@"),
    ("shade", " ·∙•○◍◉●"),
    ("wire", " ╴╵╷╶─│┼╬"),
    ("braille", " ⠁⠃⠇⠏⠟⠿⡿⣿"),
    ("runes", " ᛫ᛁᚨᚱᚦᛒᛗᛞ"),
    ("noise", " `'^\"~*%&$@"),
    ("geo", " ▁▂▃▄▅▆▇█"),
];

fn ramp_by_name(name: &str) -> Vec<char> {
    RAMPS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, r)| r.chars().collect())
        .unwrap_or_else(|| RAMPS[0].1.chars().collect())
}

// ---------------------------------------------------------------------------
// Art kinds
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Art {
    Plasma,
    Julia,
    Mandelbrot,
    Rule110,
    Flow,
    Truchet,
    Moire,
    Spiral,
    Life,
    Schizo,
}

pub const ART_KINDS: &[(&str, Art)] = &[
    ("plasma", Art::Plasma),
    ("julia", Art::Julia),
    ("mandelbrot", Art::Mandelbrot),
    ("rule110", Art::Rule110),
    ("flow", Art::Flow),
    ("truchet", Art::Truchet),
    ("moire", Art::Moire),
    ("spiral", Art::Spiral),
    ("life", Art::Life),
    ("schizo", Art::Schizo),
];

impl Art {
    pub fn by_name(name: &str) -> Option<Art> {
        ART_KINDS
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, a)| *a)
    }

    pub fn name(self) -> &'static str {
        ART_KINDS
            .iter()
            .find(|(_, a)| *a == self)
            .map(|(n, _)| *n)
            .unwrap_or("plasma")
    }

    /// Pick a kind pseudo-randomly from `seed`. Used when `/art` is called
    /// with no argument.
    pub fn pick(seed: u64) -> Art {
        // Schizo lives at the end of the table and is deliberately excluded
        // from the random pick — it is loud enough to be opt-in.
        let n = ART_KINDS.len() - 1;
        ART_KINDS[(seed % n as u64) as usize].1
    }

    fn ramp(self) -> &'static str {
        match self {
            Art::Plasma => "blocks",
            Art::Julia => "classic",
            Art::Mandelbrot => "classic",
            Art::Rule110 => "geo",
            Art::Flow => "braille",
            Art::Truchet => "wire",
            Art::Moire => "shade",
            Art::Spiral => "runes",
            Art::Life => "blocks",
            Art::Schizo => "noise",
        }
    }
}

/// A scalar field in `0.0..=1.0`, one value per cell, row-major.
struct Field {
    w: usize,
    v: Vec<f32>,
}

impl Field {
    fn new(w: usize, h: usize) -> Field {
        Field {
            w,
            v: vec![0.0; w * h],
        }
    }

    fn at(&self, x: usize, y: usize) -> f32 {
        self.v[y * self.w + x]
    }

    fn set(&mut self, x: usize, y: usize, val: f32) {
        self.v[y * self.w + x] = val.clamp(0.0, 1.0);
    }
}

/// Terminal cells are roughly twice as tall as they are wide. Multiplying the
/// y coordinate by this keeps circles round instead of egg-shaped.
const ASPECT: f32 = 2.0;

fn field(kind: Art, w: usize, h: usize, seed: u64) -> Field {
    let mut f = Field::new(w, h);
    let mut rng = Rng::new(seed);
    // Per-seed phase offsets, so two plasmas with different seeds don't just
    // look like the same picture shifted.
    let turn = std::f32::consts::TAU;
    let (p1, p2, p3) = (
        rng.next_f32() * turn,
        rng.next_f32() * turn,
        rng.next_f32() * turn,
    );

    match kind {
        Art::Plasma => {
            for y in 0..h {
                for x in 0..w {
                    let fx = x as f32 / w as f32 * 8.0;
                    let fy = y as f32 / h as f32 * 4.0;
                    let v = (fx + p1).sin()
                        + (fy * 1.7 + p2).cos()
                        + ((fx + fy) * 0.7 + p3).sin()
                        + ((fx * fx + fy * fy).sqrt() * 1.3).cos();
                    f.set(x, y, (v / 4.0 + 0.5).clamp(0.0, 1.0));
                }
            }
        }
        Art::Julia | Art::Mandelbrot => {
            let (cr, ci) = if kind == Art::Julia {
                // Sample the interesting band of the parameter plane; fully
                // random c usually lands in a dust cloud that renders as noise.
                (-0.8 + rng.next_f32() * 0.6, 0.10 + rng.next_f32() * 0.45)
            } else {
                (0.0, 0.0)
            };
            let max_iter = 60u32;
            for y in 0..h {
                for x in 0..w {
                    let zx0 = (x as f32 / w as f32 - 0.5) * 3.2;
                    let zy0 = (y as f32 / h as f32 - 0.5) * 3.2 / ASPECT * 2.0;
                    let (mut zx, mut zy, cx, cy) = if kind == Art::Julia {
                        (zx0, zy0, cr, ci)
                    } else {
                        (0.0, 0.0, zx0 - 0.5, zy0)
                    };
                    let mut i = 0;
                    while i < max_iter && zx * zx + zy * zy < 4.0 {
                        let t = zx * zx - zy * zy + cx;
                        zy = 2.0 * zx * zy + cy;
                        zx = t;
                        i += 1;
                    }
                    f.set(x, y, i as f32 / max_iter as f32);
                }
            }
        }
        Art::Rule110 => {
            // Elementary cellular automaton, one generation per row.
            let mut row: Vec<u8> = (0..w).map(|_| (rng.next_u64() & 1) as u8).collect();
            for y in 0..h {
                for (x, cell) in row.iter().enumerate() {
                    f.set(x, y, *cell as f32);
                }
                let mut next = vec![0u8; w];
                for x in 0..w {
                    let l = row[(x + w - 1) % w];
                    let c = row[x];
                    let r = row[(x + 1) % w];
                    let idx = (l << 2) | (c << 1) | r;
                    next[x] = (110u16 >> idx) as u8 & 1;
                }
                row = next;
            }
        }
        Art::Flow => {
            // Advect particles through a noise-derived vector field and count
            // deposits per cell — the classic "flow field" look.
            let mut acc = vec![0.0f32; w * h];
            let particles = (w * h / 3).max(200);
            for _ in 0..particles {
                let mut px = rng.next_f32() * w as f32;
                let mut py = rng.next_f32() * h as f32;
                for _ in 0..40 {
                    let ang = fbm(px * 0.06, py * 0.12, seed, 3) * std::f32::consts::TAU * 2.0;
                    px += ang.cos();
                    py += ang.sin() * 0.5;
                    if px < 0.0 || py < 0.0 || px >= w as f32 || py >= h as f32 {
                        break;
                    }
                    acc[py as usize * w + px as usize] += 1.0;
                }
            }
            let max = acc.iter().cloned().fold(1.0f32, f32::max);
            for y in 0..h {
                for x in 0..w {
                    // Log compression: raw deposit counts are extremely
                    // long-tailed and would render as a few bright dots.
                    let n = acc[y * w + x];
                    f.set(x, y, (1.0 + n).ln() / (1.0 + max).ln());
                }
            }
        }
        Art::Truchet => {
            for y in 0..h {
                for x in 0..w {
                    let tile = hash2((x / 2) as i32, (y / 2) as i32, seed);
                    let sub = ((x % 2) + (y % 2) * 2) as f32 / 3.0;
                    f.set(x, y, if tile > 0.5 { sub } else { 1.0 - sub });
                }
            }
        }
        Art::Moire => {
            let (ax, ay) = (w as f32 * 0.3, h as f32 * 0.5);
            let (bx, by) = (w as f32 * 0.7, h as f32 * 0.5);
            for y in 0..h {
                for x in 0..w {
                    let fy = y as f32 * ASPECT;
                    let d1 = ((x as f32 - ax).powi(2) + (fy - ay * ASPECT).powi(2)).sqrt();
                    let d2 = ((x as f32 - bx).powi(2) + (fy - by * ASPECT).powi(2)).sqrt();
                    let v = (d1 * 0.7 + p1).sin() * (d2 * 0.7 + p2).sin();
                    f.set(x, y, v * 0.5 + 0.5);
                }
            }
        }
        Art::Spiral => {
            let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
            let arms = 3.0 + (rng.below(4) as f32);
            for y in 0..h {
                for x in 0..w {
                    let dx = x as f32 - cx;
                    let dy = (y as f32 - cy) * ASPECT;
                    let r = (dx * dx + dy * dy).sqrt();
                    let a = dy.atan2(dx);
                    let v = (a * arms + r * 0.35 + p1).sin();
                    f.set(
                        x,
                        y,
                        (v * 0.5 + 0.5) * (1.0 - (r / w as f32).min(1.0) * 0.5),
                    );
                }
            }
        }
        Art::Life => {
            // Run Conway forward, then render the *age* of each cell so the
            // still frame shows history rather than a single sparse generation.
            let mut grid: Vec<u8> = (0..w * h)
                .map(|_| if rng.next_f32() < 0.35 { 1 } else { 0 })
                .collect();
            let mut age = vec![0.0f32; w * h];
            let gens = 24;
            for g in 0..gens {
                let mut next = vec![0u8; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let mut n = 0;
                        for dy in [h - 1, 0, 1] {
                            for dx in [w - 1, 0, 1] {
                                if dx == 0 && dy == 0 {
                                    continue;
                                }
                                n += grid[((y + dy) % h) * w + (x + dx) % w];
                            }
                        }
                        let alive = grid[y * w + x] == 1;
                        // Conway: survive on 2 or 3 neighbours, born on 3.
                        next[y * w + x] = u8::from(if alive { n == 2 || n == 3 } else { n == 3 });
                        if next[y * w + x] == 1 {
                            age[y * w + x] += (g + 1) as f32;
                        }
                    }
                }
                grid = next;
            }
            let max = age.iter().cloned().fold(1.0f32, f32::max);
            for y in 0..h {
                for x in 0..w {
                    f.set(x, y, age[y * w + x] / max);
                }
            }
        }
        Art::Schizo => {
            // Three uncorrelated fields multiplied and folded. The fold is what
            // produces the hard banding that makes this one look deranged
            // rather than merely busy.
            let a = field(Art::Plasma, w, h, seed);
            let b = field(Art::Flow, w, h, seed ^ 0xdead_beef);
            let c = field(Art::Moire, w, h, seed ^ 0x00c0_ffee);
            for y in 0..h {
                for x in 0..w {
                    let v = a.at(x, y) * 1.4 + b.at(x, y) * 1.1 + c.at(x, y) * 0.9;
                    let folded = (v * 2.7).fract();
                    f.set(x, y, folded);
                }
            }
        }
    }
    f
}

/// Render a field into coloured terminal rows.
///
/// `w`/`h` are in cells; a `w` of 0 or `h` of 0 yields no rows.
pub fn art(kind: Art, w: usize, h: usize, seed: u64, theme: &Theme) -> Vec<String> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let f = field(kind, w, h, seed);
    let ramp = ramp_by_name(kind.ramp());
    let last = ramp.len() - 1;

    let mut rows = Vec::with_capacity(h);
    for y in 0..h {
        let mut line = String::with_capacity(w * 22);
        let mut prev: Option<Rgb> = None;
        for x in 0..w {
            let v = f.at(x, y);
            let ch = ramp[(v * last as f32).round() as usize];
            // Darken the near-empty end of the ramp so faint cells recede
            // instead of glowing at full accent brightness.
            let colour = theme.ramp(v).scale(0.45 + v * 0.55);
            // Only emit an SGR when the colour actually changes; long runs of
            // background are the common case and this roughly halves output.
            if prev != Some(colour) {
                line.push_str(&colour.fg().to_string());
                prev = Some(colour);
            }
            line.push(ch);
        }
        line.push_str(RESET);
        rows.push(line);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::tests_support::strip_ansi;

    fn th() -> Theme {
        Theme::default_theme()
    }

    #[test]
    fn banner_has_one_row_per_glyph_row() {
        let b = banner("HI", &th());
        assert_eq!(b.len(), GLYPH_H);
    }

    #[test]
    fn banner_of_empty_text_is_empty() {
        assert!(banner("", &th()).is_empty());
    }

    #[test]
    fn banner_renders_unknown_chars_as_blanks_not_panics() {
        let b = banner("A\u{4e00}B", &th());
        assert_eq!(b.len(), GLYPH_H);
        for row in &b {
            // Three cells wide regardless of the unknown middle glyph.
            assert_eq!(strip_ansi(row).chars().count(), 3 * (GLYPH_W + 1));
        }
    }

    #[test]
    fn banner_is_case_insensitive() {
        assert_eq!(banner("abc", &th()), banner("ABC", &th()));
    }

    #[test]
    fn every_font_glyph_is_well_formed() {
        for (c, rows) in FONT {
            for r in rows {
                assert_eq!(
                    r.chars().count(),
                    GLYPH_W,
                    "glyph {c:?} has a bad row width"
                );
                assert!(r.is_ascii(), "glyph {c:?} must be ASCII for byte indexing");
            }
        }
    }

    #[test]
    fn art_dimensions_match_request() {
        for (_, kind) in ART_KINDS {
            let rows = art(*kind, 20, 6, 7, &th());
            assert_eq!(
                rows.len(),
                6,
                "{} produced the wrong row count",
                kind.name()
            );
            for r in &rows {
                assert_eq!(
                    strip_ansi(r).chars().count(),
                    20,
                    "{} produced the wrong row width",
                    kind.name()
                );
            }
        }
    }

    #[test]
    fn art_is_deterministic_for_a_seed() {
        for (_, kind) in ART_KINDS {
            let a = art(*kind, 24, 8, 99, &th());
            let b = art(*kind, 24, 8, 99, &th());
            assert_eq!(a, b, "{} is not deterministic", kind.name());
        }
    }

    #[test]
    fn art_differs_between_seeds() {
        // Truchet and the fractals are seed-sensitive; check a representative
        // field renderer rather than asserting this of every kind.
        let a = art(Art::Plasma, 30, 8, 1, &th());
        let b = art(Art::Plasma, 30, 8, 2, &th());
        assert_ne!(a, b);
    }

    #[test]
    fn art_handles_degenerate_sizes() {
        assert!(art(Art::Plasma, 0, 5, 1, &th()).is_empty());
        assert!(art(Art::Plasma, 5, 0, 1, &th()).is_empty());
        assert_eq!(art(Art::Life, 1, 1, 1, &th()).len(), 1);
    }

    #[test]
    fn rng_is_deterministic_and_bounded() {
        let mut a = Rng::new(5);
        let mut b = Rng::new(5);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut r = Rng::new(0);
        for _ in 0..1000 {
            let f = r.next_f32();
            assert!((0.0..1.0).contains(&f));
            assert!(r.below(7) < 7);
        }
        assert_eq!(Rng::new(3).below(0), 0);
    }

    #[test]
    fn art_names_round_trip() {
        for (n, k) in ART_KINDS {
            assert_eq!(Art::by_name(n), Some(*k));
            assert_eq!(k.name(), *n);
        }
        assert_eq!(Art::by_name("PLASMA"), Some(Art::Plasma));
        assert_eq!(Art::by_name("nonsense"), None);
    }

    #[test]
    fn pick_never_returns_schizo() {
        for seed in 0..200 {
            assert_ne!(Art::pick(seed), Art::Schizo);
        }
    }

    #[test]
    fn every_ramp_is_non_empty() {
        for (n, r) in RAMPS {
            assert!(
                r.chars().count() >= 2,
                "ramp {n} is too short to interpolate"
            );
        }
    }
}

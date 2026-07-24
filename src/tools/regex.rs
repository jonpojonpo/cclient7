//! A small backtracking regular-expression engine.
//!
//! Written rather than pulled in because the whole program has three
//! dependencies and `grep` is the only thing that needs patterns. It supports
//! the subset that actually gets typed at a code-search tool:
//!
//! ```text
//! literals  . ^ $  [abc] [^a-z]  \d \w \s \D \W \S  ( ) |  * + ? {m,n}
//! ```
//!
//! Backtracking is bounded by a step budget. A pattern like `(a+)+b` against a
//! long line of `a`s is exponential in any backtracking engine; rather than
//! hang the client, the matcher gives up and reports no match. Search results
//! being incomplete is recoverable, a wedged UI is not.

#[derive(Debug, Clone)]
enum Node {
    /// Alternatives, tried left to right.
    Alt(Vec<Vec<Piece>>),
}

#[derive(Debug, Clone)]
struct Piece {
    atom: Atom,
    min: u32,
    max: u32,
    greedy: bool,
}

#[derive(Debug, Clone)]
enum Atom {
    Char(char),
    Any,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Group(Box<Node>),
    Start,
    End,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit,
    Word,
    Space,
    NotDigit,
    NotWord,
    NotSpace,
}

pub struct Regex {
    root: Node,
    case_insensitive: bool,
}

/// Upper bound on matcher steps for a single start position.
const STEP_BUDGET: u32 = 200_000;

struct Parser<'a> {
    src: &'a [char],
    pos: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        // Nesting depth is bounded so a pathological pattern can't blow the
        // parser's own stack before the matcher ever runs.
        if self.depth > 64 {
            return Err("pattern nests too deeply".into());
        }
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_concat()?);
        }
        Ok(Node::Alt(branches))
    }

    fn parse_concat(&mut self) -> Result<Vec<Piece>, String> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let (min, max, greedy) = self.parse_quantifier()?;
            out.push(Piece {
                atom,
                min,
                max,
                greedy,
            });
        }
        Ok(out)
    }

    fn parse_quantifier(&mut self) -> Result<(u32, u32, bool), String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.bump();
                (0, u32::MAX)
            }
            Some('+') => {
                self.bump();
                (1, u32::MAX)
            }
            Some('?') => {
                self.bump();
                (0, 1)
            }
            Some('{') => {
                // Only treat `{` as a quantifier when it parses as one;
                // otherwise it is a literal brace, which is common in code.
                let save = self.pos;
                self.bump();
                let mut lo = String::new();
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    lo.push(self.bump().unwrap());
                }
                if lo.is_empty() {
                    self.pos = save;
                    return Ok((1, 1, true));
                }
                let lo_n: u32 = lo.parse().map_err(|_| "repeat count too large")?;
                let hi_n = match self.peek() {
                    Some(',') => {
                        self.bump();
                        let mut hi = String::new();
                        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                            hi.push(self.bump().unwrap());
                        }
                        if hi.is_empty() {
                            u32::MAX
                        } else {
                            hi.parse().map_err(|_| "repeat count too large")?
                        }
                    }
                    _ => lo_n,
                };
                if self.peek() != Some('}') {
                    self.pos = save;
                    return Ok((1, 1, true));
                }
                self.bump();
                if lo_n > hi_n {
                    return Err("repeat range is inverted".into());
                }
                (lo_n, hi_n)
            }
            _ => return Ok((1, 1, true)),
        };
        // A trailing `?` makes the quantifier lazy.
        let greedy = if self.peek() == Some('?') {
            self.bump();
            false
        } else {
            true
        };
        Ok((min, max, greedy))
    }

    fn parse_atom(&mut self) -> Result<Atom, String> {
        match self.bump() {
            None => Err("unexpected end of pattern".into()),
            Some('.') => Ok(Atom::Any),
            Some('^') => Ok(Atom::Start),
            Some('$') => Ok(Atom::End),
            Some('(') => {
                // `(?:` is accepted and treated as a plain group; this engine
                // has no capture semantics to distinguish.
                if self.peek() == Some('?') {
                    let save = self.pos;
                    self.bump();
                    if self.peek() == Some(':') {
                        self.bump();
                    } else {
                        self.pos = save;
                    }
                }
                self.depth += 1;
                let inner = self.parse_alt()?;
                self.depth -= 1;
                if self.bump() != Some(')') {
                    return Err("unclosed group".into());
                }
                Ok(Atom::Group(Box::new(inner)))
            }
            Some('[') => self.parse_class(),
            Some('\\') => match self.bump() {
                None => Err("trailing backslash".into()),
                Some('d') => Ok(class_of(ClassItem::Digit, false)),
                Some('D') => Ok(class_of(ClassItem::Digit, true)),
                Some('w') => Ok(class_of(ClassItem::Word, false)),
                Some('W') => Ok(class_of(ClassItem::Word, true)),
                Some('s') => Ok(class_of(ClassItem::Space, false)),
                Some('S') => Ok(class_of(ClassItem::Space, true)),
                Some('n') => Ok(Atom::Char('\n')),
                Some('t') => Ok(Atom::Char('\t')),
                Some('r') => Ok(Atom::Char('\r')),
                Some(c) => Ok(Atom::Char(c)),
            },
            Some(c) => Ok(Atom::Char(c)),
        }
    }

    fn parse_class(&mut self) -> Result<Atom, String> {
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        // A `]` in first position is a literal, matching POSIX behaviour.
        if self.peek() == Some(']') {
            self.bump();
            items.push(ClassItem::Ch(']'));
        }
        loop {
            match self.bump() {
                None => return Err("unclosed character class".into()),
                Some(']') => break,
                Some('\\') => match self.bump() {
                    None => return Err("trailing backslash in class".into()),
                    Some('d') => items.push(ClassItem::Digit),
                    Some('D') => items.push(ClassItem::NotDigit),
                    Some('w') => items.push(ClassItem::Word),
                    Some('W') => items.push(ClassItem::NotWord),
                    Some('s') => items.push(ClassItem::Space),
                    Some('S') => items.push(ClassItem::NotSpace),
                    Some('n') => items.push(ClassItem::Ch('\n')),
                    Some('t') => items.push(ClassItem::Ch('\t')),
                    Some(c) => items.push(ClassItem::Ch(c)),
                },
                Some(c) => {
                    if self.peek() == Some('-')
                        && self.src.get(self.pos + 1).is_some_and(|n| *n != ']')
                    {
                        self.bump();
                        let hi = self.bump().ok_or("unclosed range")?;
                        if hi < c {
                            return Err("inverted character range".into());
                        }
                        items.push(ClassItem::Range(c, hi));
                    } else {
                        items.push(ClassItem::Ch(c));
                    }
                }
            }
        }
        Ok(Atom::Class { negated, items })
    }
}

fn class_of(item: ClassItem, negated: bool) -> Atom {
    Atom::Class {
        negated,
        items: vec![item],
    }
}

impl Regex {
    pub fn new(pattern: &str, case_insensitive: bool) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser {
            src: &chars,
            pos: 0,
            depth: 0,
        };
        let root = p.parse_alt()?;
        if p.pos != chars.len() {
            return Err(format!("unexpected {:?} in pattern", chars[p.pos]));
        }
        Ok(Regex {
            root,
            case_insensitive,
        })
    }

    /// Escape every metacharacter, for literal (`--fixed`) searches.
    pub fn escape(literal: &str) -> String {
        let mut out = String::with_capacity(literal.len() * 2);
        for c in literal.chars() {
            if "\\.^$|?*+()[]{}".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// Leftmost match as a `(start, end)` char-index range.
    ///
    /// Everything below is continuation-passing: each matcher takes a `cont`
    /// that decides whether the *rest* of the pattern succeeds from a given
    /// position, and returns only a boolean. The end offset is recovered by
    /// the outermost continuation recording where it was called, which keeps
    /// backtracking to a single code path.
    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        // Fold case per character rather than via `to_lowercase()`'s full
        // expansion, so char offsets still line up with the input.
        let hay: Vec<char> = if self.case_insensitive {
            text.chars().map(fold).collect()
        } else {
            text.chars().collect()
        };
        for start in 0..=hay.len() {
            let mut budget = STEP_BUDGET;
            let mut end = None;
            let ok = self.m_node(&self.root, &hay, start, &mut budget, &mut |p, _| {
                end = Some(p);
                true
            });
            if ok {
                return end.map(|e| (start, e));
            }
        }
        None
    }

    fn m_node(
        &self,
        node: &Node,
        hay: &[char],
        pos: usize,
        budget: &mut u32,
        cont: &mut dyn FnMut(usize, &mut u32) -> bool,
    ) -> bool {
        let Node::Alt(branches) = node;
        for branch in branches {
            if self.m_seq(branch, 0, hay, pos, budget, cont) {
                return true;
            }
        }
        false
    }

    fn m_seq(
        &self,
        seq: &[Piece],
        idx: usize,
        hay: &[char],
        pos: usize,
        budget: &mut u32,
        cont: &mut dyn FnMut(usize, &mut u32) -> bool,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;

        if idx == seq.len() {
            return cont(pos, budget);
        }
        self.m_repeat(&seq[idx], 0, hay, pos, budget, &mut |p, b| {
            self.m_seq(seq, idx + 1, hay, p, b, cont)
        })
    }

    fn m_repeat(
        &self,
        piece: &Piece,
        count: u32,
        hay: &[char],
        pos: usize,
        budget: &mut u32,
        cont: &mut dyn FnMut(usize, &mut u32) -> bool,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;

        let can_stop = count >= piece.min;
        // Lazy quantifiers try stopping before consuming; greedy ones after.
        if !piece.greedy && can_stop && cont(pos, budget) {
            return true;
        }
        if count < piece.max {
            let consumed = self.m_atom(&piece.atom, hay, pos, budget, &mut |next, b| {
                // A repetition that consumed nothing would recurse forever
                // once the minimum is satisfied. Below the minimum it must
                // still be allowed, or `^` (which is zero-width and has
                // min == 1) could never match.
                if next == pos && count.saturating_add(1) > piece.min {
                    return false;
                }
                self.m_repeat(piece, count + 1, hay, next, b, cont)
            });
            if consumed {
                return true;
            }
        }
        piece.greedy && can_stop && cont(pos, budget)
    }

    fn m_atom(
        &self,
        atom: &Atom,
        hay: &[char],
        pos: usize,
        budget: &mut u32,
        cont: &mut dyn FnMut(usize, &mut u32) -> bool,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;

        match atom {
            Atom::Start => pos == 0 && cont(pos, budget),
            Atom::End => pos == hay.len() && cont(pos, budget),
            Atom::Any => pos < hay.len() && hay[pos] != '\n' && cont(pos + 1, budget),
            Atom::Char(c) => {
                let want = if self.case_insensitive { fold(*c) } else { *c };
                pos < hay.len() && hay[pos] == want && cont(pos + 1, budget)
            }
            Atom::Class { negated, items } => {
                if pos >= hay.len() {
                    return false;
                }
                let c = hay[pos];
                let inside = items
                    .iter()
                    .any(|i| class_matches(i, c, self.case_insensitive));
                inside != *negated && cont(pos + 1, budget)
            }
            Atom::Group(inner) => self.m_node(inner, hay, pos, budget, cont),
        }
    }
}

/// Single-character case fold. Deliberately not `to_lowercase()`, which can
/// expand one character into several and desynchronise offsets.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn class_matches(item: &ClassItem, c: char, ci: bool) -> bool {
    match item {
        ClassItem::Ch(x) => {
            if ci {
                fold(*x) == c
            } else {
                *x == c
            }
        }
        ClassItem::Range(a, b) => {
            // The haystack is already folded, so `[A-Z]` must also be tested
            // against its folded bounds to match anything at all.
            (*a..=*b).contains(&c) || (ci && (fold(*a)..=fold(*b)).contains(&c))
        }
        ClassItem::Digit => c.is_ascii_digit(),
        ClassItem::NotDigit => !c.is_ascii_digit(),
        ClassItem::Word => c.is_alphanumeric() || c == '_',
        ClassItem::NotWord => !(c.is_alphanumeric() || c == '_'),
        ClassItem::Space => c.is_whitespace(),
        ClassItem::NotSpace => !c.is_whitespace(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pat: &str, text: &str) -> bool {
        Regex::new(pat, false)
            .expect("pattern should compile")
            .is_match(text)
    }

    #[test]
    fn literals_and_anchors() {
        assert!(m("abc", "xxabcxx"));
        assert!(!m("abc", "abd"));
        assert!(m("^abc", "abcdef"));
        assert!(!m("^abc", "xabc"));
        assert!(m("abc$", "xxabc"));
        assert!(!m("abc$", "abcx"));
        assert!(m("^$", ""));
    }

    #[test]
    fn dot_matches_anything_but_newline() {
        assert!(m("a.c", "abc"));
        assert!(m("a.c", "a c"));
        assert!(!m("a.c", "a\nc"));
    }

    #[test]
    fn quantifiers() {
        assert!(m("ab*c", "ac"));
        assert!(m("ab*c", "abbbc"));
        assert!(!m("ab+c", "ac"));
        assert!(m("ab+c", "abc"));
        assert!(m("ab?c", "ac"));
        assert!(m("ab?c", "abc"));
        assert!(!m("ab?c", "abbc"));
    }

    #[test]
    fn bounded_repeats() {
        assert!(m("a{3}", "aaa"));
        assert!(!m("^a{3}$", "aa"));
        assert!(m("^a{2,4}$", "aaa"));
        assert!(!m("^a{2,4}$", "aaaaa"));
        assert!(m("^a{2,}$", "aaaaaa"));
    }

    #[test]
    fn a_literal_brace_is_not_a_quantifier() {
        // Extremely common in code search: `fn main() {`.
        assert!(m("main\\(\\) \\{", "fn main() {"));
        assert!(m("x{y", "x{y"));
    }

    #[test]
    fn character_classes() {
        assert!(m("[abc]", "b"));
        assert!(!m("[abc]", "d"));
        assert!(m("[a-z]+", "hello"));
        assert!(m("[^0-9]", "a"));
        assert!(!m("^[^0-9]$", "5"));
        assert!(m("[]]", "]"));
        assert!(m("[a-]", "-"));
    }

    #[test]
    fn escape_classes() {
        assert!(m("\\d+", "abc123"));
        assert!(!m("\\d", "abc"));
        assert!(m("\\w+", "snake_case1"));
        assert!(m("\\s", "a b"));
        assert!(m("\\S+", "  x  "));
        assert!(m("[\\d\\-]+", "12-34"));
    }

    #[test]
    fn alternation_and_groups() {
        assert!(m("cat|dog", "hotdog"));
        assert!(m("^(cat|dog)s$", "dogs"));
        assert!(!m("^(cat|dog)s$", "cows"));
        assert!(m("(ab)+", "ababab"));
        assert!(m("(?:x|y)z", "yz"));
    }

    #[test]
    fn case_insensitive_matching() {
        let r = Regex::new("HeLLo", true).unwrap();
        assert!(r.is_match("say hello there"));
        let c = Regex::new("[A-Z]+", true).unwrap();
        assert!(c.is_match("abc"));
    }

    #[test]
    fn find_reports_the_leftmost_span() {
        let r = Regex::new("b+", false).unwrap();
        assert_eq!(r.find("aabbbc"), Some((2, 5)));
        assert_eq!(r.find("nope"), None);
    }

    #[test]
    fn lazy_quantifiers_stop_early() {
        let r = Regex::new("<.+?>", false).unwrap();
        assert_eq!(r.find("<a><b>"), Some((0, 3)));
        let g = Regex::new("<.+>", false).unwrap();
        assert_eq!(g.find("<a><b>"), Some((0, 6)));
    }

    #[test]
    fn escape_makes_a_literal_pattern() {
        let pat = Regex::escape("a.b*c[1]");
        let r = Regex::new(&pat, false).unwrap();
        assert!(r.is_match("xxa.b*c[1]yy"));
        assert!(!r.is_match("axbxc1"));
    }

    #[test]
    fn invalid_patterns_are_rejected_not_panicked() {
        for bad in ["(", "[a", "a)", "\\", "[z-a]", "a{3,1}"] {
            assert!(
                Regex::new(bad, false).is_err(),
                "{bad:?} should not compile"
            );
        }
    }

    #[test]
    fn pathological_patterns_terminate() {
        // Classic catastrophic-backtracking bait. The step budget must make
        // this return rather than hang; correctness of the answer is
        // secondary to the client staying responsive.
        let r = Regex::new("(a+)+b", false).unwrap();
        let start = std::time::Instant::now();
        let _ = r.is_match(&"a".repeat(40));
        assert!(
            start.elapsed().as_secs() < 3,
            "matcher must be time-bounded"
        );
    }

    #[test]
    fn empty_repeats_do_not_loop_forever() {
        let start = std::time::Instant::now();
        assert!(Regex::new("(a*)*", false).unwrap().is_match("aaa"));
        assert!(Regex::new("(|a)*", false).unwrap().is_match("aaa"));
        assert!(start.elapsed().as_secs() < 3);
    }

    #[test]
    fn unicode_text_is_handled_by_character_not_byte() {
        assert!(m("é.", "éa"));
        assert!(m("日本", "これは日本語"));
        let r = Regex::new("本", false).unwrap();
        assert_eq!(r.find("日本"), Some((1, 2)));
    }
}

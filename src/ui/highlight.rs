//! A small, language-agnostic syntax highlighter.
//!
//! This is deliberately a lexer and not a parser. Rendering a code block in a
//! chat transcript needs "keywords are pink, strings are green" and nothing
//! more; a real parser would need a grammar per language, would choke on the
//! partial snippets models emit, and would cost startup time we don't want to
//! spend. So: one tokenizer, parameterised by a per-language keyword set and a
//! comment syntax.
//!
//! The tokenizer is line-oriented but carries block-comment and raw-string
//! state across lines so fenced blocks highlight correctly as they stream in.

use super::theme::{Theme, RESET};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    Plain,
    Keyword,
    Str,
    Num,
    Comment,
    Func,
    Type,
    Punct,
}

/// Per-language lexical rules.
struct Lang {
    names: &'static [&'static str],
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    line_comment: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    /// Whether `'` opens a string. False for Rust and OCaml-likes where `'` is
    /// mostly a lifetime or char literal and treating it as a string swallows
    /// the rest of the line.
    single_quote_strings: bool,
}

#[rustfmt::skip]
const LANGS: &[Lang] = &[
    Lang {
        names: &["rust", "rs"],
        keywords: &["as","async","await","break","const","continue","crate","dyn","else","enum","extern","false","fn","for","if","impl","in","let","loop","match","mod","move","mut","pub","ref","return","self","Self","static","struct","super","trait","true","type","unsafe","use","where","while"],
        types: &["u8","u16","u32","u64","u128","usize","i8","i16","i32","i64","i128","isize","f32","f64","bool","char","str","String","Vec","Option","Result","Box","Rc","Arc","HashMap","BTreeMap"],
        line_comment: &["//"],
        block_comment: Some(("/*", "*/")),
        single_quote_strings: false,
    },
    Lang {
        names: &["go", "golang"],
        keywords: &["break","case","chan","const","continue","default","defer","else","fallthrough","for","func","go","goto","if","import","interface","map","package","range","return","select","struct","switch","type","var","nil","true","false"],
        types: &["string","int","int8","int16","int32","int64","uint","uint8","uint16","uint32","uint64","byte","rune","float32","float64","bool","error","any"],
        line_comment: &["//"],
        block_comment: Some(("/*", "*/")),
        single_quote_strings: true,
    },
    Lang {
        names: &["python", "py"],
        keywords: &["and","as","assert","async","await","break","class","continue","def","del","elif","else","except","finally","for","from","global","if","import","in","is","lambda","None","nonlocal","not","or","pass","raise","return","True","False","try","while","with","yield","match","case"],
        types: &["int","str","float","bool","bytes","list","dict","set","tuple","frozenset","object","type"],
        line_comment: &["#"],
        block_comment: None,
        single_quote_strings: true,
    },
    Lang {
        names: &["javascript", "js", "typescript", "ts", "tsx", "jsx"],
        keywords: &["as","async","await","break","case","catch","class","const","continue","debugger","default","delete","do","else","enum","export","extends","false","finally","for","from","function","if","implements","import","in","instanceof","interface","let","new","null","of","return","satisfies","static","super","switch","this","throw","true","try","type","typeof","undefined","var","void","while","yield"],
        types: &["string","number","boolean","object","symbol","bigint","unknown","never","any","Array","Promise","Record","Map","Set"],
        line_comment: &["//"],
        block_comment: Some(("/*", "*/")),
        single_quote_strings: true,
    },
    Lang {
        names: &["c", "cpp", "c++", "h", "hpp", "java", "cs", "csharp"],
        keywords: &["auto","break","case","catch","class","const","continue","default","delete","do","else","enum","extern","false","final","for","goto","if","import","inline","namespace","new","null","nullptr","operator","package","private","protected","public","return","sizeof","static","struct","switch","template","this","throw","true","try","typedef","typename","union","using","virtual","void","volatile","while"],
        types: &["bool","char","double","float","int","long","short","signed","unsigned","size_t","string","String","var"],
        line_comment: &["//"],
        block_comment: Some(("/*", "*/")),
        single_quote_strings: true,
    },
    Lang {
        names: &["sh", "bash", "zsh", "shell", "console"],
        keywords: &["if","then","else","elif","fi","for","while","do","done","case","esac","function","return","export","local","source","alias","set","unset","echo","cd","exit","trap","shift"],
        types: &[],
        line_comment: &["#"],
        block_comment: None,
        single_quote_strings: true,
    },
    Lang {
        names: &["json"],
        keywords: &["true", "false", "null"],
        types: &[],
        line_comment: &[],
        block_comment: None,
        single_quote_strings: false,
    },
    Lang {
        names: &["yaml", "yml", "toml", "ini"],
        keywords: &["true", "false", "null", "yes", "no", "on", "off"],
        types: &[],
        line_comment: &["#"],
        block_comment: None,
        single_quote_strings: true,
    },
    Lang {
        names: &["sql"],
        keywords: &["select","from","where","insert","into","values","update","set","delete","create","table","drop","alter","join","left","right","inner","outer","on","group","by","order","having","limit","offset","and","or","not","null","as","distinct","union","index","primary","key","foreign","references"],
        types: &["int","integer","text","varchar","char","boolean","date","timestamp","numeric","real","serial","uuid","jsonb"],
        line_comment: &["--"],
        block_comment: Some(("/*", "*/")),
        single_quote_strings: true,
    },
];

/// Fallback rules for unknown or absent languages: C-family comments, both
/// quote styles, and no keyword set. Still gets strings, numbers and calls.
const GENERIC: Lang = Lang {
    names: &[],
    keywords: &[],
    types: &[],
    line_comment: &["//", "#"],
    block_comment: Some(("/*", "*/")),
    single_quote_strings: true,
};

fn lang_for(name: &str) -> &'static Lang {
    let n = name.trim().to_ascii_lowercase();
    LANGS
        .iter()
        .find(|l| l.names.contains(&n.as_str()))
        .unwrap_or(&GENERIC)
}

/// Lexer state that must survive across lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Carry {
    #[default]
    None,
    BlockComment,
    /// Inside a triple-quoted Python string; the bool records `"""` vs `'''`.
    TripleString(bool),
}

/// Split one line into spans. `carry` is updated in place for the next line.
pub fn tokenize(line: &str, lang_name: &str, carry: &mut Carry) -> Vec<(Tok, String)> {
    let lang = lang_for(lang_name);
    let b: Vec<char> = line.chars().collect();
    let mut out: Vec<(Tok, String)> = Vec::new();
    let mut i = 0usize;

    // Resume a multi-line construct opened on a previous line.
    match *carry {
        Carry::BlockComment => {
            let close = lang.block_comment.map(|(_, c)| c).unwrap_or("*/");
            if let Some(end) = find_from(&b, 0, close) {
                let stop = end + close.chars().count();
                out.push((Tok::Comment, b[..stop].iter().collect()));
                i = stop;
                *carry = Carry::None;
            } else {
                return vec![(Tok::Comment, line.to_string())];
            }
        }
        Carry::TripleString(double) => {
            let close = if double { "\"\"\"" } else { "'''" };
            if let Some(end) = find_from(&b, 0, close) {
                let stop = end + 3;
                out.push((Tok::Str, b[..stop].iter().collect()));
                i = stop;
                *carry = Carry::None;
            } else {
                return vec![(Tok::Str, line.to_string())];
            }
        }
        Carry::None => {}
    }

    while i < b.len() {
        let c = b[i];

        // Line comments run to end of line.
        if let Some(marker) = lang.line_comment.iter().find(|m| starts_with_at(&b, i, m)) {
            // `#` inside a shell string was already consumed by the string arm,
            // so reaching here means it really is a comment.
            let _ = marker;
            out.push((Tok::Comment, b[i..].iter().collect()));
            return out;
        }

        // Block comments may or may not close on this line.
        if let Some((open, close)) = lang.block_comment {
            if starts_with_at(&b, i, open) {
                let after_open = i + open.chars().count();
                if let Some(end) = find_from(&b, after_open, close) {
                    let stop = end + close.chars().count();
                    out.push((Tok::Comment, b[i..stop].iter().collect()));
                    i = stop;
                } else {
                    out.push((Tok::Comment, b[i..].iter().collect()));
                    *carry = Carry::BlockComment;
                    return out;
                }
                continue;
            }
        }

        // Python triple-quoted strings, checked before ordinary quotes so the
        // opening `"""` isn't mistaken for an empty string plus a quote.
        if (c == '"' || c == '\'') && starts_with_at(&b, i, if c == '"' { "\"\"\"" } else { "'''" })
        {
            let close: &str = if c == '"' { "\"\"\"" } else { "'''" };
            if let Some(end) = find_from(&b, i + 3, close) {
                let stop = end + 3;
                out.push((Tok::Str, b[i..stop].iter().collect()));
                i = stop;
            } else {
                out.push((Tok::Str, b[i..].iter().collect()));
                *carry = Carry::TripleString(c == '"');
                return out;
            }
            continue;
        }

        // Ordinary strings, with backslash escapes.
        if c == '"' || c == '`' || (c == '\'' && lang.single_quote_strings) {
            let quote = c;
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == '\\' {
                    i += 2;
                    continue;
                }
                if b[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let stop = i.min(b.len());
            out.push((Tok::Str, b[start..stop].iter().collect()));
            continue;
        }

        // Numbers, including hex/binary literals and underscore separators.
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len()
                && (b[i].is_ascii_alphanumeric()
                    || b[i] == '_'
                    || b[i] == '.'
                    // Exponent sign, but only right after an `e`/`E`.
                    || ((b[i] == '-' || b[i] == '+')
                        && matches!(b.get(i - 1), Some('e') | Some('E'))))
            {
                i += 1;
            }
            out.push((Tok::Num, b[start..i].iter().collect()));
            continue;
        }

        // Identifiers, then classify by keyword set / call site / casing.
        if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_' || b[i] == '$') {
                i += 1;
            }
            let word: String = b[start..i].iter().collect();
            let next_non_space = b[i..].iter().find(|c| !c.is_whitespace()).copied();
            let tok = if lang.keywords.contains(&word.as_str()) {
                Tok::Keyword
            } else if lang.types.contains(&word.as_str()) {
                Tok::Type
            } else if next_non_space == Some('(') {
                Tok::Func
            } else if word.chars().next().is_some_and(|c| c.is_uppercase()) {
                Tok::Type
            } else {
                Tok::Plain
            };
            out.push((tok, word));
            continue;
        }

        if c.is_whitespace() {
            let start = i;
            while i < b.len() && b[i].is_whitespace() {
                i += 1;
            }
            out.push((Tok::Plain, b[start..i].iter().collect()));
            continue;
        }

        out.push((Tok::Punct, c.to_string()));
        i += 1;
    }

    out
}

fn starts_with_at(b: &[char], i: usize, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    if p.is_empty() || i + p.len() > b.len() {
        return false;
    }
    b[i..i + p.len()] == p[..]
}

fn find_from(b: &[char], from: usize, pat: &str) -> Option<usize> {
    let p: Vec<char> = pat.chars().collect();
    if p.is_empty() || b.len() < p.len() {
        return None;
    }
    (from..=b.len() - p.len()).find(|&i| b[i..i + p.len()] == p[..])
}

/// Colourise one line. Returns the line with SGR sequences applied but no
/// trailing newline; the caller owns layout.
pub fn highlight(line: &str, lang: &str, carry: &mut Carry, theme: &Theme) -> String {
    let mut out = String::with_capacity(line.len() * 3);
    for (tok, text) in tokenize(line, lang, carry) {
        let c = match tok {
            Tok::Keyword => theme.kw,
            Tok::Str => theme.str_,
            Tok::Num => theme.num,
            Tok::Comment => theme.comment,
            Tok::Func => theme.func,
            Tok::Type => theme.typ,
            Tok::Punct => theme.punct,
            Tok::Plain => theme.code_fg,
        };
        out.push_str(&c.fg().to_string());
        out.push_str(&text);
    }
    out.push_str(RESET);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(line: &str, lang: &str) -> Vec<(Tok, String)> {
        let mut c = Carry::None;
        tokenize(line, lang, &mut c)
    }

    fn text_of(v: &[(Tok, String)]) -> String {
        v.iter().map(|(_, s)| s.as_str()).collect()
    }

    #[test]
    fn tokenizing_is_lossless() {
        // The single most important property: whatever the lexer does, it must
        // never drop or duplicate input, or rendered code would be wrong.
        let samples = [
            ("fn main() { let x = 1; }", "rust"),
            ("x = \"unterminated", "python"),
            ("a /* open", "c"),
            ("SELECT * FROM t -- note", "sql"),
            ("  \t mixed   whitespace  ", "go"),
            ("héllo = 'wörld'", "python"),
            ("", "rust"),
            ("0xFF + 1_000 + 1.5e-3", "rust"),
        ];
        for (src, lang) in samples {
            assert_eq!(text_of(&toks(src, lang)), src, "lossy on {src:?}");
        }
    }

    #[test]
    fn keywords_and_types_are_classified() {
        let t = toks("let v: Vec<u8> = go();", "rust");
        assert!(t.contains(&(Tok::Keyword, "let".into())));
        assert!(t.contains(&(Tok::Type, "Vec".into())));
        assert!(t.contains(&(Tok::Type, "u8".into())));
        assert!(t.contains(&(Tok::Func, "go".into())));
    }

    #[test]
    fn call_detection_tolerates_space_before_paren() {
        assert!(toks("foo ()", "go").contains(&(Tok::Func, "foo".into())));
    }

    #[test]
    fn strings_consume_escaped_quotes() {
        let t = toks(r#"s := "a\"b" + c"#, "go");
        assert!(t.contains(&(Tok::Str, r#""a\"b""#.into())));
    }

    #[test]
    fn rust_lifetimes_are_not_strings() {
        let t = toks("fn f<'a>(x: &'a str) {}", "rust");
        assert!(!t.iter().any(|(k, _)| *k == Tok::Str));
    }

    #[test]
    fn block_comments_carry_across_lines() {
        let mut c = Carry::None;
        let a = tokenize("code /* start", "c", &mut c);
        assert_eq!(c, Carry::BlockComment);
        assert!(a.contains(&(Tok::Comment, "/* start".into())));

        let b = tokenize("still comment", "c", &mut c);
        assert_eq!(b, vec![(Tok::Comment, "still comment".into())]);
        assert_eq!(c, Carry::BlockComment);

        let d = tokenize("end */ after", "c", &mut c);
        assert_eq!(c, Carry::None);
        assert!(d.contains(&(Tok::Comment, "end */".into())));
        assert_eq!(text_of(&d), "end */ after");
    }

    #[test]
    fn block_comment_closing_on_the_same_line_does_not_set_carry() {
        let mut c = Carry::None;
        tokenize("a /* b */ c", "c", &mut c);
        assert_eq!(c, Carry::None);
    }

    #[test]
    fn python_triple_strings_carry_across_lines() {
        let mut c = Carry::None;
        tokenize("doc = \"\"\"start", "python", &mut c);
        assert_eq!(c, Carry::TripleString(true));
        tokenize("middle", "python", &mut c);
        assert_eq!(c, Carry::TripleString(true));
        tokenize("end\"\"\"", "python", &mut c);
        assert_eq!(c, Carry::None);
    }

    #[test]
    fn line_comments_run_to_end_of_line() {
        let t = toks("x = 1 # why not", "python");
        assert_eq!(t.last().unwrap(), &(Tok::Comment, "# why not".into()));
    }

    #[test]
    fn hash_inside_a_shell_string_is_not_a_comment() {
        let t = toks("echo \"a # b\"", "bash");
        assert!(!t.iter().any(|(k, _)| *k == Tok::Comment));
    }

    #[test]
    fn unknown_language_still_highlights_strings_and_numbers() {
        let t = toks("thing \"str\" 42", "brainfuck");
        assert!(t.contains(&(Tok::Str, "\"str\"".into())));
        assert!(t.contains(&(Tok::Num, "42".into())));
    }

    #[test]
    fn language_lookup_is_case_insensitive_and_aliased() {
        assert!(toks("fn", "RUST").contains(&(Tok::Keyword, "fn".into())));
        assert!(toks("fn", "rs").contains(&(Tok::Keyword, "fn".into())));
    }

    #[test]
    fn highlight_preserves_visible_text() {
        use crate::ui::theme::tests_support::strip_ansi;
        let mut c = Carry::None;
        let src = "let x: u8 = 1; // hi";
        let out = highlight(src, "rust", &mut c, &Theme::default_theme());
        assert_eq!(strip_ansi(&out), src);
    }
}

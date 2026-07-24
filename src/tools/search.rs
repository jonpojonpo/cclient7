//! Search tools: `glob` (find files by pattern) and `grep` (find lines by
//! regex), plus the directory walker they share.

use super::regex::Regex;
use super::sandbox::Sandbox;
use super::Outcome;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Directories never worth walking. Skipping them is the difference between a
/// search that returns instantly and one that stats a million build artefacts.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".cargo",
    ".next",
    ".gradle",
];

const MAX_RESULTS: usize = 500;
const MAX_FILES_WALKED: usize = 50_000;
/// Files above this size are skipped by `grep`; they are generated data or
/// minified bundles, and matching them is rarely what was meant.
const MAX_GREP_BYTES: u64 = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Glob matching
// ---------------------------------------------------------------------------

/// Match a slash-separated path against a glob pattern.
///
/// Supports `*` (within one segment), `**` (any number of segments), `?`, and
/// character classes. A pattern with no `/` matches against the basename, so
/// `*.rs` finds Rust files at any depth — which is what people mean.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    if !pattern.contains('/') {
        let base = path.rsplit('/').next().unwrap_or(path);
        return seg_match(pattern, base);
    }
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    path_match(&pat, &seg)
}

/// Match pattern segments against path segments, where `**` is the wildcard.
///
/// Uses the two-pointer wildcard algorithm rather than recursion: on a
/// mismatch, rewind to the most recent wildcard and let it consume one more
/// segment. That makes matching O(pattern x path) instead of exponential in
/// the number of wildcards, which matters because `**/**/*.rs` is a pattern
/// people really type.
fn path_match(pat: &[&str], seg: &[&str]) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < seg.len() {
        if i < pat.len() && pat[i] != "**" && seg_match(pat[i], seg[j]) {
            i += 1;
            j += 1;
        } else if i < pat.len() && pat[i] == "**" {
            star = Some((i + 1, j));
            i += 1;
        } else if let Some((resume, consumed)) = star {
            i = resume;
            j = consumed + 1;
            star = Some((resume, consumed + 1));
        } else {
            return false;
        }
    }
    // Trailing `**` may match zero segments.
    while i < pat.len() && pat[i] == "**" {
        i += 1;
    }
    i == pat.len()
}

/// One token of a pattern segment.
#[derive(PartialEq, Eq, Debug)]
enum Tok {
    Star,
    Any,
    Ch(char),
    Class { negated: bool, body: Vec<char> },
}

fn tokenize_segment(pat: &str) -> Vec<Tok> {
    let p: Vec<char> = pat.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < p.len() {
        match p[i] {
            // Collapse runs of `*`; `**` inside a segment means the same as
            // `*` and would otherwise multiply the backtracking work.
            '*' => {
                if out.last() != Some(&Tok::Star) {
                    out.push(Tok::Star);
                }
                i += 1;
            }
            '?' => {
                out.push(Tok::Any);
                i += 1;
            }
            '[' => match p[i..].iter().position(|c| *c == ']').map(|k| i + k) {
                Some(close) if close > i + 1 => {
                    let mut body: Vec<char> = p[i + 1..close].to_vec();
                    let negated = matches!(body.first(), Some('!') | Some('^'));
                    if negated {
                        body.remove(0);
                    }
                    out.push(Tok::Class { negated, body });
                    i = close + 1;
                }
                // An unclosed or empty `[` is a literal bracket.
                _ => {
                    out.push(Tok::Ch('['));
                    i += 1;
                }
            },
            c => {
                out.push(Tok::Ch(c));
                i += 1;
            }
        }
    }
    out
}

fn tok_matches(tok: &Tok, c: char) -> bool {
    match tok {
        Tok::Star => true,
        Tok::Any => true,
        Tok::Ch(x) => *x == c,
        Tok::Class { negated, body } => {
            let mut hit = false;
            let mut k = 0;
            while k < body.len() {
                if k + 2 < body.len() && body[k + 1] == '-' {
                    if (body[k]..=body[k + 2]).contains(&c) {
                        hit = true;
                    }
                    k += 3;
                } else {
                    if body[k] == c {
                        hit = true;
                    }
                    k += 1;
                }
            }
            hit != *negated
        }
    }
}

/// Match one path segment against one pattern segment, same algorithm as
/// `path_match` but over characters.
fn seg_match(pat: &str, text: &str) -> bool {
    let toks = tokenize_segment(pat);
    let t: Vec<char> = text.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < toks.len() && toks[i] != Tok::Star && tok_matches(&toks[i], t[j]) {
            i += 1;
            j += 1;
        } else if i < toks.len() && toks[i] == Tok::Star {
            star = Some((i + 1, j));
            i += 1;
        } else if let Some((resume, consumed)) = star {
            i = resume;
            j = consumed + 1;
            star = Some((resume, consumed + 1));
        } else {
            return false;
        }
    }
    while i < toks.len() && toks[i] == Tok::Star {
        i += 1;
    }
    i == toks.len()
}

// ---------------------------------------------------------------------------
// Walking
// ---------------------------------------------------------------------------

/// Depth-first walk rooted at `root`, skipping build and VCS directories.
///
/// Returns paths relative to `root` with `/` separators, sorted for stable
/// output. Symlinked directories are not followed — a cycle would hang the
/// walk, and the sandbox would reject anything outside the root anyway.
pub fn walk(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen >= MAX_FILES_WALKED || out.len() >= limit {
                break;
            }
            seen += 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(entry.path());
                }
            } else if let Ok(rel) = entry.path().strip_prefix(root) {
                out.push(rel.to_path_buf());
            }
        }
    }
    out.sort();
    out
}

fn slashed(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub fn glob(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(pattern) = input["pattern"].as_str() else {
        return Outcome::err("glob requires a `pattern`");
    };
    let base = input["path"].as_str().unwrap_or(".");
    let root = match sb.resolve(base) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let hits: Vec<String> = walk(&root, MAX_FILES_WALKED)
        .iter()
        .map(|p| slashed(p))
        .filter(|p| glob_match(pattern, p))
        .take(MAX_RESULTS)
        .collect();

    if hits.is_empty() {
        return Outcome::ok(format!("no files match {pattern:?} under {base}"));
    }
    let n = hits.len();
    let mut text = hits.join("\n");
    if n == MAX_RESULTS {
        text.push_str(&format!("\n\n[capped at {MAX_RESULTS} results]"));
    }
    Outcome::ok(text)
}

pub fn grep(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(pattern) = input["pattern"].as_str() else {
        return Outcome::err("grep requires a `pattern`");
    };
    let literal = input["literal"].as_bool().unwrap_or(false);
    let ignore_case = input["ignore_case"].as_bool().unwrap_or(false);
    let source = if literal {
        Regex::escape(pattern)
    } else {
        pattern.to_string()
    };
    let re = match Regex::new(&source, ignore_case) {
        Ok(r) => r,
        Err(e) => return Outcome::err(format!("bad pattern {pattern:?}: {e}")),
    };

    let base = input["path"].as_str().unwrap_or(".");
    let root = match sb.resolve(base) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let file_glob = input["glob"].as_str();

    let mut out: Vec<String> = Vec::new();
    let mut files_with_hits = 0usize;
    let mut capped = false;

    for rel in walk(&root, MAX_FILES_WALKED) {
        if out.len() >= MAX_RESULTS {
            capped = true;
            break;
        }
        let shown = slashed(&rel);
        if let Some(g) = file_glob {
            if !glob_match(g, &shown) {
                continue;
            }
        }
        let full = root.join(&rel);
        match std::fs::metadata(&full) {
            Ok(m) if m.len() > MAX_GREP_BYTES => continue,
            Ok(_) => {}
            Err(_) => continue,
        }
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        if super::fs::looks_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut hit_here = false;
        for (n, line) in text.lines().enumerate() {
            if out.len() >= MAX_RESULTS {
                capped = true;
                break;
            }
            if re.is_match(line) {
                hit_here = true;
                // Truncate so one minified line can't dominate the result.
                let shown_line = if line.chars().count() > 300 {
                    line.chars().take(300).collect::<String>() + "…"
                } else {
                    line.to_string()
                };
                out.push(format!("{shown}:{}: {}", n + 1, shown_line.trim_end()));
            }
        }
        if hit_here {
            files_with_hits += 1;
        }
    }

    if out.is_empty() {
        return Outcome::ok(format!("no matches for {pattern:?} under {base}"));
    }
    let mut text = format!("{} match(es) in {files_with_hits} file(s)\n\n", out.len());
    text.push_str(&out.join("\n"));
    if capped {
        text.push_str(&format!("\n\n[capped at {MAX_RESULTS} matches]"));
    }
    Outcome::ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let mut p = std::env::temp_dir();
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            p.push(format!("cc7se-{tag}-{n}-{:?}", std::thread::current().id()));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn file(&self, rel: &str, body: &str) -> &Tmp {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
            self
        }
        fn sb(&self) -> Sandbox {
            Sandbox::new(&self.0)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn bare_patterns_match_the_basename_at_any_depth() {
        assert!(glob_match("*.rs", "src/deep/main.rs"));
        assert!(!glob_match("*.rs", "src/main.go"));
        assert!(glob_match("main.rs", "a/b/main.rs"));
    }

    #[test]
    fn star_does_not_cross_a_path_separator() {
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/deep/main.rs"));
    }

    #[test]
    fn double_star_crosses_any_number_of_segments() {
        assert!(glob_match("src/**/*.rs", "src/main.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b/c/main.rs"));
        assert!(glob_match("**/test_*.py", "a/b/test_thing.py"));
        assert!(!glob_match("src/**/*.rs", "lib/main.rs"));
    }

    #[test]
    fn question_mark_and_classes() {
        assert!(glob_match("?.txt", "a.txt"));
        assert!(!glob_match("?.txt", "ab.txt"));
        assert!(glob_match("[abc].txt", "b.txt"));
        assert!(!glob_match("[abc].txt", "d.txt"));
        assert!(glob_match("[a-z]*.rs", "main.rs"));
        assert!(glob_match("[!x]*.rs", "main.rs"));
        assert!(!glob_match("[!m]*.rs", "main.rs"));
    }

    #[test]
    fn glob_matching_terminates_on_adversarial_patterns() {
        // Stacked wildcards are the classic backtracking blow-up. Correctness
        // matters less here than the guarantee that the walk returns at all.
        let start = std::time::Instant::now();
        let deep: String = std::iter::repeat_n("dir", 12).collect::<Vec<_>>().join("/") + "/f.txt";
        assert!(glob_match("**/**/**/*.rs", "a/b/c/d/e/f.rs"));
        assert!(glob_match("**/f.txt", &deep));
        assert!(!glob_match(
            &format!("{}x.rs", "*".repeat(12)),
            "aaaaaaaaaaaaaaaaaaaa.rs"
        ));
        assert!(
            start.elapsed().as_secs() < 5,
            "glob matching must be bounded"
        );
    }

    #[test]
    fn walk_skips_vcs_and_build_directories() {
        let t = Tmp::new("walk");
        t.file("src/main.rs", "fn main() {}")
            .file("target/debug/junk.rs", "junk")
            .file(".git/config", "junk")
            .file("node_modules/pkg/index.js", "junk")
            .file("README.md", "# hi");
        let found: Vec<String> = walk(&t.0, 1000).iter().map(|p| slashed(p)).collect();
        assert!(found.contains(&"src/main.rs".to_string()), "{found:?}");
        assert!(found.contains(&"README.md".to_string()), "{found:?}");
        assert!(!found.iter().any(|f| f.contains("target")), "{found:?}");
        assert!(!found.iter().any(|f| f.contains(".git")), "{found:?}");
        assert!(
            !found.iter().any(|f| f.contains("node_modules")),
            "{found:?}"
        );
    }

    #[test]
    fn walk_output_is_sorted_and_deterministic() {
        let t = Tmp::new("sorted");
        t.file("z.txt", "").file("a.txt", "").file("m/b.txt", "");
        let a: Vec<String> = walk(&t.0, 100).iter().map(|p| slashed(p)).collect();
        let b: Vec<String> = walk(&t.0, 100).iter().map(|p| slashed(p)).collect();
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(a, sorted);
    }

    #[test]
    fn glob_tool_finds_matching_files() {
        let t = Tmp::new("globtool");
        t.file("src/main.rs", "")
            .file("src/lib.rs", "")
            .file("README.md", "");
        let o = glob(&json!({"pattern": "*.rs"}), &t.sb());
        assert!(!o.is_error, "{}", o.text);
        assert!(o.text.contains("src/main.rs"), "{}", o.text);
        assert!(!o.text.contains("README.md"), "{}", o.text);
    }

    #[test]
    fn glob_tool_reports_no_matches_without_erroring() {
        let t = Tmp::new("nomatch");
        t.file("a.txt", "");
        let o = glob(&json!({"pattern": "*.zzz"}), &t.sb());
        assert!(!o.is_error);
        assert!(o.text.contains("no files match"), "{}", o.text);
    }

    #[test]
    fn grep_reports_file_line_and_text() {
        let t = Tmp::new("grep");
        t.file("a.rs", "fn one() {}\nfn two() {}\n")
            .file("b.md", "fn in prose\n");
        let o = grep(&json!({"pattern": "fn \\w+\\("}), &t.sb());
        assert!(!o.is_error, "{}", o.text);
        assert!(o.text.contains("a.rs:1:"), "{}", o.text);
        assert!(o.text.contains("a.rs:2:"), "{}", o.text);
        assert!(!o.text.contains("b.md"), "{}", o.text);
    }

    #[test]
    fn grep_can_filter_by_file_glob() {
        let t = Tmp::new("grepglob");
        t.file("a.rs", "target\n").file("b.md", "target\n");
        let o = grep(&json!({"pattern": "target", "glob": "*.md"}), &t.sb());
        assert!(o.text.contains("b.md"), "{}", o.text);
        assert!(!o.text.contains("a.rs"), "{}", o.text);
    }

    #[test]
    fn grep_supports_literal_and_case_insensitive_modes() {
        let t = Tmp::new("grepmode");
        t.file("a.txt", "a.b\naXb\nHELLO\n");
        let lit = grep(&json!({"pattern": "a.b", "literal": true}), &t.sb());
        assert!(lit.text.contains("a.b"), "{}", lit.text);
        assert!(
            !lit.text.contains("aXb"),
            "literal mode must not treat . as any: {}",
            lit.text
        );

        let ci = grep(&json!({"pattern": "hello", "ignore_case": true}), &t.sb());
        assert!(ci.text.contains("HELLO"), "{}", ci.text);
    }

    #[test]
    fn grep_skips_binary_files() {
        let t = Tmp::new("grepbin");
        std::fs::write(t.0.join("b.bin"), [b'h', b'i', 0, b'h', b'i']).unwrap();
        t.file("a.txt", "hi\n");
        let o = grep(&json!({"pattern": "hi"}), &t.sb());
        assert!(o.text.contains("a.txt"), "{}", o.text);
        assert!(!o.text.contains("b.bin"), "{}", o.text);
    }

    #[test]
    fn grep_rejects_invalid_patterns_with_a_useful_message() {
        let t = Tmp::new("grepbad");
        t.file("a.txt", "x");
        let o = grep(&json!({"pattern": "(unclosed"}), &t.sb());
        assert!(o.is_error);
        assert!(o.text.contains("bad pattern"), "{}", o.text);
    }

    #[test]
    fn search_tools_respect_the_sandbox() {
        let t = Tmp::new("sandbox");
        t.file("a.txt", "x");
        assert!(glob(&json!({"pattern": "*", "path": "../.."}), &t.sb()).is_error);
        assert!(grep(&json!({"pattern": "x", "path": "/etc"}), &t.sb()).is_error);
    }
}

//! Filesystem tools: `read`, `write`, `edit`, `ls`.

use super::sandbox::Sandbox;
use super::Outcome;
use serde_json::Value;

/// Cap on how much of a file a single `read` returns. Large enough for any
/// real source file, small enough that one call can't blow out the context
/// window.
const MAX_READ_BYTES: usize = 256 * 1024;
const DEFAULT_LINE_LIMIT: usize = 2000;

pub fn read(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(path) = input["path"].as_str() else {
        return Outcome::err("read requires a `path`");
    };
    let full = match sb.resolve(path) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let meta = match std::fs::metadata(&full) {
        Ok(m) => m,
        Err(e) => return Outcome::err(format!("cannot stat {path}: {e}")),
    };
    if meta.is_dir() {
        return Outcome::err(format!("{path} is a directory — use ls"));
    }
    let bytes = match std::fs::read(&full) {
        Ok(b) => b,
        Err(e) => return Outcome::err(format!("cannot read {path}: {e}")),
    };
    if looks_binary(&bytes) {
        return Outcome::err(format!(
            "{path} looks like a binary file ({} bytes)",
            bytes.len()
        ));
    }
    let truncated_bytes = bytes.len() > MAX_READ_BYTES;
    let slice = if truncated_bytes {
        &bytes[..MAX_READ_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);

    let offset = input["offset"].as_u64().unwrap_or(0) as usize;
    let limit = input["limit"].as_u64().unwrap_or(DEFAULT_LINE_LIMIT as u64) as usize;
    let all: Vec<&str> = text.lines().collect();
    let total = all.len();
    let shown: Vec<String> = all
        .iter()
        .enumerate()
        .skip(offset)
        .take(limit)
        // Line numbers make it possible for a follow-up `edit` to be precise.
        .map(|(i, l)| format!("{:>6}\t{l}", i + 1))
        .collect();

    if shown.is_empty() {
        return Outcome::ok(format!(
            "{path} is empty or offset {offset} is past its end"
        ));
    }
    let mut out = shown.join("\n");
    if offset + shown.len() < total || truncated_bytes {
        out.push_str(&format!(
            "\n\n[showing lines {}-{} of {total}{}]",
            offset + 1,
            offset + shown.len(),
            if truncated_bytes {
                ", file truncated at 256 KiB"
            } else {
                ""
            }
        ));
    }
    Outcome::ok(out)
}

pub fn write(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(path) = input["path"].as_str() else {
        return Outcome::err("write requires a `path`");
    };
    let content = input["content"].as_str().unwrap_or("");
    let full = match sb.resolve(path) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    if let Some(dir) = full.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            return Outcome::err(format!("cannot create {}: {e}", dir.display()));
        }
    }
    let existed = full.exists();
    match std::fs::write(&full, content) {
        Ok(()) => Outcome::ok(format!(
            "{} {path} ({} bytes, {} lines)",
            if existed { "overwrote" } else { "created" },
            content.len(),
            content.lines().count()
        )),
        Err(e) => Outcome::err(format!("cannot write {path}: {e}")),
    }
}

pub fn edit(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(path) = input["path"].as_str() else {
        return Outcome::err("edit requires a `path`");
    };
    let (Some(old), Some(new)) = (input["old"].as_str(), input["new"].as_str()) else {
        return Outcome::err("edit requires `old` and `new`");
    };
    if old.is_empty() {
        return Outcome::err("`old` must not be empty — use write to create a file");
    }
    if old == new {
        return Outcome::err("`old` and `new` are identical");
    }
    let full = match sb.resolve(path) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let text = match std::fs::read_to_string(&full) {
        Ok(t) => t,
        Err(e) => return Outcome::err(format!("cannot read {path}: {e}")),
    };

    let hits = text.matches(old).count();
    let replace_all = input["all"].as_bool().unwrap_or(false);
    match hits {
        0 => {
            return Outcome::err(format!(
                "`old` not found in {path}. It must match the file exactly, including indentation."
            ))
        }
        // Ambiguity is an error rather than a guess: replacing the wrong one of
        // several identical spans is a silent, hard-to-spot corruption.
        n if n > 1 && !replace_all => {
            return Outcome::err(format!(
                "`old` matches {n} times in {path} — add more surrounding context, or pass \"all\": true"
            ))
        }
        _ => {}
    }

    let updated = if replace_all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    match std::fs::write(&full, &updated) {
        Ok(()) => Outcome::ok(format!(
            "edited {path} ({} replacement{})",
            if replace_all { hits } else { 1 },
            if replace_all && hits != 1 { "s" } else { "" }
        )),
        Err(e) => Outcome::err(format!("cannot write {path}: {e}")),
    }
}

pub fn ls(input: &Value, sb: &Sandbox) -> Outcome {
    let path = input["path"].as_str().unwrap_or(".");
    let full = match sb.resolve(path) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let entries = match std::fs::read_dir(&full) {
        Ok(e) => e,
        Err(e) => return Outcome::err(format!("cannot list {path}: {e}")),
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        match entry.file_type() {
            Ok(t) if t.is_dir() => dirs.push(format!("{name}/")),
            Ok(_) => {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push(format!("{name} ({})", human_size(size)));
            }
            Err(_) => files.push(name),
        }
    }
    dirs.sort();
    files.sort();
    if dirs.is_empty() && files.is_empty() {
        return Outcome::ok(format!("{path} is empty"));
    }
    Outcome::ok(dirs.into_iter().chain(files).collect::<Vec<_>>().join("\n"))
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Heuristic binary detection: a NUL byte in the first 8 KiB. Cheap, and wrong
/// only for files that no one wants dumped into a chat window anyway.
pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|b| *b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let mut p = std::env::temp_dir();
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            p.push(format!("cc7fs-{tag}-{n}-{:?}", std::thread::current().id()));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self) -> &Path {
            &self.0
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
    fn read_returns_numbered_lines() {
        let t = Tmp::new("read");
        std::fs::write(t.path().join("f.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let o = read(&json!({"path": "f.txt"}), &t.sb());
        assert!(!o.is_error, "{}", o.text);
        assert!(o.text.contains("     1\talpha"), "{}", o.text);
        assert!(o.text.contains("     3\tgamma"), "{}", o.text);
    }

    #[test]
    fn read_honours_offset_and_limit() {
        let t = Tmp::new("window");
        let body: String = (1..=100).map(|i| format!("line{i}\n")).collect();
        std::fs::write(t.path().join("f.txt"), body).unwrap();
        let o = read(&json!({"path": "f.txt", "offset": 10, "limit": 5}), &t.sb());
        assert!(o.text.contains("line11"), "{}", o.text);
        assert!(!o.text.contains("line17"), "{}", o.text);
        assert!(o.text.contains("of 100"), "{}", o.text);
    }

    #[test]
    fn read_rejects_directories_and_binaries() {
        let t = Tmp::new("reject");
        std::fs::create_dir(t.path().join("d")).unwrap();
        std::fs::write(t.path().join("b.bin"), [0u8, 1, 2, 3]).unwrap();
        assert!(read(&json!({"path": "d"}), &t.sb()).is_error);
        assert!(read(&json!({"path": "b.bin"}), &t.sb()).is_error);
        assert!(read(&json!({"path": "missing"}), &t.sb()).is_error);
        assert!(read(&json!({}), &t.sb()).is_error);
    }

    #[test]
    fn read_cannot_escape_the_sandbox() {
        let t = Tmp::new("escape");
        assert!(read(&json!({"path": "../../etc/passwd"}), &t.sb()).is_error);
    }

    #[test]
    fn write_creates_parent_directories() {
        let t = Tmp::new("write");
        let o = write(&json!({"path": "a/b/c.txt", "content": "hi\n"}), &t.sb());
        assert!(!o.is_error, "{}", o.text);
        assert_eq!(
            std::fs::read_to_string(t.path().join("a/b/c.txt")).unwrap(),
            "hi\n"
        );
        assert!(o.text.contains("created"), "{}", o.text);

        let again = write(&json!({"path": "a/b/c.txt", "content": "bye\n"}), &t.sb());
        assert!(again.text.contains("overwrote"), "{}", again.text);
    }

    #[test]
    fn edit_replaces_a_unique_span() {
        let t = Tmp::new("edit");
        std::fs::write(t.path().join("f.rs"), "let a = 1;\nlet b = 2;\n").unwrap();
        let o = edit(
            &json!({"path": "f.rs", "old": "let b = 2;", "new": "let b = 3;"}),
            &t.sb(),
        );
        assert!(!o.is_error, "{}", o.text);
        let after = std::fs::read_to_string(t.path().join("f.rs")).unwrap();
        assert_eq!(after, "let a = 1;\nlet b = 3;\n");
    }

    #[test]
    fn edit_refuses_ambiguous_matches_unless_told_otherwise() {
        // Silently editing the wrong one of several identical spans is the
        // worst failure mode this tool has.
        let t = Tmp::new("ambig");
        std::fs::write(t.path().join("f.txt"), "x\nx\nx\n").unwrap();
        let o = edit(&json!({"path": "f.txt", "old": "x", "new": "y"}), &t.sb());
        assert!(o.is_error, "{}", o.text);
        assert!(o.text.contains("3 times"), "{}", o.text);
        assert_eq!(
            std::fs::read_to_string(t.path().join("f.txt")).unwrap(),
            "x\nx\nx\n"
        );

        let all = edit(
            &json!({"path": "f.txt", "old": "x", "new": "y", "all": true}),
            &t.sb(),
        );
        assert!(!all.is_error, "{}", all.text);
        assert_eq!(
            std::fs::read_to_string(t.path().join("f.txt")).unwrap(),
            "y\ny\ny\n"
        );
    }

    #[test]
    fn edit_reports_a_missing_span_without_writing() {
        let t = Tmp::new("miss");
        std::fs::write(t.path().join("f.txt"), "hello\n").unwrap();
        let o = edit(
            &json!({"path": "f.txt", "old": "nope", "new": "x"}),
            &t.sb(),
        );
        assert!(o.is_error);
        assert_eq!(
            std::fs::read_to_string(t.path().join("f.txt")).unwrap(),
            "hello\n"
        );
    }

    #[test]
    fn edit_rejects_degenerate_arguments() {
        let t = Tmp::new("degen");
        std::fs::write(t.path().join("f.txt"), "hello\n").unwrap();
        assert!(edit(&json!({"path": "f.txt", "old": "", "new": "x"}), &t.sb()).is_error);
        assert!(edit(&json!({"path": "f.txt", "old": "a", "new": "a"}), &t.sb()).is_error);
        assert!(edit(&json!({"path": "f.txt"}), &t.sb()).is_error);
    }

    #[test]
    fn ls_separates_directories_from_files() {
        let t = Tmp::new("ls");
        std::fs::create_dir(t.path().join("zdir")).unwrap();
        std::fs::write(t.path().join("afile.txt"), "abc").unwrap();
        let o = ls(&json!({"path": "."}), &t.sb());
        assert!(!o.is_error, "{}", o.text);
        let lines: Vec<&str> = o.text.lines().collect();
        assert_eq!(lines[0], "zdir/", "directories sort first: {:?}", lines);
        assert!(lines[1].starts_with("afile.txt"), "{:?}", lines);
    }

    #[test]
    fn ls_reports_an_empty_directory() {
        let t = Tmp::new("empty");
        assert!(ls(&json!({"path": "."}), &t.sb()).text.contains("empty"));
    }

    #[test]
    fn human_size_scales_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert!(human_size(5 * 1024 * 1024).ends_with("MiB"));
    }

    #[test]
    fn binary_detection_uses_nul_bytes() {
        assert!(looks_binary(&[b'a', 0, b'b']));
        assert!(!looks_binary(b"plain text"));
        assert!(!looks_binary(&[]));
    }
}

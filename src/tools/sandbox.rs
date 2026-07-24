//! Path confinement for every filesystem tool.
//!
//! Tool arguments are model output, which means they are untrusted input. The
//! single rule enforced here is that every path a tool touches must resolve
//! inside the session root. Without it, `../../.ssh/id_rsa` is a valid `read`
//! argument.
//!
//! Resolution is symlink-aware for paths that exist. For paths that do not yet
//! exist (the `write` case) the nearest existing ancestor is canonicalised and
//! the remainder is checked lexically, so a symlinked parent directory cannot
//! be used to escape either.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// Anchor a sandbox at `root`. Falls back to the path as given when it
    /// cannot be canonicalised, so a missing directory produces a clear
    /// per-operation error rather than failing at startup.
    pub fn new(root: impl AsRef<Path>) -> Sandbox {
        let root = root.as_ref();
        Sandbox {
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a tool-supplied path, rejecting anything outside the root.
    pub fn resolve(&self, raw: &str) -> Result<PathBuf, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("path is empty".into());
        }
        let candidate = {
            let p = Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.root.join(p)
            }
        };

        // Canonicalise the deepest existing ancestor so symlinks anywhere in
        // the path are followed, then re-attach the not-yet-existing tail.
        let mut existing = candidate.as_path();
        let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
        let resolved = loop {
            match existing.canonicalize() {
                Ok(c) => break c,
                Err(_) => match (existing.parent(), existing.file_name()) {
                    (Some(parent), Some(name)) => {
                        tail.push(name);
                        existing = parent;
                    }
                    // Ran out of ancestors without finding anything real.
                    _ => return Err(format!("cannot resolve path {raw:?}")),
                },
            }
        };

        let mut full = resolved;
        for name in tail.iter().rev() {
            full.push(name);
        }
        let full = lexical_normalize(&full);

        if !full.starts_with(&self.root) {
            return Err(format!(
                "path {raw:?} resolves outside the session root ({})",
                self.root.display()
            ));
        }
        Ok(full)
    }
}

/// Collapse `.` and `..` without touching the filesystem.
fn lexical_normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // Popping past the root leaves the root, which then fails the
                // containment check — the correct outcome.
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A throwaway directory that cleans itself up.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let mut p = std::env::temp_dir();
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            p.push(format!("cc7-{tag}-{n}-{:?}", std::thread::current().id()));
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn relative_paths_resolve_under_the_root() {
        let t = Tmp::new("rel");
        fs::write(t.path().join("a.txt"), "x").unwrap();
        let sb = Sandbox::new(t.path());
        let p = sb.resolve("a.txt").unwrap();
        assert!(p.starts_with(sb.root()));
        assert!(p.ends_with("a.txt"));
    }

    #[test]
    fn nested_and_not_yet_existing_paths_resolve() {
        let t = Tmp::new("new");
        fs::create_dir_all(t.path().join("sub")).unwrap();
        let sb = Sandbox::new(t.path());
        let p = sb.resolve("sub/deeper/new.txt").unwrap();
        assert!(p.starts_with(sb.root()));
        assert!(p.ends_with("new.txt"));
    }

    #[test]
    fn traversal_is_rejected() {
        let t = Tmp::new("esc");
        let sb = Sandbox::new(t.path());
        for bad in ["../outside.txt", "../../etc/passwd", "sub/../../../x"] {
            assert!(sb.resolve(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn absolute_paths_outside_the_root_are_rejected() {
        let t = Tmp::new("abs");
        let sb = Sandbox::new(t.path());
        assert!(sb.resolve("/etc/passwd").is_err());
        // An absolute path inside the root is fine.
        fs::write(t.path().join("ok.txt"), "x").unwrap();
        let inside = t.path().canonicalize().unwrap().join("ok.txt");
        assert!(sb.resolve(inside.to_str().unwrap()).is_ok());
    }

    #[test]
    fn interior_dot_dot_that_stays_inside_is_allowed() {
        let t = Tmp::new("dots");
        fs::create_dir_all(t.path().join("a/b")).unwrap();
        fs::write(t.path().join("a/f.txt"), "x").unwrap();
        let sb = Sandbox::new(t.path());
        assert!(sb.resolve("a/b/../f.txt").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_pointing_outside_are_rejected() {
        let outer = Tmp::new("outer");
        let inner = Tmp::new("inner");
        fs::write(outer.path().join("secret.txt"), "s").unwrap();
        std::os::unix::fs::symlink(outer.path(), inner.path().join("link")).unwrap();
        let sb = Sandbox::new(inner.path());
        assert!(
            sb.resolve("link/secret.txt").is_err(),
            "a symlinked directory must not be an escape hatch"
        );
    }

    #[test]
    fn empty_paths_are_rejected() {
        let t = Tmp::new("empty");
        let sb = Sandbox::new(t.path());
        assert!(sb.resolve("").is_err());
        assert!(sb.resolve("   ").is_err());
    }
}

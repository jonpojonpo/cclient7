//! Tool registry, dispatch, and the parallel executor.
//!
//! Tools are declared once, in `CATALOGUE`, and everything else derives from
//! that: the JSON schema sent to the API, the approval policy, and whether a
//! call is safe to run concurrently.

pub mod fs;
pub mod regex;
pub mod sandbox;
pub mod search;
pub mod shell;

use crate::api::types::ToolUse;
use sandbox::Sandbox;
use serde_json::{json, Value};

/// The result of one tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub is_error: bool,
}

impl Outcome {
    pub fn ok(text: impl Into<String>) -> Outcome {
        Outcome {
            text: text.into(),
            is_error: false,
        }
    }

    pub fn err(text: impl Into<String>) -> Outcome {
        Outcome {
            text: text.into(),
            is_error: true,
        }
    }

    /// One-line summary for the transcript.
    pub fn summary(&self) -> String {
        let first = self.text.lines().next().unwrap_or("").trim();
        let extra = self.text.lines().count().saturating_sub(1);
        if extra > 0 {
            format!(
                "{first} (+{extra} more line{})",
                if extra == 1 { "" } else { "s" }
            )
        } else {
            first.to_string()
        }
    }
}

/// Whether a tool changes anything outside the process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Risk {
    /// Observes only. Safe to run concurrently and without asking.
    Read,
    /// Writes to disk or runs arbitrary code. Serialised and gated.
    Write,
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub risk: Risk,
    schema: fn() -> Value,
}

fn s_read() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path relative to the session root."},
            "offset": {"type": "integer", "description": "First line to show, 0-indexed."},
            "limit": {"type": "integer", "description": "How many lines to show. Defaults to 2000."}
        },
        "required": ["path"]
    })
}

fn s_write() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path relative to the session root. Parent directories are created."},
            "content": {"type": "string", "description": "Full new contents of the file."}
        },
        "required": ["path", "content"]
    })
}

fn s_edit() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File to edit."},
            "old": {"type": "string", "description": "Exact text to replace, including indentation. Must be unique unless `all` is set."},
            "new": {"type": "string", "description": "Replacement text."},
            "all": {"type": "boolean", "description": "Replace every occurrence instead of requiring a unique match."}
        },
        "required": ["path", "old", "new"]
    })
}

fn s_ls() -> Value {
    json!({
        "type": "object",
        "properties": {"path": {"type": "string", "description": "Directory to list. Defaults to the session root."}}
    })
}

fn s_glob() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "Glob such as `*.rs` or `src/**/*.ts`. A pattern with no slash matches the file name at any depth."},
            "path": {"type": "string", "description": "Directory to search under. Defaults to the session root."}
        },
        "required": ["pattern"]
    })
}

fn s_grep() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "Regular expression. Supports . ^ $ [] \\d \\w \\s | () * + ? {m,n}."},
            "path": {"type": "string", "description": "Directory to search under. Defaults to the session root."},
            "glob": {"type": "string", "description": "Only search files whose path matches this glob."},
            "literal": {"type": "boolean", "description": "Treat `pattern` as literal text rather than a regex."},
            "ignore_case": {"type": "boolean", "description": "Case-insensitive matching."}
        },
        "required": ["pattern"]
    })
}

fn s_bash() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "Shell command, run from the session root."},
            "timeout_ms": {"type": "integer", "description": "Wall-clock limit in milliseconds. Defaults to 120000, capped at 600000."}
        },
        "required": ["command"]
    })
}

pub const CATALOGUE: &[Tool] = &[
    Tool {
        name: "read",
        description: "Read a text file with line numbers. Use `offset` and `limit` for large files.",
        risk: Risk::Read,
        schema: s_read,
    },
    Tool {
        name: "ls",
        description: "List the entries of a directory.",
        risk: Risk::Read,
        schema: s_ls,
    },
    Tool {
        name: "glob",
        description: "Find files by glob pattern. Fast; prefer it over shelling out to `find`.",
        risk: Risk::Read,
        schema: s_glob,
    },
    Tool {
        name: "grep",
        description: "Search file contents by regular expression. Prefer it over shelling out to `grep`.",
        risk: Risk::Read,
        schema: s_grep,
    },
    Tool {
        name: "write",
        description: "Write a file, creating it and any parent directories. Overwrites existing contents.",
        risk: Risk::Write,
        schema: s_write,
    },
    Tool {
        name: "edit",
        description: "Replace an exact span of text in a file. `old` must match the file byte for byte and be unique unless `all` is set.",
        risk: Risk::Write,
        schema: s_edit,
    },
    Tool {
        name: "bash",
        description: "Run a shell command from the session root and capture its output.",
        risk: Risk::Write,
        schema: s_bash,
    },
];

pub fn find(name: &str) -> Option<&'static Tool> {
    CATALOGUE.iter().find(|t| t.name == name)
}

/// The `tools` array for a Messages API request.
pub fn api_schema() -> Vec<Value> {
    CATALOGUE
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": (t.schema)(),
            })
        })
        .collect()
}

/// Run one tool by name.
pub fn execute(name: &str, input: &Value, sb: &Sandbox) -> Outcome {
    match name {
        "read" => fs::read(input, sb),
        "write" => fs::write(input, sb),
        "edit" => fs::edit(input, sb),
        "ls" => fs::ls(input, sb),
        "glob" => search::glob(input, sb),
        "grep" => search::grep(input, sb),
        "bash" => shell::bash(input, sb),
        // The model asked for a tool that does not exist. Reporting it as a
        // tool error lets the model recover; failing the turn does not.
        other => Outcome::err(format!(
            "unknown tool {other:?}. Available: {}",
            CATALOGUE
                .iter()
                .map(|t| t.name)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// When to ask before running a mutating tool.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    /// Prompt before every write, edit, or shell command.
    Ask,
    /// Run everything without prompting.
    Trust,
    /// Refuse mutating tools outright.
    ReadOnly,
}

/// What the executor decided to do with a call, before running it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Run,
    Deny,
}

/// Run a batch of tool calls, returning `(tool_use_id, outcome)` in request
/// order.
///
/// Read-only calls run concurrently — a model that asks for six greps at once
/// should not pay for them serially. Mutating calls run one at a time, in
/// order: two edits to the same file must not interleave, and the approval
/// prompt needs the terminal to itself.
///
/// `approve` is consulted on the calling thread, before anything is spawned.
pub fn run_all(
    calls: &[ToolUse],
    sb: &Sandbox,
    policy: Policy,
    approve: &mut dyn FnMut(&ToolUse) -> bool,
    on_finish: &mut dyn FnMut(&ToolUse, &Outcome),
) -> Vec<(String, Outcome)> {
    let mut results: Vec<Option<Outcome>> = vec![None; calls.len()];

    // Decide everything up front so approval prompts appear as one batch
    // rather than interleaved with running work.
    let mut decisions = Vec::with_capacity(calls.len());
    for call in calls {
        // A tool we cannot classify is treated as mutating: fail closed.
        let risk = find(&call.name).map(|t| t.risk).unwrap_or(Risk::Write);
        let decision = match (risk, policy) {
            (Risk::Read, _) | (_, Policy::Trust) => Decision::Run,
            (Risk::Write, Policy::ReadOnly) => Decision::Deny,
            (Risk::Write, Policy::Ask) => {
                if approve(call) {
                    Decision::Run
                } else {
                    Decision::Deny
                }
            }
        };
        decisions.push((risk, decision));
    }

    // Phase 1: every approved read-only call, concurrently.
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (i, call) in calls.iter().enumerate() {
            if decisions[i] != (Risk::Read, Decision::Run) {
                continue;
            }
            let sb = sb.clone();
            let name = call.name.clone();
            let input = call.input.clone();
            handles.push((i, scope.spawn(move || execute(&name, &input, &sb))));
        }
        for (i, h) in handles {
            results[i] = Some(
                h.join()
                    .unwrap_or_else(|_| Outcome::err("tool panicked — this is a bug in cclient7")),
            );
        }
    });

    // Phase 2: everything else, serially and in order.
    for (i, call) in calls.iter().enumerate() {
        if results[i].is_some() {
            continue;
        }
        results[i] = Some(match decisions[i].1 {
            Decision::Deny => Outcome::err(format!(
                "the user declined to run {}. Ask what to do instead — do not retry.",
                call.name
            )),
            Decision::Run => execute(&call.name, &call.input, sb),
        });
    }

    calls
        .iter()
        .zip(results)
        .map(|(call, outcome)| {
            let outcome = outcome.unwrap_or_else(|| Outcome::err("tool did not run"));
            on_finish(call, &outcome);
            (call.id.clone(), outcome)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let mut p = std::env::temp_dir();
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            p.push(format!("cc7tm-{tag}-{n}-{:?}", std::thread::current().id()));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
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

    fn call(id: &str, name: &str, input: Value) -> ToolUse {
        ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    fn run(calls: &[ToolUse], sb: &Sandbox, policy: Policy) -> Vec<(String, Outcome)> {
        run_all(calls, sb, policy, &mut |_| true, &mut |_, _| {})
    }

    #[test]
    fn schema_covers_every_tool_and_is_well_formed() {
        let schema = api_schema();
        assert_eq!(schema.len(), CATALOGUE.len());
        for t in &schema {
            assert!(t["name"].is_string());
            assert!(!t["description"].as_str().unwrap().is_empty());
            assert_eq!(t["input_schema"]["type"], "object");
            assert!(t["input_schema"]["properties"].is_object());
        }
    }

    #[test]
    fn tool_names_are_unique() {
        let mut names: Vec<&str> = CATALOGUE.iter().map(|t| t.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }

    #[test]
    fn every_catalogued_tool_dispatches() {
        // Guards against adding to CATALOGUE without wiring up `execute`.
        let t = Tmp::new("dispatch");
        for tool in CATALOGUE {
            let out = execute(tool.name, &json!({}), &t.sb());
            assert!(
                !out.text.starts_with("unknown tool"),
                "{} is catalogued but not dispatched",
                tool.name
            );
        }
    }

    #[test]
    fn unknown_tools_are_reported_as_recoverable_errors() {
        let t = Tmp::new("unknown");
        let o = execute("teleport", &json!({}), &t.sb());
        assert!(o.is_error);
        assert!(o.text.contains("Available:"), "{}", o.text);
    }

    #[test]
    fn results_come_back_in_request_order() {
        let t = Tmp::new("order");
        std::fs::write(t.0.join("a.txt"), "A").unwrap();
        std::fs::write(t.0.join("b.txt"), "B").unwrap();
        std::fs::write(t.0.join("c.txt"), "C").unwrap();
        let calls = vec![
            call("1", "read", json!({"path": "a.txt"})),
            call("2", "read", json!({"path": "b.txt"})),
            call("3", "read", json!({"path": "c.txt"})),
        ];
        let out = run(&calls, &t.sb(), Policy::Trust);
        let ids: Vec<&str> = out.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["1", "2", "3"]);
        assert!(out[0].1.text.contains('A'));
        assert!(out[2].1.text.contains('C'));
    }

    #[test]
    fn read_only_calls_run_concurrently() {
        let t = Tmp::new("parallel");
        let calls: Vec<ToolUse> = (0..4)
            .map(|i| call(&i.to_string(), "grep", json!({"pattern": "zzz_no_match"})))
            .collect();
        let out = run(&calls, &t.sb(), Policy::Trust);
        assert_eq!(out.len(), 4);
        for (_, o) in &out {
            assert!(!o.is_error, "{}", o.text);
        }
    }

    #[test]
    fn mutating_calls_are_serialised_in_order() {
        // Interleaving these would lose an edit; the sequence only succeeds if
        // each runs to completion before the next starts.
        let t = Tmp::new("serial");
        std::fs::write(t.0.join("f.txt"), "start\n").unwrap();
        let calls = vec![
            call(
                "1",
                "edit",
                json!({"path": "f.txt", "old": "start", "new": "one"}),
            ),
            call(
                "2",
                "edit",
                json!({"path": "f.txt", "old": "one", "new": "two"}),
            ),
            call(
                "3",
                "edit",
                json!({"path": "f.txt", "old": "two", "new": "three"}),
            ),
        ];
        let out = run(&calls, &t.sb(), Policy::Trust);
        for (id, o) in &out {
            assert!(!o.is_error, "call {id} failed: {}", o.text);
        }
        assert_eq!(
            std::fs::read_to_string(t.0.join("f.txt")).unwrap(),
            "three\n"
        );
    }

    #[test]
    fn ask_policy_prompts_only_for_mutating_tools() {
        let t = Tmp::new("ask");
        std::fs::write(t.0.join("f.txt"), "x").unwrap();
        let prompts = AtomicUsize::new(0);
        let calls = vec![
            call("1", "read", json!({"path": "f.txt"})),
            call("2", "write", json!({"path": "g.txt", "content": "y"})),
        ];
        let out = run_all(
            &calls,
            &t.sb(),
            Policy::Ask,
            &mut |_| {
                prompts.fetch_add(1, Ordering::SeqCst);
                true
            },
            &mut |_, _| {},
        );
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            1,
            "only the write should prompt"
        );
        assert!(!out[1].1.is_error, "{}", out[1].1.text);
        assert!(t.0.join("g.txt").exists());
    }

    #[test]
    fn declining_a_call_reports_it_without_running_it() {
        let t = Tmp::new("deny");
        let calls = vec![call(
            "1",
            "write",
            json!({"path": "nope.txt", "content": "x"}),
        )];
        let out = run_all(&calls, &t.sb(), Policy::Ask, &mut |_| false, &mut |_, _| {});
        assert!(out[0].1.is_error);
        assert!(out[0].1.text.contains("declined"), "{}", out[0].1.text);
        assert!(
            !t.0.join("nope.txt").exists(),
            "a declined write must not happen"
        );
    }

    #[test]
    fn read_only_policy_blocks_mutating_tools_without_prompting() {
        let t = Tmp::new("ro");
        std::fs::write(t.0.join("f.txt"), "x").unwrap();
        let prompts = AtomicUsize::new(0);
        let calls = vec![
            call("1", "read", json!({"path": "f.txt"})),
            call("2", "write", json!({"path": "created.txt", "content": "x"})),
        ];
        let out = run_all(
            &calls,
            &t.sb(),
            Policy::ReadOnly,
            &mut |_| {
                prompts.fetch_add(1, Ordering::SeqCst);
                true
            },
            &mut |_, _| {},
        );
        assert_eq!(
            prompts.load(Ordering::SeqCst),
            0,
            "read-only must not prompt"
        );
        assert!(!out[0].1.is_error);
        assert!(out[1].1.is_error);
        assert!(!t.0.join("created.txt").exists());
    }

    #[test]
    fn unknown_tools_are_treated_as_mutating_for_approval() {
        // Fail closed: a tool we cannot classify must not run unprompted.
        let t = Tmp::new("unknownrisk");
        let calls = vec![call("1", "mystery", json!({}))];
        let prompted = AtomicUsize::new(0);
        run_all(
            &calls,
            &t.sb(),
            Policy::Ask,
            &mut |_| {
                prompted.fetch_add(1, Ordering::SeqCst);
                false
            },
            &mut |_, _| {},
        );
        assert_eq!(prompted.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_finish_callback_fires_once_per_call_in_order() {
        let t = Tmp::new("cb");
        std::fs::write(t.0.join("f.txt"), "x").unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let calls = vec![
            call("1", "read", json!({"path": "f.txt"})),
            call("2", "ls", json!({})),
        ];
        run_all(
            &calls,
            &t.sb(),
            Policy::Trust,
            &mut |_| true,
            &mut |c, _| seen.borrow_mut().push(c.id.clone()),
        );
        assert_eq!(*seen.borrow(), vec!["1".to_string(), "2".to_string()]);
    }

    #[test]
    fn an_empty_batch_is_handled() {
        let t = Tmp::new("emptybatch");
        assert!(run(&[], &t.sb(), Policy::Trust).is_empty());
    }

    #[test]
    fn outcome_summary_is_one_line() {
        assert_eq!(Outcome::ok("only line").summary(), "only line");
        assert_eq!(
            Outcome::ok("first\nsecond\nthird").summary(),
            "first (+2 more lines)"
        );
        assert_eq!(
            Outcome::ok("first\nsecond").summary(),
            "first (+1 more line)"
        );
    }
}

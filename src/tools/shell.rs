//! The `bash` tool.
//!
//! Commands are model output executed on the user's machine, so this is the
//! single most dangerous thing the program does. Two mitigations live here —
//! a wall-clock timeout and an output cap — and a third, approval, lives in
//! the caller (`tools::Policy`), because it needs the terminal.
//!
//! What is deliberately *not* here is a blocklist of "dangerous" commands.
//! Substring-matching for `rm -rf` gives the appearance of safety while being
//! trivially bypassed by any equivalent phrasing; the honest control is the
//! approval prompt, which shows the user the exact command before it runs.

use super::sandbox::Sandbox;
use super::Outcome;
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Output cap. A runaway `find /` should not be able to fill the context
/// window (or the terminal scrollback).
const MAX_OUTPUT_BYTES: usize = 96 * 1024;

pub fn bash(input: &Value, sb: &Sandbox) -> Outcome {
    let Some(command) = input["command"].as_str() else {
        return Outcome::err("bash requires a `command`");
    };
    if command.trim().is_empty() {
        return Outcome::err("command is empty");
    }
    let timeout = Duration::from_millis(
        input["timeout_ms"]
            .as_u64()
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(100, MAX_TIMEOUT_MS),
    );

    let shell = if cfg!(windows) { "cmd" } else { "bash" };
    let flag = if cfg!(windows) { "/C" } else { "-c" };

    let mut child = match Command::new(shell)
        .arg(flag)
        .arg(command)
        .current_dir(sb.root())
        // No stdin: an interactive command would otherwise block until the
        // timeout instead of failing immediately.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Outcome::err(format!("cannot start {shell}: {e}")),
    };

    // Drain both pipes on their own threads. Reading them inline would
    // deadlock as soon as a command fills one pipe's buffer while we wait on
    // the other.
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_handle = std::thread::spawn(move || read_capped(&mut stdout));
    let err_handle = std::thread::spawn(move || read_capped(&mut stderr));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Outcome::err(format!("cannot wait on process: {e}")),
        }
    };

    // Killing the child closes the pipes, so these joins always complete.
    let (stdout, out_clipped) = out_handle.join().unwrap_or_default();
    let (stderr, err_clipped) = err_handle.join().unwrap_or_default();

    let mut text = String::new();
    if !stdout.is_empty() {
        text.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if out_clipped || err_clipped {
        text.push_str(&format!(
            "\n[output truncated at {} KiB]",
            MAX_OUTPUT_BYTES / 1024
        ));
    }

    match status {
        _ if timed_out => {
            text.push_str(&format!("\n[killed after {} ms]", timeout.as_millis()));
            Outcome::err(text)
        }
        Some(s) if s.success() => {
            if text.trim().is_empty() {
                text = "(no output)".into();
            }
            Outcome::ok(text)
        }
        Some(s) => {
            let code = s
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into());
            text.push_str(&format!("\n[exit status {code}]"));
            Outcome::err(text)
        }
        None => Outcome::err(text),
    }
}

/// Read to EOF, keeping at most `MAX_OUTPUT_BYTES`. Returns `(text, clipped)`.
fn read_capped(src: &mut Option<impl Read>) -> (String, bool) {
    let Some(r) = src.as_mut() else {
        return (String::new(), false);
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut clipped = false;
    loop {
        match r.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < MAX_OUTPUT_BYTES {
                    let room = MAX_OUTPUT_BYTES - buf.len();
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                    if n > room {
                        clipped = true;
                    }
                } else {
                    // Keep draining so the child is never blocked on a full
                    // pipe; just stop keeping the bytes.
                    clipped = true;
                }
            }
        }
    }
    (String::from_utf8_lossy(&buf).into_owned(), clipped)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sb() -> Sandbox {
        Sandbox::new(std::env::temp_dir())
    }

    #[test]
    fn captures_stdout() {
        let o = bash(&json!({"command": "echo hello"}), &sb());
        assert!(!o.is_error, "{}", o.text);
        assert!(o.text.contains("hello"), "{}", o.text);
    }

    #[test]
    fn captures_stderr_and_reports_exit_status() {
        let o = bash(&json!({"command": "echo oops >&2; exit 3"}), &sb());
        assert!(o.is_error);
        assert!(o.text.contains("oops"), "{}", o.text);
        assert!(o.text.contains("exit status 3"), "{}", o.text);
    }

    #[test]
    fn successful_silent_commands_say_so() {
        let o = bash(&json!({"command": "true"}), &sb());
        assert!(!o.is_error);
        assert!(o.text.contains("no output"), "{}", o.text);
    }

    #[test]
    fn runs_in_the_sandbox_root() {
        let o = bash(&json!({"command": "pwd"}), &sb());
        let root = sb().root().to_string_lossy().into_owned();
        assert!(
            o.text.trim().contains(root.trim_end_matches('/')),
            "{} vs {root}",
            o.text
        );
    }

    #[test]
    fn a_hung_command_is_killed_at_the_timeout() {
        let start = Instant::now();
        let o = bash(&json!({"command": "sleep 30", "timeout_ms": 300}), &sb());
        assert!(o.is_error);
        assert!(o.text.contains("killed after"), "{}", o.text);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timeout was not enforced"
        );
    }

    #[test]
    fn a_command_reading_stdin_does_not_hang() {
        // stdin is /dev/null, so `cat` should hit EOF immediately.
        let start = Instant::now();
        let o = bash(&json!({"command": "cat", "timeout_ms": 5000}), &sb());
        assert!(!o.is_error, "{}", o.text);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn large_output_is_capped_without_deadlocking() {
        // A command whose output exceeds the pipe buffer would deadlock a
        // naive implementation that waits before reading.
        let start = Instant::now();
        let o = bash(
            &json!({"command": "head -c 3000000 /dev/zero | tr '\\0' 'a'", "timeout_ms": 20000}),
            &sb(),
        );
        assert!(
            o.text.contains("truncated"),
            "{}",
            &o.text[..o.text.len().min(200)]
        );
        assert!(o.text.len() < MAX_OUTPUT_BYTES + 4096);
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "capped read should not stall"
        );
    }

    #[test]
    fn rejects_missing_or_empty_commands() {
        assert!(bash(&json!({}), &sb()).is_error);
        assert!(bash(&json!({"command": "   "}), &sb()).is_error);
    }

    #[test]
    fn timeout_is_clamped_to_a_sane_range() {
        // A huge requested timeout must not become an unbounded wait.
        let o = bash(
            &json!({"command": "echo ok", "timeout_ms": 99_999_999_u64}),
            &sb(),
        );
        assert!(!o.is_error, "{}", o.text);
    }
}

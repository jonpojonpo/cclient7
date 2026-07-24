//! Visual furniture: the splash screen, tool cards, notices, and the status
//! line. Everything here returns a `String` rather than printing, so the
//! pieces are testable and the caller decides when they hit the terminal.

use super::ascii;
use super::markdown::Renderer;
use super::theme::*;
use super::{display_width, truncate};
use crate::api::models::{self, ModelInfo};
use crate::api::types::{ToolUse, Usage};
use crate::tools::{Outcome, Policy};

/// Startup banner: wordmark, a strip of generative art, and the session facts.
pub fn splash(theme: &Theme, width: usize, model: &ModelInfo, root: &str, seed: u64) -> String {
    let mut out = String::new();
    out.push('\n');

    let letters = ascii::banner("CCLIENT7", theme);
    // The wordmark is 48 cells wide; on a narrow terminal a gradient word
    // reads better than a clipped banner.
    if letters.first().is_some_and(|r| display_width(r) <= width) {
        for row in letters {
            out.push_str(&row);
            out.push('\n');
        }
    } else {
        out.push_str(&gradient(theme, "CCLIENT7"));
        out.push('\n');
    }

    for row in ascii::art(
        ascii::Art::pick(seed),
        width.saturating_sub(1),
        3,
        seed,
        theme,
    ) {
        out.push_str(&row);
        out.push('\n');
    }

    out.push('\n');
    let facts = [
        ("model", model.label().to_string()),
        ("window", format!("{}k ctx", model.context_window() / 1000)),
        ("root", truncate(root, width.saturating_sub(14))),
    ];
    for (k, v) in facts {
        out.push_str(&format!(
            "  {}{k:>7}{}  {}{}{}\n",
            theme.muted.fg(),
            RESET,
            theme.fg.fg(),
            truncate(&v, width.saturating_sub(13)),
            RESET
        ));
    }
    out.push_str(&format!(
        "\n  {}{}{}\n\n",
        theme.muted.fg(),
        truncate(
            "/help for commands · /art for pictures · Ctrl-C interrupts",
            width.saturating_sub(3)
        ),
        RESET
    ));
    out
}

/// The input prompt.
pub fn prompt(theme: &Theme) -> String {
    format!("{}{BOLD}❯{RESET} ", theme.accent.fg())
}

/// A labelled rule, used to separate turns.
pub fn rule(theme: &Theme, width: usize, label: &str) -> String {
    let w = width.saturating_sub(1);
    if label.is_empty() {
        return format!("{}\n", gradient(theme, &"─".repeat(w)));
    }
    let used = display_width(label) + 4;
    format!(
        "{}──{} {}{label}{} {}{}\n",
        theme.muted.fg(),
        RESET,
        theme.accent.fg(),
        RESET,
        theme.muted.fg().to_string() + &"─".repeat(w.saturating_sub(used)),
        RESET
    )
}

/// Header shown when the model starts calling a tool.
pub fn tool_card(theme: &Theme, width: usize, call: &ToolUse) -> String {
    let head = format!("{}⏵ {BOLD}{}{RESET}", theme.accent3.fg(), call.name);
    let detail = tool_detail(call);
    if detail.is_empty() {
        return format!("{head}\n");
    }
    let room = width.saturating_sub(display_width(&call.name) + 4);
    format!(
        "{head} {}{}{}\n",
        theme.muted.fg(),
        truncate(&detail, room),
        RESET
    )
}

/// The most informative single argument of a call, for one-line display.
pub fn tool_detail(call: &ToolUse) -> String {
    let s = |k: &str| call.input[k].as_str().unwrap_or("").to_string();
    match call.name.as_str() {
        "bash" => s("command").replace('\n', " ; "),
        "read" | "write" | "edit" | "ls" => s("path"),
        "glob" => s("pattern"),
        "grep" => {
            let p = s("pattern");
            match call.input["glob"].as_str() {
                Some(g) if !g.is_empty() => format!("{p}  in {g}"),
                _ => p,
            }
        }
        // Unknown tool: show compact JSON so the call is not a mystery.
        _ => {
            let raw = call.input.to_string();
            if raw == "{}" {
                String::new()
            } else {
                raw
            }
        }
    }
}

/// One-line result for a finished tool call.
pub fn tool_result(theme: &Theme, width: usize, outcome: &Outcome) -> String {
    let (mark, colour) = if outcome.is_error {
        ("✗", theme.err)
    } else {
        ("✓", theme.ok)
    };
    let room = width.saturating_sub(5);
    format!(
        "  {}{mark}{} {}{}{}\n",
        colour.fg(),
        RESET,
        theme.muted.fg(),
        truncate(&outcome.summary(), room),
        RESET
    )
}

/// Full-width approval request for a mutating tool.
pub fn approval(theme: &Theme, width: usize, call: &ToolUse) -> String {
    let w = width.saturating_sub(1);
    let mut out = String::new();
    out.push_str(&format!(
        "\n{}╭─ {BOLD}approve{RESET}{} {}{}\n",
        theme.warn.fg(),
        theme.warn.fg(),
        "─".repeat(w.saturating_sub(12)),
        RESET
    ));
    out.push_str(&format!(
        "{}│{} {}{BOLD}{}{RESET}\n",
        theme.warn.fg(),
        RESET,
        theme.accent.fg(),
        call.name
    ));
    // Wrap rather than truncate: the user is authorising this exact command,
    // so hiding part of it would defeat the prompt.
    for line in super::wrap(&tool_detail(call), w.saturating_sub(2)) {
        out.push_str(&format!(
            "{}│{} {}{line}{}\n",
            theme.warn.fg(),
            RESET,
            theme.fg.fg(),
            RESET
        ));
    }
    out.push_str(&format!("{}╰{}{}\n", theme.warn.fg(), "─".repeat(w), RESET));
    out.push_str(&format!(
        "  {}{}{}\n",
        theme.muted.fg(),
        truncate("[y] run  [n] skip  [a] allow all  [q] stop", w),
        RESET
    ));
    out
}

/// An out-of-band message from the client itself.
pub fn notice(theme: &Theme, text: &str) -> String {
    format!("{}‹ {text} ›{}\n", theme.muted.fg(), RESET)
}

/// An error, with an optional actionable hint.
pub fn error_box(
    theme: &Theme,
    width: usize,
    title: &str,
    body: &str,
    hint: Option<&str>,
) -> String {
    let w = width.saturating_sub(1);
    let mut out = String::new();
    out.push_str(&format!(
        "\n{}╭─ {BOLD}{title}{RESET}{} {}{}\n",
        theme.err.fg(),
        theme.err.fg(),
        "─".repeat(w.saturating_sub(display_width(title) + 5)),
        RESET
    ));
    for line in super::wrap(body, w.saturating_sub(2)) {
        out.push_str(&format!(
            "{}│{} {}{line}{}\n",
            theme.err.fg(),
            RESET,
            theme.fg.fg(),
            RESET
        ));
    }
    if let Some(h) = hint {
        for line in super::wrap(h, w.saturating_sub(2)) {
            out.push_str(&format!(
                "{}│{} {}{line}{}\n",
                theme.err.fg(),
                RESET,
                theme.muted.fg(),
                RESET
            ));
        }
    }
    out.push_str(&format!("{}╰{}{}\n", theme.err.fg(), "─".repeat(w), RESET));
    out
}

/// The per-turn footer: tokens, cache hit rate, cost, elapsed time.
pub fn status(
    theme: &Theme,
    model_id: &str,
    usage: &Usage,
    session_total: &Usage,
    elapsed: std::time::Duration,
) -> String {
    let mut parts: Vec<String> = vec![format!(
        "{} in / {} out",
        human(usage.prompt_tokens()),
        human(usage.output_tokens)
    )];

    if usage.prompt_tokens() > 0 {
        let rate = usage.cache_hit_rate();
        // The cache rate is the number most worth watching in an agent loop:
        // a low one means something invalidated the prefix.
        let colour = if rate > 0.5 {
            theme.ok
        } else if rate > 0.1 {
            theme.warn
        } else {
            theme.muted
        };
        parts.push(format!(
            "{}{:.0}% cached{}{}",
            colour.fg(),
            rate * 100.0,
            RESET,
            theme.muted.fg()
        ));
    }
    if let Some(cost) = models::estimate_cost(model_id, session_total) {
        parts.push(format!("~${cost:.4} session"));
    }
    parts.push(format!("{:.1}s", elapsed.as_secs_f64()));

    format!("{}  {}{}\n", theme.muted.fg(), parts.join("  ·  "), RESET)
}

fn human(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// `/help` output.
pub fn help(theme: &Theme, width: usize) -> String {
    const BODY: &str = "\
## commands

| command | what it does |
|---|---|
| `/model [name]` | show or switch model — a prefix works, e.g. `/model haiku` |
| `/models [refresh]` | every model your key can reach, live from the API |
| `/effort <level>` | reasoning effort, limited to what the model supports |
| `/theme [name]` | palette: vapor, matrix, ember, ice, mono |
| `/art [kind] [seed]` | draw: {ART_KINDS} |
| `/banner <text>` | render text as block letters |
| `/tools` | the tools the model can call |
| `/policy <mode>` | ask, trust, or read-only |
| `/clear` | forget the conversation |
| `/usage` | token and cost totals |
| `/system` | show the system prompt |
| `/quit` | leave |

## keys

| key | what it does |
|---|---|
| `Ctrl-C` | interrupt a response; again on an empty line to quit |
| `Ctrl-D` | quit |
| `Ctrl-J` | newline instead of send |
| `Ctrl-L` | clear the screen |
| `Ctrl-U` / `Ctrl-W` | delete to line start / previous word |
| `up` / `down` | walk input history |
";
    // Generated from the real table so the help and the command cannot drift.
    Renderer::render_all(
        *theme,
        width,
        &BODY.replace("{ART_KINDS}", &super::art_cmd::kind_names()),
    )
}

/// `/tools` output.
pub fn tools_table(theme: &Theme, width: usize, policy: Policy) -> String {
    let mut md = String::from("| tool | risk | what it does |\n|---|---|---|\n");
    for t in crate::tools::CATALOGUE {
        let risk = match t.risk {
            crate::tools::Risk::Read => "read",
            crate::tools::Risk::Write => "write",
        };
        md.push_str(&format!("| `{}` | {risk} | {} |\n", t.name, t.description));
    }
    md.push_str(&format!(
        "\nRead tools run in parallel. {}\n",
        match policy {
            Policy::Ask => "Write tools ask before running.",
            Policy::Trust => "Every tool runs without asking.",
            Policy::ReadOnly => "Write tools are refused.",
        }
    ));
    Renderer::render_all(*theme, width, &md)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::tests_support::strip_ansi;
    use serde_json::json;

    fn th() -> Theme {
        Theme::default_theme()
    }

    fn model() -> ModelInfo {
        ModelInfo {
            id: "claude-opus-5".into(),
            display_name: "Claude Opus 5".into(),
            max_input_tokens: Some(1_000_000),
            max_tokens: Some(64_000),
            capabilities: json!({}),
        }
    }

    fn call(name: &str, input: serde_json::Value) -> ToolUse {
        ToolUse {
            id: "t1".into(),
            name: name.into(),
            input,
        }
    }

    #[test]
    fn splash_mentions_the_model_and_root() {
        let s = strip_ansi(&splash(&th(), 100, &model(), "/home/dev/proj", 1));
        assert!(s.contains("Claude Opus 5"), "{s}");
        assert!(s.contains("/home/dev/proj"), "{s}");
        assert!(s.contains("1000k ctx"), "{s}");
    }

    #[test]
    fn splash_fits_narrow_terminals() {
        for w in [20usize, 40, 60, 80, 120] {
            let s = strip_ansi(&splash(&th(), w, &model(), "/tmp/some/project", 3));
            for line in s.lines() {
                assert!(display_width(line) <= w, "width {w} overflowed: {line:?}");
            }
        }
    }

    #[test]
    fn tool_detail_picks_the_informative_argument() {
        assert_eq!(
            tool_detail(&call("read", json!({"path": "src/a.rs"}))),
            "src/a.rs"
        );
        assert_eq!(
            tool_detail(&call("glob", json!({"pattern": "*.rs"}))),
            "*.rs"
        );
        assert_eq!(
            tool_detail(&call("grep", json!({"pattern": "fn", "glob": "*.rs"}))),
            "fn  in *.rs"
        );
        // A multi-line command must stay on one line in the card.
        assert!(!tool_detail(&call("bash", json!({"command": "a\nb"}))).contains('\n'));
    }

    #[test]
    fn unknown_tools_still_show_their_arguments() {
        assert!(tool_detail(&call("mystery", json!({"x": 1}))).contains('x'));
        assert_eq!(tool_detail(&call("mystery", json!({}))), "");
    }

    #[test]
    fn tool_card_and_result_are_single_lines_within_width() {
        for w in [30usize, 80] {
            let card = tool_card(&th(), w, &call("bash", json!({"command": "x".repeat(400)})));
            assert_eq!(card.lines().count(), 1);
            assert!(
                display_width(&strip_ansi(&card)) <= w,
                "card overflowed at {w}"
            );

            let res = tool_result(&th(), w, &Outcome::ok("y".repeat(400)));
            assert_eq!(res.lines().count(), 1);
            assert!(
                display_width(&strip_ansi(&res)) <= w,
                "result overflowed at {w}"
            );
        }
    }

    #[test]
    fn tool_result_marks_errors_distinctly() {
        assert!(strip_ansi(&tool_result(&th(), 80, &Outcome::ok("fine"))).contains('✓'));
        assert!(strip_ansi(&tool_result(&th(), 80, &Outcome::err("broke"))).contains('✗'));
    }

    #[test]
    fn approval_shows_the_whole_command() {
        // Truncating what the user is authorising would defeat the prompt.
        let cmd = "rm -rf ".to_string() + &"deep/path/".repeat(20);
        let a = strip_ansi(&approval(&th(), 60, &call("bash", json!({"command": cmd}))));
        assert!(a.contains("rm -rf"), "{a}");
        let visible: String = a.replace(['│', '\n', ' '], "");
        assert!(
            visible.contains(&"deep/path/".repeat(4)),
            "command was truncated: {a}"
        );
        assert!(a.contains("[y]") && a.contains("[n]"), "{a}");
    }

    #[test]
    fn status_reports_tokens_cache_and_cost() {
        let u = Usage {
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_input_tokens: 9000,
            cache_creation_input_tokens: 0,
        };
        let s = strip_ansi(&status(
            &th(),
            "claude-opus-5",
            &u,
            &u,
            std::time::Duration::from_secs(2),
        ));
        assert!(s.contains("10.0k in"), "{s}");
        assert!(s.contains("500 out"), "{s}");
        assert!(s.contains("90% cached"), "{s}");
        assert!(s.contains('$'), "{s}");
        assert!(s.contains("2.0s"), "{s}");
    }

    #[test]
    fn status_omits_cost_for_models_with_no_price_entry() {
        let u = Usage {
            input_tokens: 10,
            ..Default::default()
        };
        let s = strip_ansi(&status(
            &th(),
            "some-future-model",
            &u,
            &u,
            std::time::Duration::ZERO,
        ));
        assert!(!s.contains('$'), "must not invent a price: {s}");
    }

    #[test]
    fn human_readable_token_counts() {
        assert_eq!(human(999), "999");
        assert_eq!(human(1500), "1.5k");
        assert_eq!(human(2_400_000), "2.4M");
    }

    #[test]
    fn help_lists_every_documented_command() {
        let h = strip_ansi(&help(&th(), 100));
        for cmd in [
            "/model", "/models", "/effort", "/theme", "/art", "/tools", "/policy", "/clear",
            "/usage", "/system", "/quit", "/banner",
        ] {
            assert!(h.contains(cmd), "help is missing {cmd}");
        }
    }

    #[test]
    fn tools_table_lists_every_tool_and_the_active_policy() {
        let t = strip_ansi(&tools_table(&th(), 100, Policy::ReadOnly));
        for tool in crate::tools::CATALOGUE {
            assert!(
                t.contains(tool.name),
                "tools table is missing {}",
                tool.name
            );
        }
        assert!(t.contains("refused"), "{t}");
    }

    #[test]
    fn chrome_never_panics_at_any_width() {
        for w in [1usize, 2, 5, 10, 20, 200] {
            let _ = splash(&th(), w, &model(), "/x", 1);
            let _ = rule(&th(), w, "label");
            let _ = rule(&th(), w, "");
            let _ = tool_card(&th(), w, &call("read", json!({"path": "a"})));
            let _ = tool_result(&th(), w, &Outcome::ok("x"));
            let _ = approval(&th(), w, &call("bash", json!({"command": "x"})));
            let _ = error_box(&th(), w, "title", "body", Some("hint"));
            let _ = notice(&th(), "hi");
            let _ = help(&th(), w.max(20));
            let _ = tools_table(&th(), w.max(20), Policy::Ask);
        }
    }
}

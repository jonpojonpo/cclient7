//! The interactive loop: rendering a turn, and the slash commands.

use crate::agent::{Observer, Session};
use crate::api::client::Client;
use crate::api::models::{self, ModelInfo};
use crate::api::types::{ToolUse, Usage};
use crate::cli::{Fatal, Options};
use crate::tools::{sandbox::Sandbox, Outcome, Policy};
use crate::ui::markdown::Renderer;
use crate::ui::term::{Spinner, Term, Watcher};
use crate::ui::theme::{Theme, BOLD, RESET};
use crate::ui::{art_cmd, chrome, input, theme};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

/// Which renderer is currently receiving stream output.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Idle,
    Text,
    Thinking,
}

/// Renders one turn to the terminal and answers approval prompts.
struct View {
    term: Arc<Term>,
    theme: Theme,
    width: usize,
    /// False when stdout is piped: emit raw markdown instead of ANSI.
    styled: bool,
    mode: Mode,
    text: Renderer,
    thinking: Renderer,
    spinner: Option<Spinner>,
    watcher: Option<Watcher>,
    started: Instant,
    turn_usage: Usage,
    /// Set when the user answers "allow all" at an approval prompt.
    policy_change: Option<Policy>,
}

impl View {
    fn new(term: Arc<Term>, theme: Theme) -> View {
        let width = term.width();
        let styled = term.is_tty();
        View {
            text: Renderer::new(theme, width),
            thinking: Renderer::new(theme, width).with_base(theme.thinking),
            term,
            theme,
            width,
            styled,
            mode: Mode::Idle,
            spinner: None,
            watcher: None,
            started: Instant::now(),
            turn_usage: Usage::default(),
            policy_change: None,
        }
    }

    fn begin_turn(&mut self) {
        self.term.clear_interrupt();
        self.watcher = Some(Watcher::start(&self.term));
        self.started = Instant::now();
        self.turn_usage = Usage::default();
        self.policy_change = None;
    }

    fn end_turn(&mut self) {
        self.stop_spinner();
        self.flush();
        if let Some(mut w) = self.watcher.take() {
            w.stop();
        }
    }

    fn stop_spinner(&mut self) {
        if let Some(mut s) = self.spinner.take() {
            s.stop();
        }
    }

    /// Finish the active renderer and reset to idle.
    fn flush(&mut self) {
        let tail = match self.mode {
            Mode::Text => self.text.finish(),
            Mode::Thinking => self.thinking.finish(),
            Mode::Idle => String::new(),
        };
        if !tail.is_empty() {
            self.term.print(&tail);
        }
        self.mode = Mode::Idle;
    }

    /// Switch which renderer is live, flushing the previous one first.
    fn switch(&mut self, mode: Mode) {
        if self.mode == mode {
            return;
        }
        self.stop_spinner();
        self.flush();
        if mode == Mode::Thinking && self.styled {
            self.term.print(&format!(
                "\n{}{BOLD}✻ thinking{RESET}\n",
                self.theme.thinking.fg()
            ));
        }
        if mode == Mode::Text && self.styled {
            self.term.print("\n");
        }
        self.mode = mode;
    }
}

impl Observer for View {
    fn request_start(&mut self) {
        // Renderers hold per-message block state; a fresh message needs a
        // fresh one or an unterminated fence would leak across messages.
        self.text = Renderer::new(self.theme, self.width);
        self.thinking = Renderer::new(self.theme, self.width).with_base(self.theme.thinking);
        self.mode = Mode::Idle;
        if self.styled {
            self.spinner = Some(Spinner::start(
                Arc::clone(&self.term),
                "thinking".into(),
                self.theme.accent,
            ));
        }
    }

    fn text(&mut self, chunk: &str) {
        if !self.styled {
            self.term.print(chunk);
            return;
        }
        self.switch(Mode::Text);
        let out = self.text.push(chunk);
        self.term.print(&out);
    }

    fn thinking(&mut self, chunk: &str) {
        // Reasoning summaries are noise in piped output.
        if !self.styled {
            return;
        }
        self.switch(Mode::Thinking);
        let out = self.thinking.push(chunk);
        self.term.print(&out);
    }

    fn message_end(&mut self) {
        self.stop_spinner();
        self.flush();
    }

    fn tool_start(&mut self, _name: &str) {
        // The card is printed from `tools_planned`, once arguments exist.
        self.stop_spinner();
    }

    fn tools_planned(&mut self, calls: &[ToolUse]) {
        if !self.styled {
            return;
        }
        self.flush();
        self.term.print("\n");
        for c in calls {
            self.term
                .print(&chrome::tool_card(&self.theme, self.width, c));
        }
    }

    fn tool_done(&mut self, _call: &ToolUse, outcome: &Outcome) {
        if self.styled {
            self.term
                .print(&chrome::tool_result(&self.theme, self.width, outcome));
        }
    }

    fn approve(&mut self, call: &ToolUse) -> bool {
        if !self.styled {
            // Nothing can answer a prompt in a pipe. Refusing is the safe
            // reading of "no one is here to authorise this".
            return false;
        }
        self.stop_spinner();
        self.flush();
        self.term
            .print(&chrome::approval(&self.theme, self.width, call));

        // The Ctrl-C watcher is also draining key events; pause it so this
        // read is the only consumer.
        let watcher = self.watcher.take();
        drop(watcher);

        let answer = read_choice(&self.term);
        self.watcher = Some(Watcher::start(&self.term));

        match answer {
            'a' => {
                self.policy_change = Some(Policy::Trust);
                self.term.print(&chrome::notice(
                    &self.theme,
                    "running everything this session",
                ));
                true
            }
            'q' => {
                // Stopping at an approval prompt means stopping the turn, not
                // just skipping this one call.
                self.term.interrupt_flag().store(true, Ordering::SeqCst);
                false
            }
            'y' => true,
            _ => false,
        }
    }

    fn notice(&mut self, text: &str) {
        self.stop_spinner();
        self.flush();
        if self.styled {
            self.term.print(&chrome::notice(&self.theme, text));
        } else {
            eprintln!("cc7: {text}");
        }
    }

    fn usage(&mut self, usage: &Usage) {
        self.turn_usage.add(usage);
    }
}

/// Block for a single-character answer to an approval prompt.
fn read_choice(term: &Term) -> char {
    use crossterm::event::{self, Event, KeyCode, KeyModifiers};
    loop {
        match event::read() {
            Ok(Event::Key(k)) => {
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c'))
                {
                    return 'q';
                }
                match k.code {
                    KeyCode::Char(c) => return c.to_ascii_lowercase(),
                    KeyCode::Enter => return 'y',
                    KeyCode::Esc => return 'n',
                    _ => {}
                }
            }
            // A terminal that has gone away cannot approve anything.
            Err(_) => return 'q',
            _ => {}
        }
        let _ = term;
    }
}

pub struct App {
    term: Arc<Term>,
    theme: Theme,
    session: Session,
    catalogue: Vec<ModelInfo>,
    editor: input::Editor,
    /// Advances on every use so repeated `/art` calls differ.
    seed: u64,
}

/// Start the client: one-shot if a prompt was supplied, otherwise a REPL.
pub fn start(
    client: Client,
    model: ModelInfo,
    catalogue: Vec<ModelInfo>,
    sandbox: Sandbox,
    opts: Options,
) -> Result<(), Fatal> {
    let term = Arc::new(Term::new());
    let theme = opts
        .theme
        .as_deref()
        .and_then(Theme::by_name)
        .unwrap_or_else(Theme::default_theme);

    let mut session = Session::new(client, model, sandbox, opts.policy);
    if let Some(e) = &opts.effort {
        if session.model.supports_effort_level(e) {
            session.effort = Some(e.clone());
        }
    }
    if opts.no_tools {
        session.policy = Policy::ReadOnly;
    }

    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1);

    let mut app = App {
        term,
        theme,
        session,
        catalogue,
        editor: input::Editor::new(),
        seed,
    };

    if let Some(prompt) = opts.prompt {
        run_turn(&mut app, &prompt);
        return Ok(());
    }

    let root = app.session.sandbox.root().display().to_string();
    if app.term.is_tty() {
        let splash = chrome::splash(
            &app.theme,
            app.term.width(),
            &app.session.model,
            &root,
            seed,
        );
        app.term.print(&splash);
    }

    loop {
        let prompt = chrome::prompt(&app.theme);
        match app.editor.read(&app.term, &app.theme, &prompt) {
            input::Input::Eof => break,
            input::Input::Interrupt => {
                app.term
                    .print(&chrome::notice(&app.theme, "Ctrl-D or /quit to leave"));
            }
            input::Input::Line(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(cmd) = trimmed.strip_prefix('/') {
                    if !command(&mut app, cmd) {
                        break;
                    }
                    continue;
                }
                run_turn(&mut app, trimmed);
            }
        }
    }

    if app.term.is_tty() {
        app.term.print(&chrome::notice(&app.theme, "bye"));
    }
    Ok(())
}

/// Run one user turn and render it.
fn run_turn(app: &mut App, prompt: &str) {
    if app.term.is_tty() {
        // A labelled rule per turn makes a long scrollback navigable, and
        // says which model answered when the model changed mid-session.
        let label = app.session.model.label().to_string();
        app.term
            .print(&chrome::rule(&app.theme, app.term.width(), &label));
    }
    let mut view = View::new(Arc::clone(&app.term), app.theme);
    view.begin_turn();

    let flag = app.term.interrupt_flag();
    let cancel = move || flag.load(Ordering::SeqCst);
    let result = app.session.send(prompt, &mut view, &cancel);

    view.end_turn();

    if let Some(policy) = view.policy_change {
        app.session.policy = policy;
    }

    match result {
        // An interrupted turn already said so; a usage footer under it just
        // adds noise to something the user deliberately cut short.
        Ok(()) if app.term.interrupted() => {}
        Ok(()) => {
            if app.term.is_tty() {
                let status = chrome::status(
                    &app.theme,
                    &app.session.model.id,
                    &view.turn_usage,
                    &app.session.usage,
                    view.started.elapsed(),
                );
                app.term.print(&status);
            }
        }
        Err(e) => {
            let body = e.to_string();
            let hint = e.hint();
            if app.term.is_tty() {
                app.term.print(&chrome::error_box(
                    &app.theme,
                    app.term.width(),
                    "request failed",
                    &body,
                    hint,
                ));
            } else {
                eprintln!("cc7: {body}");
            }
        }
    }
}

/// Handle a slash command. Returns false to leave the REPL.
fn command(app: &mut App, raw: &str) -> bool {
    let (name, args) = raw.split_once(char::is_whitespace).unwrap_or((raw, ""));
    let args = args.trim();
    let width = app.term.width();
    app.seed = app
        .seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);

    match name {
        "quit" | "q" | "exit" => return false,

        "help" | "?" => app.term.print(&chrome::help(&app.theme, width)),

        "clear" => {
            app.session.clear();
            app.term
                .print(&chrome::notice(&app.theme, "conversation cleared"));
        }

        "tools" => app
            .term
            .print(&chrome::tools_table(&app.theme, width, app.session.policy)),

        "system" => {
            let md = format!("```\n{}\n```", app.session.system_prompt());
            app.term.print(&Renderer::render_all(app.theme, width, &md));
        }

        "models" => {
            if args == "refresh" {
                match models::load(&app.session.client, true) {
                    Ok(fresh) => {
                        app.catalogue = fresh;
                        app.term
                            .print(&chrome::notice(&app.theme, "model list refreshed"));
                    }
                    Err(e) => {
                        app.term.print(&chrome::error_box(
                            &app.theme,
                            width,
                            "refresh failed",
                            &e.to_string(),
                            e.hint(),
                        ));
                        return true;
                    }
                }
            }
            let table = models_table(
                &app.theme,
                width,
                &app.catalogue,
                Some(&app.session.model.id),
            );
            app.term.print(&table);
        }

        "model" => {
            if args.is_empty() {
                let m = &app.session.model;
                let levels = m.effort_levels().join(", ");
                let md = format!(
                    "**{}**  `{}`\n\n- context: {} tokens\n- max output: {} tokens\n\
                     - adaptive thinking: {}\n- vision: {}\n- effort levels: {}\n",
                    m.label(),
                    m.id,
                    m.context_window(),
                    m.output_cap(),
                    if m.supports_adaptive_thinking() {
                        "yes"
                    } else {
                        "no"
                    },
                    if m.supports_vision() { "yes" } else { "no" },
                    if levels.is_empty() {
                        "none".into()
                    } else {
                        levels
                    },
                );
                app.term.print(&Renderer::render_all(app.theme, width, &md));
                return true;
            }
            match models::resolve(&app.catalogue, args) {
                Ok(id) => match app.catalogue.iter().find(|m| m.id == id).cloned() {
                    Some(m) => {
                        let label = m.label().to_string();
                        app.session.set_model(m);
                        // Worth saying out loud: the prompt cache is
                        // per-model, so the next turn pays a cold prefix.
                        app.term.print(&chrome::notice(
                            &app.theme,
                            &format!("switched to {label} — the prompt cache restarts"),
                        ));
                    }
                    None => app.term.print(&chrome::notice(
                        &app.theme,
                        "model vanished from the catalogue",
                    )),
                },
                Err(e) => app.term.print(&chrome::notice(&app.theme, &e)),
            }
        }

        "effort" => {
            if args.is_empty() {
                let current = app
                    .session
                    .effort
                    .clone()
                    .unwrap_or_else(|| "default".into());
                let available = app.session.model.effort_levels().join(", ");
                app.term.print(&chrome::notice(
                    &app.theme,
                    &format!("effort is {current}; this model supports: {available}"),
                ));
            } else if app.session.model.supports_effort_level(args) {
                app.session.effort = Some(args.to_string());
                app.term.print(&chrome::notice(
                    &app.theme,
                    &format!("effort set to {args}"),
                ));
            } else {
                app.term.print(&chrome::notice(
                    &app.theme,
                    &format!(
                        "{} does not support effort {args:?} — it supports: {}",
                        app.session.model.label(),
                        app.session.model.effort_levels().join(", ")
                    ),
                ));
            }
        }

        "policy" => match args {
            "ask" => set_policy(app, Policy::Ask, "asking before writes and commands"),
            "trust" => set_policy(app, Policy::Trust, "running every tool without asking"),
            "read-only" | "readonly" | "ro" => {
                set_policy(app, Policy::ReadOnly, "refusing writes and commands")
            }
            "" => {
                let now = match app.session.policy {
                    Policy::Ask => "ask",
                    Policy::Trust => "trust",
                    Policy::ReadOnly => "read-only",
                };
                app.term
                    .print(&chrome::notice(&app.theme, &format!("policy is {now}")));
            }
            other => app.term.print(&chrome::notice(
                &app.theme,
                &format!("unknown policy {other:?} — ask, trust, or read-only"),
            )),
        },

        "theme" => {
            if args.is_empty() {
                let names: Vec<&str> = theme::THEMES.iter().map(|t| t.name).collect();
                app.term.print(&chrome::notice(
                    &app.theme,
                    &format!(
                        "theme is {}; available: {}",
                        app.theme.name,
                        names.join(", ")
                    ),
                ));
            } else {
                match Theme::by_name(args) {
                    Some(t) => {
                        app.theme = t;
                        app.term.print(&art_cmd::banner(t.name, &app.theme, width));
                    }
                    None => app.term.print(&chrome::notice(
                        &app.theme,
                        &format!("no theme called {args:?}"),
                    )),
                }
            }
        }

        "art" => {
            let req = art_cmd::parse(args, app.seed);
            app.term.print(&art_cmd::render(req, &app.theme, width));
        }

        "banner" => app.term.print(&art_cmd::banner(args, &app.theme, width)),

        "usage" => {
            let u = &app.session.usage;
            let (used, window) = app.session.context_estimate();
            let cost = models::estimate_cost(&app.session.model.id, u)
                .map(|c| format!("~${c:.4}"))
                .unwrap_or_else(|| "unknown for this model".into());
            let md = format!(
                "| metric | value |\n|---|---|\n\
                 | prompt tokens | {} |\n| output tokens | {} |\n\
                 | cache reads | {} |\n| cache writes | {} |\n\
                 | cache hit rate | {:.0}% |\n| estimated cost | {} |\n\
                 | context used | ~{} of {} |\n",
                u.prompt_tokens(),
                u.output_tokens,
                u.cache_read_input_tokens,
                u.cache_creation_input_tokens,
                u.cache_hit_rate() * 100.0,
                cost,
                used,
                window,
            );
            app.term.print(&Renderer::render_all(app.theme, width, &md));
            app.term.print(&chrome::notice(
                &app.theme,
                "cost is a local estimate; the API does not report prices",
            ));
        }

        other => app.term.print(&chrome::notice(
            &app.theme,
            &format!("unknown command /{other} — /help lists them"),
        )),
    }
    true
}

fn set_policy(app: &mut App, policy: Policy, description: &str) {
    app.session.policy = policy;
    app.term.print(&chrome::notice(&app.theme, description));
}

/// A sample transcript, rendered with no key and no network.
///
/// Exists so themes can be previewed and so the renderer can be eyeballed
/// without spending tokens — which is also how it gets checked during
/// development.
pub fn demo(opts: &Options) {
    let term = Term::new();
    let width = term.width();
    let theme = opts
        .theme
        .as_deref()
        .and_then(Theme::by_name)
        .unwrap_or_else(Theme::default_theme);
    let seed = 20_260_724;

    let model = ModelInfo {
        id: "claude-opus-5".into(),
        display_name: "Claude Opus 5".into(),
        max_input_tokens: Some(1_000_000),
        max_tokens: Some(64_000),
        capabilities: serde_json::json!({
            "effort": {"supported": true, "low": {"supported": true},
                       "medium": {"supported": true}, "high": {"supported": true},
                       "xhigh": {"supported": true}, "max": {"supported": true}},
            "thinking": {"supported": true, "types": {"adaptive": {"supported": true}}}
        }),
    };

    term.print(&chrome::splash(
        &theme,
        width,
        &model,
        "/home/you/project",
        seed,
    ));
    term.print(&format!(
        "{}{BOLD}❯{RESET} explain the renderer\n",
        theme.accent.fg()
    ));
    term.print(&Renderer::render_all(theme, width, DEMO_DOC));

    let calls = [
        (
            ToolUse {
                id: "1".into(),
                name: "grep".into(),
                input: serde_json::json!({"pattern": "fn main", "glob": "**/*.rs"}),
            },
            Outcome::ok("4 match(es) in 2 file(s)\nsrc/main.rs:12: fn main() -> ExitCode {"),
        ),
        (
            ToolUse {
                id: "2".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "cargo test --quiet"}),
            },
            Outcome::err("test result: FAILED. 252 passed; 1 failed\n[exit status 101]"),
        ),
    ];
    for (call, outcome) in &calls {
        term.print(&chrome::tool_card(&theme, width, call));
        term.print(&chrome::tool_result(&theme, width, outcome));
    }

    let usage = Usage {
        input_tokens: 1_240,
        output_tokens: 860,
        cache_read_input_tokens: 18_400,
        cache_creation_input_tokens: 0,
    };
    term.print(&chrome::status(
        &theme,
        &model.id,
        &usage,
        &usage,
        std::time::Duration::from_millis(3400),
    ));
    term.print(&art_cmd::render(
        art_cmd::parse("schizo", seed),
        &theme,
        width,
    ));
}

const DEMO_DOC: &str = "\
# Renderer

The renderer is a **line-oriented state machine**. Tokens arrive a few \
characters at a time, so it buffers only up to the next newline and emits \
that line against carried block state.

## What streams and what does not

- everything *except* tables and fenced code streams immediately
- [x] inline styling resolved into styled words before layout
- [x] `cache_control` placed on the last system block
- [ ] semantic highlighting

> Wrapping a string that already contains escape sequences means measuring
> around them; carrying style alongside the text makes it fall out for free.

```rust
fn push(&mut self, chunk: &str) -> String {
    self.buf.push_str(chunk);          // may end mid-word
    let mut out = String::new();
    while let Some(nl) = self.buf.find('\\n') {
        out.push_str(&self.line(&self.take_line(nl)));
    }
    out                                 // only complete lines
}
```

| construct | streams | why |
|---|---|---|
| paragraph | yes | one line is enough to render it |
| code fence | yes | the box is drawn as lines arrive |
| table | no | column widths need every row |

See [the source](https://example.invalid/markdown.rs) for the rest.
";

/// Render the model catalogue as a table, marking the active model.
pub fn models_table(
    theme: &Theme,
    width: usize,
    catalogue: &[ModelInfo],
    current: Option<&str>,
) -> String {
    let mut md = String::from("| | model | context | max out | effort |\n|---|---|---|---|---|\n");
    for m in catalogue {
        let mark = if current == Some(m.id.as_str()) {
            "●"
        } else {
            " "
        };
        let levels = m.effort_levels();
        md.push_str(&format!(
            "| {mark} | `{}` | {}k | {}k | {} |\n",
            m.id,
            m.context_window() / 1000,
            m.output_cap() / 1000,
            if levels.is_empty() {
                "—".to_string()
            } else {
                levels.join(" ")
            },
        ));
    }
    Renderer::render_all(*theme, width, &md)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::display_width;
    use crate::ui::theme::tests_support::strip_ansi;
    use serde_json::json;

    fn model(id: &str, ctx: u64) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            display_name: id.into(),
            max_input_tokens: Some(ctx),
            max_tokens: Some(64_000),
            capabilities: json!({"effort": {"supported": true,
                "low": {"supported": true}, "high": {"supported": true}}}),
        }
    }

    #[test]
    fn models_table_lists_every_model_and_marks_the_active_one() {
        let cat = vec![
            model("claude-opus-5", 1_000_000),
            model("claude-haiku-4-5", 200_000),
        ];
        let t = strip_ansi(&models_table(
            &Theme::default_theme(),
            100,
            &cat,
            Some("claude-haiku-4-5"),
        ));
        assert!(t.contains("claude-opus-5"), "{t}");
        assert!(t.contains("claude-haiku-4-5"), "{t}");
        assert!(t.contains("1000k"), "{t}");
        assert!(t.contains('●'), "the active model should be marked: {t}");
        assert_eq!(t.matches('●').count(), 1);
    }

    #[test]
    fn models_table_handles_an_empty_catalogue() {
        let t = models_table(&Theme::default_theme(), 80, &[], None);
        assert!(!t.is_empty());
    }

    #[test]
    fn models_table_fits_narrow_terminals() {
        let cat = vec![model("claude-opus-5", 1_000_000)];
        for w in [30usize, 60, 120] {
            let t = strip_ansi(&models_table(&Theme::default_theme(), w, &cat, None));
            for line in t.lines() {
                assert!(display_width(line) <= w, "overflow at {w}: {line:?}");
            }
        }
    }

    #[test]
    fn models_with_no_reported_limits_still_render() {
        let cat = vec![ModelInfo {
            id: "mystery".into(),
            display_name: String::new(),
            max_input_tokens: None,
            max_tokens: None,
            capabilities: json!(null),
        }];
        let t = strip_ansi(&models_table(&Theme::default_theme(), 80, &cat, None));
        assert!(t.contains("mystery"), "{t}");
        assert!(
            t.contains('—'),
            "missing effort levels should show a dash: {t}"
        );
    }
}

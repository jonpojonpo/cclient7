//! The agent loop: build a request, stream it, run whatever tools come back,
//! repeat until the model stops asking for tools.
//!
//! This module owns no terminal code. Everything the user would see is pushed
//! through an [`Observer`], which keeps the loop testable with a recording
//! observer and keeps rendering decisions in `ui`.

use crate::api::client::{Client, Error};
use crate::api::models::ModelInfo;
use crate::api::types::{tool_result, Ev, Message, ToolUse, Usage};
use crate::tools::{self, sandbox::Sandbox, Outcome, Policy};
use serde_json::{json, Value};

/// Ceiling on tool rounds within a single user turn. A model stuck in a
/// read/retry loop should stop and say so rather than burn the budget.
pub const MAX_TOOL_ROUNDS: usize = 40;

/// Everything the loop wants to tell the user about.
pub trait Observer {
    /// A request is about to go out. Fires once per round, including the
    /// follow-up requests that carry tool results.
    fn request_start(&mut self) {}
    /// A run of assistant prose.
    fn text(&mut self, chunk: &str);
    /// A run of summarized reasoning.
    fn thinking(&mut self, chunk: &str);
    /// The assistant's message ended (before any tools run).
    fn message_end(&mut self) {}
    /// A tool call started streaming. Arguments are not available yet.
    fn tool_start(&mut self, name: &str);
    /// The full set of calls for this round, before any of them run.
    fn tools_planned(&mut self, _calls: &[ToolUse]) {}
    /// A tool call finished.
    fn tool_done(&mut self, call: &ToolUse, outcome: &Outcome);
    /// Ask before running a mutating tool. Return false to decline.
    fn approve(&mut self, call: &ToolUse) -> bool;
    /// Out-of-band information: refusals, retries, caps.
    fn notice(&mut self, text: &str);
    /// One request completed, with its usage.
    fn usage(&mut self, usage: &Usage);
}

pub struct Session {
    pub client: Client,
    pub model: ModelInfo,
    pub messages: Vec<Message>,
    pub sandbox: Sandbox,
    pub policy: Policy,
    /// One of the model's supported effort levels, or `None` to let the API
    /// use its own default.
    pub effort: Option<String>,
    /// Running total across the whole session.
    pub usage: Usage,
    system: String,
}

impl Session {
    pub fn new(client: Client, model: ModelInfo, sandbox: Sandbox, policy: Policy) -> Session {
        let system = system_prompt(&sandbox);
        // `xhigh` is the sweet spot for agentic and coding work; fall back to
        // the strongest level this model actually offers.
        let effort = ["xhigh", "high", "medium", "low"]
            .into_iter()
            .find(|l| model.supports_effort_level(l))
            .map(str::to_string);
        Session {
            client,
            model,
            messages: Vec::new(),
            sandbox,
            policy,
            effort,
            usage: Usage::default(),
            system,
        }
    }

    pub fn set_model(&mut self, model: ModelInfo) {
        // Effort levels are per-model; a level the new model rejects would
        // 400 every subsequent request.
        if let Some(current) = &self.effort {
            if !model.supports_effort_level(current) {
                self.effort = ["xhigh", "high", "medium", "low"]
                    .into_iter()
                    .find(|l| model.supports_effort_level(l))
                    .map(str::to_string);
            }
        }
        self.model = model;
    }

    pub fn clear(&mut self) {
        self.messages.clear();
    }

    /// Rough context usage, for the status line. Counts characters rather than
    /// tokens — an exact figure would need a round trip to `count_tokens`, and
    /// a 4-chars-per-token estimate is close enough to warn on.
    pub fn context_estimate(&self) -> (u64, u64) {
        let chars: usize = self
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .map(|b| b.to_string().len())
            .sum();
        ((chars / 4) as u64, self.model.context_window())
    }

    /// Run one user turn to completion, including any tool rounds.
    pub fn send(
        &mut self,
        user_input: &str,
        obs: &mut dyn Observer,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        self.messages.push(Message::user_text(user_input));
        self.run_rounds(obs, cancel)
    }

    /// Continue after a tool round or an interruption without adding a new
    /// user message.
    fn run_rounds(
        &mut self,
        obs: &mut dyn Observer,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        for round in 0..MAX_TOOL_ROUNDS {
            obs.request_start();
            let body = self.build_request();
            let assembled = self.client.stream_message(
                &body,
                &mut |ev| match ev {
                    Ev::Text(t) => obs.text(&t),
                    Ev::Thinking(t) => obs.thinking(&t),
                    Ev::ToolStart { name } => obs.tool_start(&name),
                    Ev::BlockEnd { .. } => {}
                    Ev::Usage(_) => {}
                },
                cancel,
            )?;

            self.usage.add(&assembled.usage);
            obs.usage(&assembled.usage);
            obs.message_end();

            // Check the stop reason before touching content: on a refusal the
            // blocks are empty or a partial that should be discarded.
            if assembled.is_refusal() {
                let category = assembled
                    .refusal_category()
                    .unwrap_or_else(|| "unspecified".into());
                obs.notice(&format!(
                    "The request was declined by safety classifiers (category: {category}). \
                     Nothing was generated. Rephrasing, or switching model with /model, may help."
                ));
                return Ok(());
            }

            if assembled.stop_reason.as_deref() == Some("cancelled") {
                // Keep whatever arrived so the history stays coherent, but do
                // not start another round.
                if !assembled.blocks.is_empty() {
                    self.messages.push(assembled.message());
                }
                obs.notice("interrupted");
                return Ok(());
            }

            if assembled.blocks.is_empty() {
                obs.notice("the model returned an empty response");
                return Ok(());
            }

            let message = assembled.message();
            let calls = message.tool_uses();
            self.messages.push(message);

            // A server-side tool loop hit its cap. Resending the conversation
            // unchanged lets the server resume; adding a "continue" message
            // would confuse it.
            if assembled.paused() {
                continue;
            }

            if !assembled.wants_tools() || calls.is_empty() {
                return Ok(());
            }

            if round + 1 == MAX_TOOL_ROUNDS {
                obs.notice(&format!(
                    "stopped after {MAX_TOOL_ROUNDS} tool rounds — say 'continue' to resume"
                ));
                // The assistant asked for tools, so the API requires a
                // matching tool_result for each. Without these the next
                // request is rejected outright.
                let blocks = calls
                    .iter()
                    .map(|c| tool_result(&c.id, "Tool round limit reached; not executed.", true))
                    .collect();
                self.messages.push(Message::user(blocks));
                return Ok(());
            }

            obs.tools_planned(&calls);
            // `run_all` wants two callbacks and both need the observer. They
            // are never live at the same time — approvals all happen before
            // any tool runs — so a RefCell is the cheapest way to say that.
            let results = {
                let obs = std::cell::RefCell::new(&mut *obs);
                tools::run_all(
                    &calls,
                    &self.sandbox,
                    self.policy,
                    &mut |call| obs.borrow_mut().approve(call),
                    &mut |call, outcome| obs.borrow_mut().tool_done(call, outcome),
                )
            };

            let blocks = results
                .iter()
                .map(|(id, out)| tool_result(id, &out.text, out.is_error))
                .collect();
            // Every result goes back in a single user message. Splitting them
            // across messages trains the model out of parallel tool calls.
            self.messages.push(Message::user(blocks));

            if cancel() {
                obs.notice("interrupted");
                return Ok(());
            }
        }
        Ok(())
    }

    /// Assemble the request body for the current state.
    pub fn build_request(&self) -> Value {
        let mut body = json!({
            "model": self.model.id,
            "max_tokens": self.model.output_cap(),
            "stream": true,
            "system": [{
                "type": "text",
                "text": self.system,
                // Render order is tools -> system -> messages, so one
                // breakpoint here caches the tool schema and system prompt
                // together. Both are byte-stable for the whole session.
                "cache_control": {"type": "ephemeral"},
            }],
            "tools": tools::api_schema(),
            "messages": self.cacheable_messages(),
        });

        // Only send parameters this model accepts. `temperature`, `top_p` and
        // `budget_tokens` are rejected outright by current models and are
        // never sent at all.
        if self.model.supports_adaptive_thinking() {
            // Without `summarized`, reasoning arrives as empty blocks and the
            // UI shows a long pause before any output.
            body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        }
        if let Some(effort) = &self.effort {
            if self.model.supports_effort() {
                body["output_config"] = json!({"effort": effort});
            }
        }
        body
    }

    /// History with an incremental cache breakpoint on the latest turn.
    ///
    /// Each request re-reads everything cached by the previous one, so a long
    /// agent loop pays roughly a tenth of the input price for its history.
    fn cacheable_messages(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .messages
            .iter()
            .map(|m| json!({"role": m.role, "content": m.content}))
            .collect();

        if let Some(last) = out.last_mut() {
            if let Some(block) = last["content"].as_array_mut().and_then(|a| a.last_mut()) {
                if block.is_object() {
                    block["cache_control"] = json!({"type": "ephemeral"});
                }
            }
        }
        out
    }

    pub fn system_prompt(&self) -> &str {
        &self.system
    }
}

/// The system prompt.
///
/// Deliberately free of timestamps, session ids, or anything else that varies
/// between requests: it sits at the front of the cached prefix, so a single
/// changing byte here would invalidate the cache on every turn.
fn system_prompt(sandbox: &Sandbox) -> String {
    format!(
        "You are cclient7, a terminal coding assistant. You are talking to a developer \
in their shell, and your output is rendered as markdown in a terminal.\n\
\n\
The session root is {root}. Every file tool is confined to it; paths outside are rejected.\n\
\n\
Use the tools rather than guessing. Prefer `glob` and `grep` over shelling out to `find` \
and `grep` — they are faster and skip build directories. Read a file before editing it. \
When several independent reads or searches would help, request them in one turn so they \
run in parallel.\n\
\n\
Keep responses focused and concise; most of the answer should be the answer, not preamble \
or caveats. Lead with the outcome — the first sentence should say what happened or what you \
found. Supporting detail comes after. Use fenced code blocks with a language tag for code, \
and tables only for short enumerable facts.\n\
\n\
Deliver what was asked at the scope intended. Make routine judgment calls yourself and check \
in only when different readings would lead to materially different work. Report outcomes \
faithfully: if a command failed, say so with its output; if you skipped something, say that.",
        root = sandbox.root().display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::models::ModelInfo;

    fn model(caps: Value) -> ModelInfo {
        ModelInfo {
            id: "claude-opus-5".into(),
            display_name: "Claude Opus 5".into(),
            max_input_tokens: Some(1_000_000),
            max_tokens: Some(64_000),
            capabilities: caps,
        }
    }

    fn full_caps() -> Value {
        json!({
            "thinking": {"supported": true, "types": {"adaptive": {"supported": true}}},
            "effort": {"supported": true,
                "low": {"supported": true}, "medium": {"supported": true},
                "high": {"supported": true}, "xhigh": {"supported": true},
                "max": {"supported": true}}
        })
    }

    fn session(caps: Value) -> Session {
        Session::new(
            Client::new("test-key".into()),
            model(caps),
            Sandbox::new(std::env::temp_dir()),
            Policy::Ask,
        )
    }

    #[test]
    fn request_has_the_required_fields() {
        let s = session(full_caps());
        let r = s.build_request();
        assert_eq!(r["model"], "claude-opus-5");
        assert_eq!(r["stream"], true);
        assert_eq!(r["max_tokens"], 64_000);
        assert!(r["tools"].as_array().is_some_and(|t| !t.is_empty()));
        assert!(r["system"].as_array().is_some());
    }

    #[test]
    fn removed_parameters_are_never_sent() {
        // temperature/top_p/top_k and budget_tokens are 400s on current
        // models. They must not appear under any configuration.
        let s = session(full_caps());
        let r = s.build_request();
        for banned in ["temperature", "top_p", "top_k"] {
            assert!(r.get(banned).is_none(), "{banned} must not be sent");
        }
        assert!(r["thinking"].get("budget_tokens").is_none());
    }

    #[test]
    fn adaptive_thinking_is_requested_with_visible_summaries() {
        let s = session(full_caps());
        let r = s.build_request();
        assert_eq!(r["thinking"]["type"], "adaptive");
        // Without this the UI shows a long silent pause before any output.
        assert_eq!(r["thinking"]["display"], "summarized");
    }

    #[test]
    fn unsupported_capabilities_are_omitted_rather_than_guessed() {
        let s = session(json!({}));
        let r = s.build_request();
        assert!(
            r.get("thinking").is_none(),
            "must not send thinking to a model without it"
        );
        assert!(
            r.get("output_config").is_none(),
            "must not send effort to a model without it"
        );
    }

    #[test]
    fn effort_defaults_to_the_best_level_the_model_supports() {
        assert_eq!(session(full_caps()).effort.as_deref(), Some("xhigh"));

        let limited = session(json!({"effort": {"supported": true,
            "low": {"supported": true}, "medium": {"supported": true}}}));
        assert_eq!(limited.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn switching_model_drops_an_effort_level_the_new_model_rejects() {
        let mut s = session(full_caps());
        assert_eq!(s.effort.as_deref(), Some("xhigh"));
        s.set_model(model(
            json!({"effort": {"supported": true, "low": {"supported": true}}}),
        ));
        assert_eq!(s.effort.as_deref(), Some("low"));
    }

    #[test]
    fn the_system_prompt_is_byte_stable_across_calls() {
        // Any per-request variation here invalidates the prompt cache on
        // every single turn, which is expensive and silent.
        let sb = Sandbox::new(std::env::temp_dir());
        assert_eq!(system_prompt(&sb), system_prompt(&sb));
    }

    #[test]
    fn the_system_block_carries_a_cache_breakpoint() {
        let s = session(full_caps());
        let r = s.build_request();
        assert_eq!(r["system"][0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn the_latest_turn_carries_an_incremental_cache_breakpoint() {
        let mut s = session(full_caps());
        s.messages.push(Message::user_text("one"));
        s.messages.push(Message::assistant(vec![
            json!({"type":"text","text":"two"}),
        ]));
        let r = s.build_request();
        let msgs = r["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0]["content"][0].get("cache_control").is_none());
        assert_eq!(msgs[1]["content"][0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn adding_cache_control_does_not_mutate_stored_history() {
        // History is echoed back verbatim on later turns; a breakpoint left
        // behind would accumulate and blow the four-breakpoint limit.
        let mut s = session(full_caps());
        s.messages.push(Message::user_text("hello"));
        let _ = s.build_request();
        assert!(s.messages[0].content[0].get("cache_control").is_none());
    }

    #[test]
    fn breakpoint_count_stays_within_the_api_limit() {
        let mut s = session(full_caps());
        for i in 0..10 {
            s.messages.push(Message::user_text(format!("turn {i}")));
        }
        let r = s.build_request();
        let count = r.to_string().matches("cache_control").count();
        assert!(
            count <= 4,
            "the API allows at most 4 breakpoints, found {count}"
        );
    }

    #[test]
    fn context_estimate_grows_with_history() {
        let mut s = session(full_caps());
        let (before, window) = s.context_estimate();
        assert_eq!(window, 1_000_000);
        s.messages.push(Message::user_text("x".repeat(4000)));
        let (after, _) = s.context_estimate();
        assert!(after > before);
    }

    #[test]
    fn clear_resets_history_but_not_the_running_usage_total() {
        let mut s = session(full_caps());
        s.messages.push(Message::user_text("hi"));
        s.usage.output_tokens = 42;
        s.clear();
        assert!(s.messages.is_empty());
        assert_eq!(s.usage.output_tokens, 42);
    }
}

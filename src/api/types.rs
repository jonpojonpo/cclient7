//! Wire types and streaming-response assembly.
//!
//! Content blocks are carried as raw `serde_json::Value` rather than a Rust
//! enum. That is a deliberate choice: conversation history must be echoed back
//! to the API byte-for-byte — thinking blocks carry signatures, and the API
//! adds block types over time (`fallback`, `compaction`, server-tool results).
//! A typed enum would silently drop anything it didn't know about, which
//! breaks multi-turn requests in ways that are painful to diagnose. Keeping
//! blocks opaque means an unknown block round-trips correctly by construction.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
}

impl Usage {
    /// Total prompt size. `input_tokens` alone is only the *uncached
    /// remainder*, so summing all three is the only way to see how big the
    /// prompt actually was.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
    }

    /// Share of the prompt served from cache, 0.0 when nothing was cacheable.
    pub fn cache_hit_rate(&self) -> f64 {
        let total = self.prompt_tokens();
        if total == 0 {
            0.0
        } else {
            self.cache_read_input_tokens as f64 / total as f64
        }
    }
}

/// One conversation turn. `content` holds opaque blocks (see module docs).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: Vec<Value>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Message {
        Message {
            role: "user".into(),
            content: vec![json!({"type": "text", "text": text.into()})],
        }
    }

    pub fn assistant(content: Vec<Value>) -> Message {
        Message {
            role: "assistant".into(),
            content,
        }
    }

    pub fn user(content: Vec<Value>) -> Message {
        Message {
            role: "user".into(),
            content,
        }
    }

    /// Every `tool_use` block in this message.
    pub fn tool_uses(&self) -> Vec<ToolUse> {
        self.content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| ToolUse {
                id: b["id"].as_str().unwrap_or_default().to_string(),
                name: b["name"].as_str().unwrap_or_default().to_string(),
                input: b["input"].clone(),
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// Build a `tool_result` block.
pub fn tool_result(id: &str, content: &str, is_error: bool) -> Value {
    json!({
        "type": "tool_result",
        "tool_use_id": id,
        "content": [{"type": "text", "text": content}],
        "is_error": is_error,
    })
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// Incremental events surfaced to the UI while a response streams.
#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    /// A run of assistant prose.
    Text(String),
    /// A run of summarized reasoning.
    Thinking(String),
    /// A tool call began. Arguments arrive later and are not streamed to the
    /// UI — partial JSON is not useful to show.
    ToolStart { name: String },
    /// A content block finished; `index` matches the API's block index.
    BlockEnd { index: usize },
    /// Terminal usage numbers, available once the message completes.
    Usage(Usage),
}

/// Accumulates SSE events into a complete assistant message.
#[derive(Debug, Default)]
pub struct Assembled {
    pub blocks: Vec<Value>,
    pub stop_reason: Option<String>,
    pub stop_details: Option<Value>,
    pub usage: Usage,
    pub model: String,
    /// Buffered `input_json_delta` fragments, keyed by block index. Tool input
    /// arrives as unparsed JSON text and is only valid once the block closes.
    partial_json: HashMap<usize, String>,
}

impl Assembled {
    pub fn message(&self) -> Message {
        Message::assistant(self.blocks.clone())
    }

    /// True when safety classifiers declined the request. Callers must check
    /// this before reading content: on a refusal `blocks` is empty (declined
    /// before output) or holds a partial that should be discarded.
    pub fn is_refusal(&self) -> bool {
        self.stop_reason.as_deref() == Some("refusal")
    }

    pub fn refusal_category(&self) -> Option<String> {
        self.stop_details
            .as_ref()
            .and_then(|d| d["category"].as_str())
            .map(str::to_string)
    }

    pub fn wants_tools(&self) -> bool {
        self.stop_reason.as_deref() == Some("tool_use")
    }

    /// `pause_turn` means a server-side tool loop hit its iteration cap; the
    /// conversation should be resent unchanged to let the server resume.
    pub fn paused(&self) -> bool {
        self.stop_reason.as_deref() == Some("pause_turn")
    }

    fn block_mut(&mut self, index: usize) -> Option<&mut Value> {
        self.blocks.get_mut(index)
    }

    /// Apply one decoded SSE event, emitting UI events through `sink`.
    pub fn apply(&mut self, event: &Value, sink: &mut dyn FnMut(Ev)) {
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let m = &event["message"];
                if let Some(model) = m["model"].as_str() {
                    self.model = model.to_string();
                }
                if let Ok(u) = serde_json::from_value::<Usage>(m["usage"].clone()) {
                    self.usage = u;
                }
            }
            "content_block_start" => {
                let idx = event["index"].as_u64().unwrap_or(0) as usize;
                let block = event["content_block"].clone();
                // Indices are dense and ascending in practice, but pad
                // defensively so an out-of-order index can't panic.
                while self.blocks.len() <= idx {
                    self.blocks.push(Value::Null);
                }
                if block["type"] == "tool_use" {
                    let name = block["name"].as_str().unwrap_or_default().to_string();
                    sink(Ev::ToolStart { name });
                    self.partial_json.insert(idx, String::new());
                }
                self.blocks[idx] = block;
            }
            "content_block_delta" => {
                let idx = event["index"].as_u64().unwrap_or(0) as usize;
                let delta = &event["delta"];
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let t = delta["text"].as_str().unwrap_or_default();
                        if let Some(b) = self.block_mut(idx) {
                            append_str(b, "text", t);
                        }
                        sink(Ev::Text(t.to_string()));
                    }
                    "thinking_delta" => {
                        let t = delta["thinking"].as_str().unwrap_or_default();
                        if let Some(b) = self.block_mut(idx) {
                            append_str(b, "thinking", t);
                        }
                        sink(Ev::Thinking(t.to_string()));
                    }
                    "signature_delta" => {
                        // Signatures must survive into history verbatim or the
                        // next request is rejected.
                        let s = delta["signature"].as_str().unwrap_or_default();
                        if let Some(b) = self.block_mut(idx) {
                            append_str(b, "signature", s);
                        }
                    }
                    "input_json_delta" => {
                        let p = delta["partial_json"].as_str().unwrap_or_default();
                        self.partial_json.entry(idx).or_default().push_str(p);
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = event["index"].as_u64().unwrap_or(0) as usize;
                if let Some(raw) = self.partial_json.remove(&idx) {
                    // An empty fragment list means a no-argument tool call;
                    // `{}` is the correct input, not `null`.
                    let parsed = if raw.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
                    };
                    if let Some(b) = self.block_mut(idx) {
                        b["input"] = parsed;
                    }
                }
                sink(Ev::BlockEnd { index: idx });
            }
            "message_delta" => {
                let d = &event["delta"];
                if let Some(sr) = d["stop_reason"].as_str() {
                    self.stop_reason = Some(sr.to_string());
                }
                if d.get("stop_details").is_some() && !d["stop_details"].is_null() {
                    self.stop_details = Some(d["stop_details"].clone());
                }
                // `message_delta.usage` reports the final output count; input
                // counts stay from `message_start`.
                if let Some(o) = event["usage"]["output_tokens"].as_u64() {
                    self.usage.output_tokens = o;
                }
                if let Some(o) = event["usage"]["input_tokens"].as_u64() {
                    self.usage.input_tokens = o;
                }
            }
            "message_stop" => sink(Ev::Usage(self.usage)),
            _ => {}
        }
    }

    /// Drop blocks that never received content. The API does not emit these,
    /// but a truncated stream can leave a hole, and sending `null` back is a
    /// 400.
    pub fn compact(&mut self) {
        self.blocks.retain(|b| !b.is_null());
    }
}

fn append_str(block: &mut Value, field: &str, text: &str) {
    match block.get(field).and_then(Value::as_str) {
        Some(existing) => block[field] = Value::String(format!("{existing}{text}")),
        None => block[field] = Value::String(text.to_string()),
    }
}

/// Incremental Server-Sent Events decoder.
///
/// Splits on blank lines and yields the JSON payload of each `data:` field.
/// Deliberately ignores the `event:` name — the payload carries its own
/// `type`, and trusting one source is less code and one fewer way to drift.
#[derive(Default)]
pub struct SseDecoder {
    buf: String,
}

impl SseDecoder {
    pub fn new() -> SseDecoder {
        SseDecoder::default()
    }

    /// Feed raw bytes; returns every complete event decoded so far.
    pub fn feed(&mut self, chunk: &str) -> Vec<Value> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        // Events are separated by a blank line. Normalise CRLF first so a
        // proxy that rewrites line endings doesn't stall the stream.
        while let Some(pos) = find_event_boundary(&self.buf) {
            let (raw, rest_at) = pos;
            let block: String = self.buf[..raw].to_string();
            self.buf.drain(..rest_at);
            let mut data = String::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(v.trim_start());
                }
            }
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                out.push(v);
            }
        }
        out
    }
}

/// Returns `(end_of_event, start_of_next)` for the first complete event.
fn find_event_boundary(s: &str) -> Option<(usize, usize)> {
    let lf = s.find("\n\n").map(|i| (i, i + 2));
    let crlf = s.find("\r\n\r\n").map(|i| (i, i + 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(a: &mut Assembled, events: &[Value]) -> Vec<Ev> {
        let mut got = Vec::new();
        for e in events {
            a.apply(e, &mut |ev| got.push(ev));
        }
        got
    }

    #[test]
    fn sse_decodes_events_split_across_chunks() {
        let mut d = SseDecoder::new();
        assert!(d.feed("event: ping\ndata: {\"ty").is_empty());
        let out = d.feed("pe\":\"ping\"}\n\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "ping");
    }

    #[test]
    fn sse_handles_crlf_line_endings() {
        let mut d = SseDecoder::new();
        let out = d.feed("data: {\"type\":\"x\"}\r\n\r\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["type"], "x");
    }

    #[test]
    fn sse_decodes_multiple_events_in_one_chunk() {
        let mut d = SseDecoder::new();
        let out = d.feed("data: {\"a\":1}\n\ndata: {\"a\":2}\n\n");
        assert_eq!(out.len(), 2);
        assert_eq!(out[1]["a"], 2);
    }

    #[test]
    fn sse_skips_malformed_and_sentinel_payloads() {
        let mut d = SseDecoder::new();
        let out = d.feed("data: not json\n\ndata: [DONE]\n\ndata: {\"ok\":true}\n\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["ok"], true);
    }

    #[test]
    fn sse_joins_multiline_data_fields() {
        let mut d = SseDecoder::new();
        let out = d.feed("data: {\"a\":\ndata: 1}\n\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["a"], 1);
    }

    #[test]
    fn text_stream_assembles_into_one_block() {
        let mut a = Assembled::default();
        let evs = drain(
            &mut a,
            &[
                json!({"type":"message_start","message":{"model":"claude-opus-5","usage":{"input_tokens":10,"cache_read_input_tokens":90}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}),
                json!({"type":"message_stop"}),
            ],
        );
        assert_eq!(a.blocks[0]["text"], "Hello");
        assert_eq!(a.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(a.model, "claude-opus-5");
        assert_eq!(a.usage.output_tokens, 7);
        assert_eq!(a.usage.prompt_tokens(), 100);
        assert!(evs.contains(&Ev::Text("Hel".into())));
        assert!(evs.iter().any(|e| matches!(e, Ev::Usage(_))));
    }

    #[test]
    fn thinking_blocks_keep_their_signature() {
        // Signatures must survive verbatim or the next request 400s.
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig1"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig2"}}),
                json!({"type":"content_block_stop","index":0}),
            ],
        );
        assert_eq!(a.blocks[0]["thinking"], "hmm");
        assert_eq!(a.blocks[0]["signature"], "sig1sig2");
    }

    #[test]
    fn tool_input_json_is_parsed_at_block_stop() {
        let mut a = Assembled::default();
        let evs = drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"read","input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"th\":\"a.txt\"}"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            ],
        );
        assert!(evs.contains(&Ev::ToolStart {
            name: "read".into()
        }));
        let uses = a.message().tool_uses();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].id, "tu_1");
        assert_eq!(uses[0].input["path"], "a.txt");
        assert!(a.wants_tools());
    }

    #[test]
    fn tool_with_no_arguments_gets_an_empty_object() {
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"now","input":{}}}),
                json!({"type":"content_block_stop","index":0}),
            ],
        );
        assert_eq!(a.message().tool_uses()[0].input, json!({}));
    }

    #[test]
    fn malformed_tool_json_degrades_to_empty_object() {
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"x","input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{broken"}}),
                json!({"type":"content_block_stop","index":0}),
            ],
        );
        assert_eq!(a.message().tool_uses()[0].input, json!({}));
    }

    #[test]
    fn unknown_block_types_round_trip_untouched() {
        // The whole reason blocks are opaque: a block type this build has
        // never heard of must survive back into the next request.
        let mut a = Assembled::default();
        let exotic = json!({"type":"future_block","payload":{"deep":[1,2,3]},"signature":"s"});
        drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":0,"content_block":exotic}),
                json!({"type":"content_block_stop","index":0}),
            ],
        );
        assert_eq!(a.blocks[0], exotic);
    }

    #[test]
    fn out_of_order_block_index_does_not_panic() {
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[
                json!({"type":"content_block_start","index":3,"content_block":{"type":"text","text":"x"}}),
            ],
        );
        assert_eq!(a.blocks.len(), 4);
        a.compact();
        assert_eq!(a.blocks.len(), 1);
    }

    #[test]
    fn refusal_is_detected_with_its_category() {
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[
                json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}}}),
            ],
        );
        assert!(a.is_refusal());
        assert_eq!(a.refusal_category().as_deref(), Some("cyber"));
    }

    #[test]
    fn pause_turn_is_surfaced_separately_from_tool_use() {
        let mut a = Assembled::default();
        drain(
            &mut a,
            &[json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}})],
        );
        assert!(a.paused());
        assert!(!a.wants_tools());
    }

    #[test]
    fn usage_accumulates_and_reports_cache_rate() {
        let mut u = Usage::default();
        u.add(&Usage {
            input_tokens: 10,
            output_tokens: 5,
            cache_read_input_tokens: 90,
            ..Default::default()
        });
        u.add(&Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        });
        assert_eq!(u.output_tokens, 10);
        assert_eq!(u.prompt_tokens(), 110);
        assert!((u.cache_hit_rate() - 90.0 / 110.0).abs() < 1e-9);
        assert_eq!(Usage::default().cache_hit_rate(), 0.0);
    }

    #[test]
    fn tool_uses_are_extracted_and_other_blocks_ignored() {
        let m = Message::assistant(vec![
            json!({"type":"thinking","thinking":"secret"}),
            json!({"type":"text","text":"a"}),
            json!({"type":"tool_use","id":"1","name":"n","input":{"k":1}}),
        ]);
        let uses = m.tool_uses();
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].name, "n");
        assert_eq!(uses[0].input["k"], 1);
    }

    #[test]
    fn tool_result_block_has_the_expected_shape() {
        let r = tool_result("tu_9", "output", true);
        assert_eq!(r["tool_use_id"], "tu_9");
        assert_eq!(r["is_error"], true);
        assert_eq!(r["content"][0]["text"], "output");
    }
}

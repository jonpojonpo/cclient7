//! HTTP transport for the Anthropic Messages API.
//!
//! Blocking I/O on purpose. A chat client makes one request at a time and
//! blocks on the user in between; an async runtime would add startup cost,
//! binary size, and a colour to every function signature in exchange for
//! concurrency this program does not have. Parallel tool execution uses plain
//! OS threads (see `tools::run_all`), which is the only place concurrency
//! actually happens.

use super::types::{Assembled, Ev, SseDecoder};
use serde_json::Value;
use std::fmt;
use std::io::Read;
use std::time::Duration;

pub const API_VERSION: &str = "2023-06-01";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

#[derive(Debug)]
pub enum Error {
    /// No credential available.
    NoKey,
    /// Non-2xx response. `retryable` drives the backoff loop.
    Api {
        status: u16,
        kind: String,
        message: String,
        request_id: Option<String>,
        retryable: bool,
    },
    Transport(String),
    /// Body was not the JSON we expected.
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoKey => write!(
                f,
                "no API key. Set ANTHROPIC_API_KEY, or put a key in ~/.config/cclient7/key"
            ),
            Error::Api {
                status,
                kind,
                message,
                request_id,
                ..
            } => {
                write!(f, "HTTP {status} ({kind}): {message}")?;
                if let Some(id) = request_id {
                    write!(f, " [request_id={id}]")?;
                }
                Ok(())
            }
            Error::Transport(m) => write!(f, "transport error: {m}"),
            Error::Decode(m) => write!(f, "could not decode response: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub fn retryable(&self) -> bool {
        match self {
            Error::Api { retryable, .. } => *retryable,
            // Connection resets and read timeouts are worth one more try;
            // a missing key or a decode failure never is.
            Error::Transport(_) => true,
            _ => false,
        }
    }

    /// A short, actionable hint for the most common failures.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Error::NoKey => Some("get a key at https://console.anthropic.com/settings/keys"),
            Error::Api { status: 401, .. } => Some("the key was rejected — check it for typos"),
            Error::Api { status: 403, .. } => Some("this key lacks access to the requested model"),
            Error::Api { status: 404, .. } => Some("unknown model id — try /models"),
            Error::Api { status: 429, .. } => Some("rate limited — retrying with backoff"),
            Error::Api { status: 529, .. } => Some("the API is overloaded — retrying"),
            Error::Transport(_) => Some("check network connectivity and any proxy settings"),
            _ => None,
        }
    }
}

pub struct Client {
    key: String,
    base_url: String,
    agent: ureq::Agent,
    /// Extra `anthropic-beta` values, joined with commas.
    betas: Vec<String>,
    pub max_retries: u32,
}

impl Client {
    pub fn new(key: String) -> Client {
        let base_url = std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());

        let config = ureq::Agent::config_builder()
            // Read errors ourselves so API error bodies are available; ureq's
            // default turns a 4xx into an Err with the body discarded.
            .http_status_as_error(false)
            // Long, because a high-effort request with a big max_tokens can
            // legitimately think for minutes before the first token.
            .timeout_global(Some(Duration::from_secs(900)))
            .user_agent(concat!("cclient7/", env!("CARGO_PKG_VERSION")))
            // Trust the OS certificate store rather than a bundled root list,
            // so corporate TLS-inspecting proxies work without extra config.
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .proxy(ureq::Proxy::try_from_env())
            .build();

        Client {
            key,
            base_url: base_url.trim_end_matches('/').to_string(),
            agent: ureq::Agent::new_with_config(config),
            betas: Vec::new(),
            max_retries: 4,
        }
    }

    /// Resolve a credential from the environment, then from disk.
    ///
    /// Only an Anthropic API key is ever needed — there is no other required
    /// configuration anywhere in this program.
    pub fn resolve_key() -> Result<String, Error> {
        for var in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            if let Ok(k) = std::env::var(var) {
                let k = k.trim().to_string();
                if !k.is_empty() {
                    return Ok(k);
                }
            }
        }
        if let Some(path) = key_file_path() {
            if let Ok(contents) = std::fs::read_to_string(&path) {
                let k = contents.trim().to_string();
                if !k.is_empty() {
                    return Ok(k);
                }
            }
        }
        Err(Error::NoKey)
    }

    fn apply_headers<T>(&self, req: ureq::RequestBuilder<T>) -> ureq::RequestBuilder<T> {
        let mut req = req
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION);
        if !self.betas.is_empty() {
            req = req.header("anthropic-beta", self.betas.join(","));
        }
        req
    }

    /// GET a JSON endpoint, with retries.
    pub fn get_json(&self, path: &str) -> Result<Value, Error> {
        self.with_retries(|| {
            let url = format!("{}{}", self.base_url, path);
            let resp = self
                .apply_headers(self.agent.get(&url))
                .call()
                .map_err(|e| Error::Transport(e.to_string()))?;
            let status = resp.status().as_u16();
            let request_id = header(&resp, "request-id");
            let body = resp
                .into_body()
                .read_to_string()
                .map_err(|e| Error::Transport(e.to_string()))?;
            if !(200..300).contains(&status) {
                return Err(api_error(status, &body, request_id));
            }
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))
        })
    }

    /// POST `/v1/messages` with `stream: true` and assemble the response.
    ///
    /// `sink` is called as content arrives so the caller can render live.
    /// Retries only happen before any content has been emitted — replaying a
    /// half-rendered message would duplicate text on screen.
    pub fn stream_message(
        &self,
        body: &Value,
        sink: &mut dyn FnMut(Ev),
        cancel: &dyn Fn() -> bool,
    ) -> Result<Assembled, Error> {
        let mut attempt = 0u32;
        loop {
            let mut emitted = false;
            let result = self.stream_once(
                body,
                &mut |ev| {
                    emitted = true;
                    sink(ev);
                },
                cancel,
            );

            match result {
                Ok(a) => return Ok(a),
                Err(e) => {
                    if emitted || attempt >= self.max_retries || !e.retryable() {
                        return Err(e);
                    }
                    attempt += 1;
                    std::thread::sleep(backoff(attempt));
                }
            }
        }
    }

    fn stream_once(
        &self,
        body: &Value,
        sink: &mut dyn FnMut(Ev),
        cancel: &dyn Fn() -> bool,
    ) -> Result<Assembled, Error> {
        let url = format!("{}/v1/messages", self.base_url);
        let resp = self
            .apply_headers(self.agent.post(&url))
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .send_json(body)
            .map_err(|e| Error::Transport(e.to_string()))?;

        let status = resp.status().as_u16();
        let request_id = header(&resp, "request-id");

        if !(200..300).contains(&status) {
            let text = resp
                .into_body()
                .read_to_string()
                .unwrap_or_else(|e| format!("<unreadable body: {e}>"));
            return Err(api_error(status, &text, request_id));
        }

        // The default body limit exists to stop a runaway download; a stream
        // we are consuming incrementally has no such risk.
        let mut reader = resp.into_body().into_with_config().limit(u64::MAX).reader();

        let mut decoder = SseDecoder::new();
        let mut assembled = Assembled::default();
        let mut buf = [0u8; 8192];
        // Bytes that did not form a complete UTF-8 character at a chunk
        // boundary. Multi-byte characters routinely straddle reads.
        let mut carry: Vec<u8> = Vec::new();

        loop {
            if cancel() {
                // Dropping the reader closes the connection.
                assembled.stop_reason = Some("cancelled".into());
                assembled.compact();
                return Ok(assembled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| Error::Transport(e.to_string()))?;
            if n == 0 {
                break;
            }
            carry.extend_from_slice(&buf[..n]);
            let text = match std::str::from_utf8(&carry) {
                Ok(s) => {
                    let s = s.to_string();
                    carry.clear();
                    s
                }
                Err(e) => {
                    let good = e.valid_up_to();
                    let s = String::from_utf8_lossy(&carry[..good]).into_owned();
                    carry.drain(..good);
                    s
                }
            };

            for event in decoder.feed(&text) {
                // An in-band error frame ends the stream.
                if event["type"] == "error" {
                    let kind = event["error"]["type"].as_str().unwrap_or("api_error");
                    let message = event["error"]["message"].as_str().unwrap_or("stream error");
                    return Err(Error::Api {
                        status: 200,
                        kind: kind.into(),
                        message: message.into(),
                        request_id: request_id.clone(),
                        retryable: matches!(kind, "overloaded_error" | "api_error"),
                    });
                }
                assembled.apply(&event, sink);
            }
        }

        assembled.compact();
        Ok(assembled)
    }

    fn with_retries<T>(&self, mut f: impl FnMut() -> Result<T, Error>) -> Result<T, Error> {
        let mut attempt = 0u32;
        loop {
            match f() {
                Ok(v) => return Ok(v),
                Err(e) if e.retryable() && attempt < self.max_retries => {
                    attempt += 1;
                    std::thread::sleep(backoff(attempt));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn header(resp: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Exponential backoff with a ceiling. Deterministic — a chat client makes one
/// request at a time, so there is no thundering herd to jitter away from.
fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(500u64.saturating_mul(1 << attempt.min(5)).min(16_000))
}

/// Parse an error body into a structured error, tolerating non-JSON bodies
/// (proxies and gateways often return HTML).
fn api_error(status: u16, body: &str, request_id: Option<String>) -> Error {
    let (kind, message) = match serde_json::from_str::<Value>(body) {
        Ok(v) => (
            v["error"]["type"]
                .as_str()
                .unwrap_or("api_error")
                .to_string(),
            v["error"]["message"].as_str().unwrap_or(body).to_string(),
        ),
        Err(_) => ("api_error".to_string(), body.trim().to_string()),
    };
    Error::Api {
        status,
        kind,
        message,
        request_id,
        // 408/409 are transient too, but the API does not emit them here.
        retryable: status == 429 || status == 529 || (500..600).contains(&status),
    }
}

fn key_file_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("cclient7").join("key"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_is_capped() {
        let mut last = Duration::ZERO;
        for a in 1..12 {
            let d = backoff(a);
            assert!(d >= last, "backoff must not shrink");
            assert!(d <= Duration::from_millis(16_000), "backoff must be capped");
            last = d;
        }
    }

    #[test]
    fn retryable_statuses_are_classified_correctly() {
        for s in [429u16, 529, 500, 503] {
            assert!(api_error(s, "{}", None).retryable(), "{s} should retry");
        }
        for s in [400u16, 401, 403, 404, 413] {
            assert!(
                !api_error(s, "{}", None).retryable(),
                "{s} should not retry"
            );
        }
    }

    #[test]
    fn error_bodies_are_parsed_when_json() {
        let body = r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#;
        match api_error(429, body, Some("req_1".into())) {
            Error::Api {
                kind,
                message,
                request_id,
                ..
            } => {
                assert_eq!(kind, "rate_limit_error");
                assert_eq!(message, "slow down");
                assert_eq!(request_id.as_deref(), Some("req_1"));
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn non_json_error_bodies_still_produce_a_message() {
        // Gateways and proxies return HTML; the user should still see it.
        match api_error(502, "<html>Bad Gateway</html>", None) {
            Error::Api { message, kind, .. } => {
                assert!(message.contains("Bad Gateway"));
                assert_eq!(kind, "api_error");
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[test]
    fn errors_render_with_request_id_and_hints() {
        let e = api_error(
            404,
            r#"{"error":{"type":"not_found_error","message":"no model"}}"#,
            Some("r1".into()),
        );
        let s = e.to_string();
        assert!(
            s.contains("404") && s.contains("no model") && s.contains("r1"),
            "{s}"
        );
        assert!(e.hint().is_some());
        assert!(Error::NoKey.hint().is_some());
    }

    #[test]
    fn missing_key_is_reported_not_retried() {
        assert!(!Error::NoKey.retryable());
        assert!(Error::NoKey.to_string().contains("ANTHROPIC_API_KEY"));
    }
}

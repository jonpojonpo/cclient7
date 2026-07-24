//! Dynamic model discovery via `GET /v1/models`.
//!
//! Nothing in this program hard-codes a list of models. The catalogue, the
//! context windows, the output caps, and the per-model feature matrix all come
//! from the API at runtime, so a model released after this binary was built
//! shows up in `/models` and can be selected without an upgrade.
//!
//! The one thing the endpoint does not return is price, so that stays as a
//! local table — clearly marked as an estimate wherever it surfaces.

use super::client::{Client, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    /// Context window. Absent on older API responses, hence `Option`.
    #[serde(default)]
    pub max_input_tokens: Option<u64>,
    /// Maximum output tokens per request.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub capabilities: Value,
}

impl ModelInfo {
    /// Walk a dotted path in the capability tree and read its `supported` flag.
    ///
    /// The tree is deeply nested and its shape varies by feature, so a path
    /// walk beats modelling every branch — and an unknown path is simply
    /// unsupported rather than a compile error.
    pub fn supports(&self, path: &str) -> bool {
        let mut node = &self.capabilities;
        for seg in path.split('.') {
            match node.get(seg) {
                Some(n) => node = n,
                None => return false,
            }
        }
        node.get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn supports_adaptive_thinking(&self) -> bool {
        self.supports("thinking.types.adaptive")
    }

    pub fn supports_effort(&self) -> bool {
        self.supports("effort")
    }

    pub fn supports_effort_level(&self, level: &str) -> bool {
        self.supports(&format!("effort.{level}"))
    }

    pub fn supports_vision(&self) -> bool {
        self.supports("image_input")
    }

    /// Effort levels this model actually accepts, weakest first.
    pub fn effort_levels(&self) -> Vec<&'static str> {
        ["low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|l| self.supports_effort_level(l))
            .collect()
    }

    /// Output cap to request. Streaming lifts the practical ceiling, so take
    /// what the model allows and fall back to a conservative default when the
    /// API did not report one.
    pub fn output_cap(&self) -> u64 {
        self.max_tokens.unwrap_or(16_000)
    }

    pub fn context_window(&self) -> u64 {
        self.max_input_tokens.unwrap_or(200_000)
    }

    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.id
        } else {
            &self.display_name
        }
    }
}

/// Local price estimates in USD per million tokens, matched by id prefix.
///
/// The Models API does not expose pricing. Longest prefix wins so that a more
/// specific entry beats a family-wide one. Anything unmatched reports no cost
/// rather than a wrong one.
const PRICES: &[(&str, f64, f64)] = &[
    ("claude-fable-5", 10.0, 50.0),
    ("claude-mythos-5", 10.0, 50.0),
    ("claude-opus-5", 5.0, 25.0),
    ("claude-opus-4", 5.0, 25.0),
    ("claude-sonnet-5", 3.0, 15.0),
    ("claude-sonnet-4", 3.0, 15.0),
    ("claude-haiku-4", 1.0, 5.0),
    ("claude-3-haiku", 0.25, 1.25),
];

/// `(input, output)` USD per million tokens, if known.
pub fn price_for(model_id: &str) -> Option<(f64, f64)> {
    PRICES
        .iter()
        .filter(|(prefix, _, _)| model_id.starts_with(prefix))
        .max_by_key(|(prefix, _, _)| prefix.len())
        .map(|(_, i, o)| (*i, *o))
}

/// Estimated USD for a usage total. Cache reads bill at ~0.1x input and cache
/// writes at ~1.25x, which matters: an agent loop is mostly cache reads, and
/// charging them at full input rate overstates cost several-fold.
pub fn estimate_cost(model_id: &str, usage: &super::types::Usage) -> Option<f64> {
    let (inp, out) = price_for(model_id)?;
    let m = 1_000_000.0;
    Some(
        usage.input_tokens as f64 / m * inp
            + usage.cache_creation_input_tokens as f64 / m * inp * 1.25
            + usage.cache_read_input_tokens as f64 / m * inp * 0.1
            + usage.output_tokens as f64 / m * out,
    )
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    fetched_at: u64,
    models: Vec<ModelInfo>,
}

const CACHE_TTL_SECS: u64 = 24 * 60 * 60;

/// Fetch the catalogue, preferring a fresh on-disk cache.
///
/// The cache exists so startup does not depend on a network round trip. Set
/// `force` to bypass it (`/models refresh`).
pub fn load(client: &Client, force: bool) -> Result<Vec<ModelInfo>, Error> {
    if !force {
        if let Some(models) = read_cache() {
            return Ok(models);
        }
    }
    let models = fetch(client)?;
    write_cache(&models);
    Ok(models)
}

/// Fetch every page of `/v1/models`.
pub fn fetch(client: &Client) -> Result<Vec<ModelInfo>, Error> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    // This endpoint pages with after_id/has_more, not the page/next_page
    // cursor scheme used elsewhere in the API.
    loop {
        let path = match &after {
            Some(id) => format!("/v1/models?limit=100&after_id={id}"),
            None => "/v1/models?limit=100".to_string(),
        };
        let v = client.get_json(&path)?;
        let page: Vec<ModelInfo> = serde_json::from_value(v["data"].clone())
            .map_err(|e| Error::Decode(format!("unexpected /v1/models shape: {e}")))?;
        let last = page.last().map(|m| m.id.clone());
        out.extend(page);
        if v["has_more"].as_bool().unwrap_or(false) {
            match last {
                Some(id) => after = Some(id),
                // has_more with an empty page would loop forever.
                None => break,
            }
        } else {
            break;
        }
    }
    Ok(out)
}

/// Pick the model to use by default.
///
/// Preference order is by capability, not by a hard-coded id: the most capable
/// model the account can actually reach. Ties break towards the larger context
/// window, then alphabetically for determinism.
pub fn pick_default(models: &[ModelInfo]) -> Option<String> {
    if let Ok(env) = std::env::var("CCLIENT7_MODEL") {
        if !env.trim().is_empty() {
            return Some(env.trim().to_string());
        }
    }
    // Family ranking, best first. Unlisted families sort last but remain
    // selectable — this only decides the startup default.
    const RANK: &[&str] = &[
        "claude-opus-5",
        "claude-fable-5",
        "claude-opus-4-8",
        "claude-opus-4-7",
        "claude-sonnet-5",
        "claude-opus-4",
        "claude-sonnet-4",
        "claude-haiku-4",
    ];
    let score = |m: &ModelInfo| {
        RANK.iter()
            .position(|r| m.id.starts_with(r))
            .unwrap_or(RANK.len())
    };
    models
        .iter()
        .min_by(|a, b| {
            score(a)
                .cmp(&score(b))
                .then(b.context_window().cmp(&a.context_window()))
                .then(a.id.cmp(&b.id))
        })
        .map(|m| m.id.clone())
}

/// Resolve a user-typed model name against the catalogue.
///
/// Accepts an exact id, a unique prefix, or a substring — so `/model opus`
/// works without anyone memorising full ids.
pub fn resolve(models: &[ModelInfo], query: &str) -> Result<String, String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Err("no model name given".into());
    }
    if let Some(m) = models.iter().find(|m| m.id.eq_ignore_ascii_case(&q)) {
        return Ok(m.id.clone());
    }
    let matches: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| {
            m.id.to_ascii_lowercase().contains(&q)
                || m.display_name.to_ascii_lowercase().contains(&q)
        })
        .collect();
    match matches.len() {
        0 => Err(format!("no model matches {query:?} — try /models")),
        1 => Ok(matches[0].id.clone()),
        _ => {
            // Prefer the highest-ranked match rather than making the user
            // disambiguate between e.g. every opus variant.
            let ids: Vec<String> = matches.iter().map(|m| m.id.clone()).collect();
            let owned: Vec<ModelInfo> = matches.into_iter().cloned().collect();
            pick_default(&owned)
                .ok_or_else(|| format!("{query:?} is ambiguous: {}", ids.join(", ")))
        }
    }
}

fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("cclient7").join("models.json"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_cache() -> Option<Vec<ModelInfo>> {
    let path = cache_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let cache: CacheFile = serde_json::from_str(&raw).ok()?;
    if cache.models.is_empty() {
        return None;
    }
    // A clock that jumped backwards would otherwise pin a stale cache forever.
    let age = now_secs().saturating_sub(cache.fetched_at);
    (age < CACHE_TTL_SECS).then_some(cache.models)
}

fn write_cache(models: &[ModelInfo]) {
    let Some(path) = cache_path() else { return };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let cache = CacheFile {
        fetched_at: now_secs(),
        models: models.to_vec(),
    };
    if let Ok(json) = serde_json::to_string(&cache) {
        // A failed cache write is not worth surfacing; the next run refetches.
        let _ = std::fs::write(path, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(id: &str, ctx: u64, caps: Value) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            display_name: id.into(),
            max_input_tokens: Some(ctx),
            max_tokens: Some(64_000),
            capabilities: caps,
        }
    }

    fn full_caps() -> Value {
        json!({
            "image_input": {"supported": true},
            "thinking": {"supported": true, "types": {
                "adaptive": {"supported": true},
                "disabled": {"supported": false},
                "enabled": {"supported": false}
            }},
            "effort": {"supported": true,
                "low": {"supported": true},
                "medium": {"supported": true},
                "high": {"supported": true},
                "xhigh": {"supported": true},
                "max": {"supported": true}}
        })
    }

    #[test]
    fn capability_paths_resolve_and_missing_paths_are_false() {
        let m = model("claude-opus-5", 1_000_000, full_caps());
        assert!(m.supports_adaptive_thinking());
        assert!(m.supports_vision());
        assert!(m.supports_effort_level("xhigh"));
        assert!(!m.supports("nonsense.path.here"));
        assert!(!m.supports("effort.ultra"));
    }

    #[test]
    fn absent_capabilities_do_not_panic() {
        let m = model("mystery-model", 1000, json!(null));
        assert!(!m.supports_adaptive_thinking());
        assert!(m.effort_levels().is_empty());
        assert_eq!(m.context_window(), 1000);
    }

    #[test]
    fn effort_levels_are_ordered_weakest_first() {
        let m = model(
            "m",
            1,
            json!({"effort": {
                "supported": true,
                "low": {"supported": true},
                "high": {"supported": true},
                "max": {"supported": false}
            }}),
        );
        assert_eq!(m.effort_levels(), vec!["low", "high"]);
    }

    #[test]
    fn defaults_apply_when_the_api_omits_limits() {
        let m = ModelInfo {
            id: "x".into(),
            display_name: String::new(),
            max_input_tokens: None,
            max_tokens: None,
            capabilities: json!({}),
        };
        assert_eq!(m.output_cap(), 16_000);
        assert_eq!(m.context_window(), 200_000);
        assert_eq!(m.label(), "x");
    }

    #[test]
    fn pricing_uses_the_longest_matching_prefix() {
        assert_eq!(price_for("claude-opus-5"), Some((5.0, 25.0)));
        assert_eq!(price_for("claude-fable-5"), Some((10.0, 50.0)));
        assert_eq!(price_for("claude-sonnet-4-6"), Some((3.0, 15.0)));
        assert_eq!(price_for("some-future-model"), None);
    }

    #[test]
    fn cost_estimate_discounts_cache_reads() {
        let u = super::super::types::Usage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        };
        let full = estimate_cost("claude-opus-5", &u).unwrap();
        assert!((full - 5.0).abs() < 1e-9);

        let cached = super::super::types::Usage {
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 1_000_000,
        };
        let cheap = estimate_cost("claude-opus-5", &cached).unwrap();
        assert!(
            (cheap - 0.5).abs() < 1e-9,
            "cache reads should bill at ~0.1x, got {cheap}"
        );
        assert!(estimate_cost("unknown-model", &u).is_none());
    }

    #[test]
    fn default_prefers_the_most_capable_available_family() {
        let models = vec![
            model("claude-haiku-4-5", 200_000, full_caps()),
            model("claude-sonnet-5", 1_000_000, full_caps()),
            model("claude-opus-5", 1_000_000, full_caps()),
        ];
        assert_eq!(pick_default(&models).as_deref(), Some("claude-opus-5"));
    }

    #[test]
    fn default_falls_back_to_whatever_exists() {
        let models = vec![model("some-unranked-model", 500_000, full_caps())];
        assert_eq!(
            pick_default(&models).as_deref(),
            Some("some-unranked-model")
        );
        assert_eq!(pick_default(&[]), None);
    }

    #[test]
    fn resolve_matches_exact_prefix_and_substring() {
        let models = vec![
            model("claude-opus-5", 1_000_000, full_caps()),
            model("claude-haiku-4-5", 200_000, full_caps()),
        ];
        assert_eq!(resolve(&models, "claude-opus-5").unwrap(), "claude-opus-5");
        assert_eq!(resolve(&models, "haiku").unwrap(), "claude-haiku-4-5");
        assert_eq!(resolve(&models, "OPUS").unwrap(), "claude-opus-5");
        assert!(resolve(&models, "gpt").is_err());
        assert!(resolve(&models, "  ").is_err());
    }

    #[test]
    fn ambiguous_queries_resolve_to_the_best_ranked_match() {
        let models = vec![
            model("claude-opus-4-7", 1_000_000, full_caps()),
            model("claude-opus-5", 1_000_000, full_caps()),
        ];
        assert_eq!(resolve(&models, "opus").unwrap(), "claude-opus-5");
    }

    #[test]
    fn model_info_survives_a_json_round_trip() {
        // The disk cache depends on this.
        let m = model("claude-opus-5", 1_000_000, full_caps());
        let s = serde_json::to_string(&m).unwrap();
        let back: ModelInfo = serde_json::from_str(&s).unwrap();
        assert_eq!(back.id, m.id);
        assert!(back.supports_adaptive_thinking());
    }

    #[test]
    fn unknown_fields_in_the_api_response_are_ignored() {
        let v = json!({"id": "m", "display_name": "M", "created_at": "2026-01-01",
                       "type": "model", "brand_new_field": 42});
        let m: ModelInfo = serde_json::from_value(v).unwrap();
        assert_eq!(m.id, "m");
    }
}

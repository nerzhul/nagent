//! Context-window resolution for the context-usage indicator and the
//! auto-compaction heuristic.
//!
//! The tool loop needs to know how many tokens the upstream model can
//! hold before it can decide "this round is at 96% of the window, shrink
//! the history first". No single wire exposes that, so we probe in a
//! fixed precedence order and cache the answer:
//!
//! 1. the operator's `[llm.model_context_lengths]` map (exact id, then
//!    prefix match so `qwen3.5:35b` covers `internal/qwen3.5:35b`);
//! 2. Ollama-native → `POST {base}/api/show`, scanning `model_info` for
//!    the `*.context_length` key;
//! 3. llama.cpp / llama-server → `GET {base}/slots`, taking the largest
//!    `n_ctx` across slots (non-llama servers answer 404 or a different
//!    shape → treated as "unknown");
//! 4. Mistral → `GET {base}/models`, reading the model card's
//!    `max_context_length` (exact id, then `aliases` match) — the hosted
//!    API publishes the window per model;
//! 5. `[llm].ollama_num_ctx`, when the operator pinned it — **Ollama
//!    providers only** (P0-1): the knob is only
//!    forwarded on the Ollama dialect, so it must not back the window
//!    of any other provider.
//!
//! Every probe failure degrades to `None` — the indicator then shows
//! tokens only and auto-compaction stays off, which is the same
//! behaviour as running against an upstream that reports nothing.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{LlmConfig, LlmProvider};

/// How long a resolved window stays cached. A model's context size does
/// not change without a restart of the upstream, but operators do bump
/// `num_ctx` mid-session, so we re-probe every few minutes instead of
/// caching for the process lifetime.
const CACHE_TTL: Duration = Duration::from_secs(300);

/// Per-probe timeout. The probes are side calls on the chat path: a
/// hung upstream must not stall the round, so we give up quickly and
/// treat the window as unknown.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

struct CacheEntry {
    window: Option<u64>,
    fetched_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve the context window of `model`, consulting the config map
/// first and the upstream only when the map has no opinion.
///
/// Returns `None` when the size cannot be determined; callers must treat
/// that as "feature unavailable" rather than substituting a guess.
pub async fn resolve_context_window(
    model: &str,
    cfg: &LlmConfig,
    http: &reqwest::Client,
) -> Option<u64> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    if let Some(window) = lookup_config_map(&cfg.model_context_lengths, model) {
        return Some(window);
    }
    if let Some(cached) = read_cache(model) {
        return cached;
    }
    let probed = probe_upstream(model, cfg, http).await;
    // the configured fallback is
    // provider-aware — see [`configured_window_fallback`].
    let window = probed.or_else(|| configured_window_fallback(cfg));
    write_cache(model, window);
    window
}

/// The configured-window fallback for a provider:
/// `[llm].ollama_num_ctx` only backs the Ollama dialect —
/// `adapt_request_body` forwards `options.num_ctx` there and nowhere
/// else — so non-Ollama providers must not compact against a window the
/// upstream never sees. They fall through to `None` (the compaction gate
/// stays silent) unless a probe or the config map resolved.
fn configured_window_fallback(cfg: &LlmConfig) -> Option<u64> {
    match cfg.provider {
        LlmProvider::Ollama => cfg.ollama_num_ctx.map(u64::from),
        _ => None,
    }
}

/// Exact match first, then prefix: a request for
/// `internal/qwen3.5:35b` matches the operator's `qwen3.5:35b` entry
/// (the `internal/` prefix is our own routing namespace, not part of the
/// upstream model id).
fn lookup_config_map(map: &std::collections::BTreeMap<String, u64>, model: &str) -> Option<u64> {
    if let Some(v) = map.get(model) {
        return Some(*v);
    }
    map.iter()
        .filter(|(k, _)| model.contains(k.as_str()))
        .max_by_key(|(k, _)| k.len())
        .map(|(_, v)| *v)
}

async fn probe_upstream(model: &str, cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    match cfg.provider {
        LlmProvider::Ollama => probe_ollama_show(model, cfg, http)
            .await
            .or(probe_llama_slots(cfg, http).await),
        LlmProvider::OpenAiCompatible => probe_llama_slots(cfg, http).await,
        LlmProvider::Mistral => probe_mistral_models(model, cfg, http).await,
        LlmProvider::Anthropic => None,
    }
}

/// Mistral publishes each model's window on its listing endpoint
/// (`BaseModelCard.max_context_length`), so the probe reads the card
/// instead of guessing. The request carries the configured API key
/// (the listing endpoint requires auth on api.mistral.ai); the key
/// never enters a log or error string (AGENTS.md §6).
async fn probe_mistral_models(model: &str, cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    let url = crate::provider::upstream_url(&cfg.base_url, "models");
    let mut req = http.get(&url).timeout(PROBE_TIMEOUT);
    if let Some((name, value)) = crate::client::bearer_header(cfg.api_key.as_deref()) {
        req = req.header(name, value);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let cards = body.get("data")?.as_array()?;
    cards
        .iter()
        .find(|card| model_card_matches(card, model))
        .and_then(max_context_length_from_card)
}

fn model_card_matches(card: &Value, model: &str) -> bool {
    if card.get("id").and_then(Value::as_str) == Some(model) {
        return true;
    }
    card.get("aliases")
        .and_then(Value::as_array)
        .is_some_and(|aliases| aliases.iter().any(|a| a.as_str() == Some(model)))
}

fn max_context_length_from_card(card: &Value) -> Option<u64> {
    card.get("max_context_length")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
}

async fn probe_ollama_show(model: &str, cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    let url = format!("{}/api/show", cfg.base_url.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .timeout(PROBE_TIMEOUT)
        .json(&serde_json::json!({ "name": model }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    context_length_from_model_info(&body)
}

/// Pull `*.context_length` out of Ollama's `model_info` block. The key
/// is namespaced per architecture (`qwen3.context_length`,
/// `llama.context_length`, …) so we match on the suffix.
fn context_length_from_model_info(body: &Value) -> Option<u64> {
    let info = body.get("model_info")?.as_object()?;
    info.iter()
        .find(|(k, _)| k.ends_with(".context_length") || k.as_str() == "context_length")
        .and_then(|(_, v)| v.as_u64())
        .filter(|v| *v > 0)
}

async fn probe_llama_slots(cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    let base = cfg.base_url.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{}/slots", base.trim_end_matches("/v1"))
    } else {
        format!("{base}/slots")
    };
    let resp = http.get(&url).timeout(PROBE_TIMEOUT).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    max_n_ctx(&body)
}

/// Largest `n_ctx` across llama-server slots. `0` means "not allocated
/// yet" in llama-server, so those are skipped.
fn max_n_ctx(body: &Value) -> Option<u64> {
    let slots = body.as_array()?;
    slots
        .iter()
        .filter_map(|s| s.get("n_ctx").and_then(Value::as_u64))
        .filter(|v| *v > 0)
        .max()
}

fn read_cache(model: &str) -> Option<Option<u64>> {
    let guard = cache().lock().ok()?;
    let entry = guard.get(model)?;
    if entry.fetched_at.elapsed() >= CACHE_TTL {
        return None;
    }
    Some(entry.window)
}

fn write_cache(model: &str, window: Option<u64>) {
    if let Ok(mut guard) = cache().lock() {
        guard.insert(
            model.to_string(),
            CacheEntry {
                window,
                fetched_at: Instant::now(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn config_map_prefers_exact_match() {
        let mut map = BTreeMap::new();
        map.insert("qwen3.5:35b".to_string(), 32_768u64);
        map.insert("internal/qwen3.5:35b".to_string(), 65_536u64);
        assert_eq!(
            lookup_config_map(&map, "internal/qwen3.5:35b"),
            Some(65_536)
        );
        assert_eq!(lookup_config_map(&map, "qwen3.5:35b"), Some(32_768));
    }

    #[test]
    fn config_map_falls_back_to_prefix() {
        let mut map = BTreeMap::new();
        map.insert("qwen3.5:35b".to_string(), 32_768u64);
        assert_eq!(
            lookup_config_map(&map, "internal/qwen3.5:35b"),
            Some(32_768)
        );
    }

    #[test]
    fn config_map_prefers_longest_prefix() {
        let mut map = BTreeMap::new();
        map.insert("qwen3.5".to_string(), 8_192u64);
        map.insert("qwen3.5:35b".to_string(), 32_768u64);
        assert_eq!(
            lookup_config_map(&map, "internal/qwen3.5:35b"),
            Some(32_768)
        );
    }

    #[test]
    fn config_map_miss_returns_none() {
        let map: BTreeMap<String, u64> = BTreeMap::new();
        assert_eq!(lookup_config_map(&map, "anything"), None);
    }

    #[test]
    fn reads_ollama_model_info_context_length() {
        let body = serde_json::json!({
            "model_info": {
                "general.architecture": "qwen3",
                "qwen3.context_length": 32768u64,
                "qwen3.embedding_length": 4096u64,
            }
        });
        assert_eq!(context_length_from_model_info(&body), Some(32_768));
    }

    #[test]
    fn ignores_zero_and_missing_context_length() {
        let zero = serde_json::json!({"model_info": {"qwen3.context_length": 0u64}});
        assert_eq!(context_length_from_model_info(&zero), None);
        let missing = serde_json::json!({"model_info": {"general.architecture": "qwen3"}});
        assert_eq!(context_length_from_model_info(&missing), None);
        assert_eq!(context_length_from_model_info(&serde_json::json!({})), None);
    }

    #[test]
    fn reads_max_n_ctx_across_slots() {
        let body = serde_json::json!([
            {"id": 0, "n_ctx": 4096u64},
            {"id": 1, "n_ctx": 32768u64},
            {"id": 2, "n_ctx": 0u64},
        ]);
        assert_eq!(max_n_ctx(&body), Some(32_768));
    }

    #[test]
    fn non_llama_slots_shapes_yield_none() {
        assert_eq!(max_n_ctx(&serde_json::json!({"error": "not found"})), None);
        assert_eq!(max_n_ctx(&serde_json::json!([])), None);
    }

    #[test]
    fn reads_mistral_card_max_context_length() {
        let card = serde_json::json!({
            "id": "mistral-5",
            "object": "model",
            "max_context_length": 262144u64,
            "capabilities": {"reasoning": true},
        });
        assert!(model_card_matches(&card, "mistral-5"));
        assert_eq!(max_context_length_from_card(&card), Some(262_144));
    }

    #[test]
    fn mistral_card_matches_via_aliases() {
        let card = serde_json::json!({
            "id": "mistral-5-2512",
            "aliases": ["mistral-5", "mistral-large-latest"],
            "max_context_length": 131072u64,
        });
        assert!(model_card_matches(&card, "mistral-5"));
        assert!(!model_card_matches(&card, "mistral-small-latest"));
        assert_eq!(max_context_length_from_card(&card), Some(131_072));
    }

    #[test]
    fn mistral_card_without_window_yields_none() {
        let card = serde_json::json!({"id": "mistral-5", "max_context_length": 0u64});
        assert_eq!(max_context_length_from_card(&card), None);
        let missing = serde_json::json!({"id": "mistral-5"});
        assert_eq!(max_context_length_from_card(&missing), None);
    }

    #[test]
    fn cache_round_trips_and_expires() {
        let model = "cache-test-model";
        write_cache(model, Some(1_234));
        assert_eq!(read_cache(model), Some(Some(1_234)));
        write_cache(model, None);
        assert_eq!(read_cache(model), Some(None));
        assert_eq!(read_cache("never-written-model"), None);
    }

    /// `ollama_num_ctx` only backs the
    /// Ollama dialect — a non-Ollama provider with the knob pinned must
    /// NOT resolve a window from it (the knob is never forwarded on the
    /// wire for those providers, so compacting against it would shrink
    /// history for a limit the upstream does not have).
    #[test]
    fn num_ctx_fallback_is_ollama_only() {
        let cfg_for = |provider| LlmConfig {
            provider,
            ollama_num_ctx: Some(2048),
            ..Default::default()
        };
        assert_eq!(
            configured_window_fallback(&cfg_for(LlmProvider::Ollama)),
            Some(2048)
        );
        for provider in [
            LlmProvider::OpenAiCompatible,
            LlmProvider::Mistral,
            LlmProvider::Anthropic,
        ] {
            assert_eq!(
                configured_window_fallback(&cfg_for(provider)),
                None,
                "{provider:?} must not fall back to ollama_num_ctx"
            );
        }
    }
}

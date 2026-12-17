//! Context-window resolution for the context-usage indicator and the
//! auto-compaction heuristic.
//!
//! The tool loop needs to know how many tokens the upstream model can
//! hold before it can decide "this round is at 96% of the window, shrink
//! the history first". No single wire exposes that, so we resolve in a
//! fixed precedence order and cache the answer:
//!
//! 1. the discovered-capabilities registry ([`crate::capabilities`]) —
//!    a fresh `/v1/models` card's `max_context_length`, exact on
//!    Mistral (plan `1797532119304` §8: discovered-first);
//! 2. the operator's `[llm.model_context_lengths]` map (exact id, then
//!    prefix match so `qwen3.5:35b` covers `internal/qwen3.5:35b`);
//! 3. the provider's own probe — each provider module owns its probe
//!    ([`crate::ollama`]: `/api/show` then slots; [`crate::openai`]:
//!    llama.cpp `/slots`; [`crate::mistral`]: the `/v1/models` cards;
//!    [`crate::anthropic`]: none — its listing publishes no window),
//!    dispatched exhaustively so a new provider variant without a probe
//!    is a compile error;
//! 4. `[llm].ollama_num_ctx`, when the operator pinned it — **Ollama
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

use crate::config::{LlmConfig, LlmProvider};

/// How long a resolved window stays cached. A model's context size does
/// not change without a restart of the upstream, but operators do bump
/// `num_ctx` mid-session, so we re-probe every few minutes instead of
/// caching for the process lifetime.
const CACHE_TTL: Duration = Duration::from_secs(300);

/// Per-probe timeout. The probes are side calls on the chat path: a
/// hung upstream must not stall the round, so we give up quickly and
/// treat the window as unknown. Owned here but used by the provider
/// modules' probes.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

struct CacheEntry {
    window: Option<u64>,
    fetched_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve the context window of `model`, consulting the discovered
/// registry first, then the config map, and the upstream only when
/// neither has an opinion.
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
    if let Some(window) = discovered_window(model, cfg) {
        return Some(window);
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

/// The discovered tier: a fresh registry card's `max_context_length`
/// (plan `1797532119304` §8 — discovered ahead of the operator config
/// map, because the upstream's own card is authoritative about its
/// models). `None` when no fresh card covers the model or the card
/// publishes no window.
fn discovered_window(model: &str, cfg: &LlmConfig) -> Option<u64> {
    let key = crate::capabilities::upstream_key(&cfg.base_url);
    crate::capabilities::lookup_discovered(&key, model).and_then(|c| c.max_context_length)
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

/// The provider probe tier: each provider module owns its probe (the
/// way [`crate::provider::adapt_request_body`] owns the wire rules),
/// and the dispatch is exhaustive over [`LlmProvider`] — adding a
/// provider variant without wiring its probe is a compile error.
async fn probe_upstream(model: &str, cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    match cfg.provider {
        LlmProvider::Ollama => crate::ollama::probe_context_window(model, cfg, http).await,
        LlmProvider::OpenAiCompatible => {
            crate::openai::probe_context_window(model, cfg, http).await
        }
        LlmProvider::Mistral => crate::mistral::probe_context_window(model, cfg, http).await,
        LlmProvider::Anthropic => crate::anthropic::probe_context_window(model, cfg, http).await,
    }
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
    fn discovered_window_prefers_a_fresh_card() {
        let mut cfg = LlmConfig {
            base_url: "http://ctx-test-discovered".to_string(),
            ..LlmConfig::default()
        };
        // Operator map set too: the fresh card wins (plan §8).
        cfg.model_context_lengths
            .insert("mistral-5".to_string(), 32_768);
        let key = crate::capabilities::upstream_key(&cfg.base_url);
        crate::capabilities::record_cards(
            &key,
            &[crate::capabilities::ModelCard {
                max_context_length: Some(262_144),
                ..crate::capabilities::ModelCard::bare("mistral-5")
            }],
        );
        assert_eq!(discovered_window("mistral-5", &cfg), Some(262_144));
        assert_eq!(
            discovered_window("unknown-model", &cfg),
            None,
            "no card → the config map tier takes over"
        );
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

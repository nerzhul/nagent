//! `llm::mistral` — the Mistral wire rules.
//!
//! Mistral speaks the OpenAI-compatible chat shape with three
//! provider-specific strictness rules, owned here so they cannot
//! drift per call site again:
//!
//! - **Temperature lock.** Reasoning models (the Mistral 5 family)
//!   reject any explicit `temperature` — error 3051, "temperature is
//!   controlled by reasoning_effort for this model". Resolved
//!   discovered-first: a fresh model card's `capabilities.reasoning`
//!   declares the lock, the built-in families are the fallback for
//!   upstreams that publish bare ids. The drop is scoped to the
//!   Mistral provider dispatch: a gateway serving Mistral ids must
//!   declare `provider = "mistral"` to get the rule.
//! - **Reasoning families.** A fresh card's `capabilities.reasoning`
//!   maps the client-facing `reasoning.level` onto `reasoning_effort`
//!   (discovered-first, like the temperature lock); without a card the
//!   built-in Mistral 5 family below applies, so a level request
//!   reaches the upstream instead of failing open.
//! - **Generation knobs.** The generic strict-API hygiene (options
//!   strip, `max_tokens`, `stream_options` gated on `stream: true`)
//!   is reused from [`crate::openai`].
//!
//! Message strictness (assistant `content`/`tool_calls` pairing,
//! orphan tool rows) stays in the shared [`crate::provider::sanitize_messages`]
//! that the dispatch applies before this module runs; error-code
//! knowledge lives in [`crate::client`]: 3051 has the
//! [`crate::client::detect_temperature_locked`] safety net (plan
//! §4.4), and 3230 is prevented by the sanitizer's tool-call pairing
//! repair.

use serde_json::Value;

use crate::config::LlmConfig;
use crate::openai;
use crate::provider::{body_model, inject_reasoning_effort, take_reasoning_level};

/// Model families whose temperature is controlled by
/// `reasoning_effort` upstream (Mistral error 3051). Any explicit
/// `temperature` on these ids is dropped before the request leaves.
pub(crate) const TEMPERATURE_LOCKED_FAMILIES: &[&str] = &["mistral-5*", "mistral5*"];

/// Model families that accept `reasoning_effort` on the Mistral wire.
/// Same ids as the temperature lock: on Mistral, a reasoning model is
/// exactly a model whose temperature is locked.
pub(crate) const REASONING_FAMILIES: &[&str] = &["mistral-5*", "mistral5*"];

/// Is `model` in a temperature-locked family? The built-in fallback
/// used when no fresh discovered card declares the model's reasoning
/// support.
pub(crate) fn temperature_locked_model(model: &str) -> bool {
    TEMPERATURE_LOCKED_FAMILIES
        .iter()
        .any(|pattern| crate::provider::model_matches_pattern(model, pattern))
}

/// Is `model` temperature-locked? Discovered-first (plan
/// `1797532119304` §4.5): a fresh card's `capabilities.reasoning`
/// declares the lock — on Mistral a reasoning model is exactly a
/// model whose temperature is controlled by `reasoning_effort`
/// (error 3051) — and a card that declares `reasoning: false`
/// un-locks even a family-matching id, because the upstream's own
/// card is authoritative. Without a fresh card (or a card that
/// publishes no `reasoning` field), the built-in families decide,
/// which covers gateways that return bare ids.
pub(crate) fn temperature_locked(model: &str, cfg: &LlmConfig) -> bool {
    let key = crate::capabilities::upstream_key(&cfg.base_url);
    match crate::capabilities::lookup_discovered(&key, model).and_then(|c| c.reasoning) {
        Some(declared) => declared,
        None => temperature_locked_model(model),
    }
}

/// The Mistral adaptation: drop `temperature` for locked models,
/// apply the shared generation knobs, then map `reasoning.level` onto
/// `reasoning_effort` for the Mistral reasoning families.
pub(crate) fn adapt_body(body: &mut Value, cfg: &LlmConfig) {
    let model = body_model(body);
    if temperature_locked(&model, cfg)
        && let Some(obj) = body.as_object_mut()
    {
        obj.remove("temperature");
    }

    openai::adapt_generation_knobs(body, cfg);

    let level = take_reasoning_level(body);
    inject_reasoning_effort(body, &model, level, cfg, REASONING_FAMILIES);
}

/// The Mistral context-window probe, owned by this module like every
/// other Mistral wire rule: `GET {base}/models` publishes each model's
/// `max_context_length` on its card, so the window is read instead of
/// guessed. The request carries the configured API key (the listing
/// endpoint requires auth on api.mistral.ai); the key never enters a
/// log or error string (AGENTS.md §6). The full listing is recorded
/// into the capabilities registry so the wire rules, the reasoning
/// hints and the UI all benefit from the probe. `None` when the
/// listing is unreachable or the model's card publishes no window.
pub(crate) async fn probe_context_window(
    model: &str,
    cfg: &LlmConfig,
    http: &reqwest::Client,
) -> Option<u64> {
    let url = crate::provider::upstream_url(&cfg.base_url, "models");
    let mut req = http.get(&url).timeout(crate::context_window::PROBE_TIMEOUT);
    if let Some((name, value)) = crate::client::bearer_header(cfg.api_key.as_deref()) {
        req = req.header(name, value);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let cards = crate::capabilities::parse_model_cards(&body);
    crate::capabilities::record_cards(&crate::capabilities::upstream_key(&cfg.base_url), &cards);
    cards
        .iter()
        .find(|c| c.matches(model))
        .and_then(|c| c.max_context_length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::ModelCard;
    use crate::config::LlmProvider;
    use crate::provider::adapt_request_body;
    use serde_json::json;

    fn cfg() -> LlmConfig {
        LlmConfig {
            provider: LlmProvider::Mistral,
            ..LlmConfig::default()
        }
    }

    fn body(model: &str) -> Value {
        json!({
            "model": model,
            "stream": true,
            "temperature": 0.7,
            "messages": [{"role": "user", "content": "hi"}],
        })
    }

    fn body_with_reasoning(model: &str, level: serde_json::Value) -> Value {
        json!({
            "model": model,
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": level},
        })
    }

    #[test]
    fn temperature_dropped_for_mistral5_family_models() {
        let cfg = cfg();
        for model in ["mistral-5", "mistral-5-nano", "Mistral5-Nano"] {
            let mut b = body(model);
            adapt_request_body(&mut b, &cfg);
            assert!(
                b.get("temperature").is_none(),
                "temperature must be omitted for {model} (upstream answers 400 code 3051)"
            );
        }
    }

    #[test]
    fn temperature_kept_for_other_models() {
        let cfg = cfg();
        for model in ["mistral-small-latest", "mistral-large-latest", "gpt-4o"] {
            let mut b = body(model);
            adapt_request_body(&mut b, &cfg);
            assert_eq!(
                b["temperature"],
                json!(0.7),
                "temperature survives for {model}"
            );
        }
    }

    #[test]
    fn temperature_drop_is_idempotent_across_tool_loop_rounds() {
        let cfg = cfg();
        let mut b = body("mistral-5");
        adapt_request_body(&mut b, &cfg);
        let once = b.clone();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b, once);
    }

    #[test]
    fn reasoning_low_maps_to_reasoning_effort_for_mistral5() {
        let cfg = cfg();
        let mut b = body_with_reasoning("mistral-5", json!("low"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("low"));
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_dropped_for_non_reasoning_mistral_models() {
        let cfg = cfg();
        let mut b = body_with_reasoning("mistral-small-latest", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("reasoning_effort").is_none());
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn discovered_card_overrides_the_family_fallback() {
        // A fresh card is authoritative both ways (plan §4.5):
        // `reasoning: true` locks a non-family id, `reasoning: false`
        // un-locks a family-matching id.
        let mut cfg = cfg();
        cfg.base_url = "http://mistral-test-discovered-lock".to_string();
        let key = crate::capabilities::upstream_key(&cfg.base_url);
        crate::capabilities::record_cards(
            &key,
            &[
                ModelCard {
                    reasoning: Some(true),
                    ..ModelCard::bare("mistral-small-latest")
                },
                ModelCard {
                    reasoning: Some(false),
                    ..ModelCard::bare("mistral-5")
                },
            ],
        );

        let mut b = body("mistral-small-latest");
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("temperature").is_none(),
            "a discovered reasoning model is temperature-locked"
        );

        let mut b = body("mistral-5");
        adapt_request_body(&mut b, &cfg);
        assert_eq!(
            b["temperature"],
            json!(0.7),
            "a card declaring reasoning:false un-locks a family id"
        );
    }

    #[test]
    fn card_without_reasoning_field_falls_back_to_families() {
        let mut cfg = cfg();
        cfg.base_url = "http://mistral-test-discovered-fallback".to_string();
        let key = crate::capabilities::upstream_key(&cfg.base_url);
        crate::capabilities::record_cards(&key, &[ModelCard::bare("mistral-5")]);

        let mut b = body("mistral-5");
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("temperature").is_none(),
            "a bare card leaves the family fallback in charge"
        );
    }

    #[test]
    fn discovered_reasoning_reaches_the_wire() {
        // The wire mapping is discovered-first too (plan §6): the
        // level the UI hint offers must actually reach the upstream.
        let mut cfg = cfg();
        cfg.base_url = "http://mistral-test-discovered-wire".to_string();
        let key = crate::capabilities::upstream_key(&cfg.base_url);
        crate::capabilities::record_cards(
            &key,
            &[
                ModelCard {
                    reasoning: Some(true),
                    ..ModelCard::bare("acme-thinker")
                },
                ModelCard {
                    reasoning: Some(false),
                    ..ModelCard::bare("mistral-5")
                },
            ],
        );

        let mut b = body_with_reasoning("acme-thinker", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(
            b["reasoning_effort"],
            json!("high"),
            "a discovered reasoning model honours the level on the wire"
        );

        let mut b = body_with_reasoning("mistral-5", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("reasoning_effort").is_none(),
            "a card declaring reasoning:false drops the knob even for a family id"
        );
    }

    #[test]
    fn blueprint_llm_node_body_for_mistral5_is_clean() {
        let cfg = cfg();
        let mut b = json!({
            "model": "mistral-5",
            "stream": false,
            "temperature": 0.7,
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "Summarize this"}],
        });
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("temperature").is_none());
        assert!(b.get("stream_options").is_none());
        assert!(b.get("options").is_none());
        assert_eq!(b["max_tokens"], json!(4096));
        assert_eq!(b["stream"], json!(false));
    }
}

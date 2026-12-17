//! `llm::mistral` — the Mistral wire rules.
//!
//! Mistral speaks the OpenAI-compatible chat shape with three
//! provider-specific strictness rules, owned here so they cannot
//! drift per call site again:
//!
//! - **Temperature lock.** Reasoning models (the Mistral 5 family)
//!   reject any explicit `temperature` — error 3051, "temperature is
//!   controlled by reasoning_effort for this model". The drop is
//!   scoped to the Mistral provider dispatch: a gateway serving
//!   Mistral ids must declare `provider = "mistral"` to get the rule.
//! - **Reasoning families.** The same Mistral 5 family maps the
//!   client-facing `reasoning.level` onto `reasoning_effort`, so a
//!   level request reaches the upstream instead of failing open.
//! - **Generation knobs.** The generic strict-API hygiene (options
//!   strip, `max_tokens`, `stream_options` gated on `stream: true`)
//!   is reused from [`crate::openai`].
//!
//! Message strictness (assistant `content`/`tool_calls` pairing,
//! orphan tool rows) stays in the shared [`crate::provider::sanitize_messages`]
//! that the dispatch applies before this module runs; error-code
//! knowledge (3051, 3230) is documented on the detectors in
//! [`crate::client`].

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

/// Is `model` in a temperature-locked family?
pub(crate) fn temperature_locked_model(model: &str) -> bool {
    TEMPERATURE_LOCKED_FAMILIES
        .iter()
        .any(|pattern| crate::provider::model_matches_pattern(model, pattern))
}

/// The Mistral adaptation: drop `temperature` for locked families,
/// apply the shared generation knobs, then map `reasoning.level` onto
/// `reasoning_effort` for the Mistral reasoning families.
pub(crate) fn adapt_body(body: &mut Value, cfg: &LlmConfig) {
    let model = body_model(body);
    if temperature_locked_model(&model)
        && let Some(obj) = body.as_object_mut()
    {
        obj.remove("temperature");
    }

    openai::adapt_generation_knobs(body, cfg);

    let level = take_reasoning_level(body);
    inject_reasoning_effort(body, &model, level, cfg, REASONING_FAMILIES);
}

#[cfg(test)]
mod tests {
    use super::*;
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

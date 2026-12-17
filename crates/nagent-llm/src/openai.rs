//! `llm::openai` — the generic OpenAI-compatible wire rules.
//!
//! Owns the adaptation every strict OpenAI-compatible hosted API
//! shares: strip the Ollama-native `options` object, inject the
//! top-level `max_tokens`, gate `stream_options` on `stream: true`,
//! and map the client-facing `reasoning.level` onto `reasoning_effort`
//! for the built-in reasoning families. Providers with extra rules
//! (Mistral) reuse [`adapt_generation_knobs`] and add their own.

use serde_json::{Value, json};

use crate::config::LlmConfig;
use crate::provider::{body_model, inject_reasoning_effort, take_reasoning_level};

/// Built-in model families whose reasoning levels the generic
/// OpenAI-compatible `reasoning_effort` knob honours. Operator config
/// (`[llm].reasoning_models`) adds families on top; anything outside
/// both fails open — the knob is dropped and the provider default
/// stands. Ollama speaks the same knob for these families.
pub(crate) const REASONING_FAMILIES: &[&str] = &[
    "qwen3*",
    "qwen4*",
    "deepseek-r1*",
    "o1*",
    "o3*",
    "o4*",
    "gpt-5*",
];

/// The generic OpenAI-compatible adaptation: generation knobs plus
/// the `reasoning.level` → `reasoning_effort` mapping.
pub(crate) fn adapt_body(body: &mut Value, cfg: &LlmConfig) {
    adapt_generation_knobs(body, cfg);
    let model = body_model(body);
    let level = take_reasoning_level(body);
    inject_reasoning_effort(body, &model, level, cfg, REASONING_FAMILIES);
}

/// The Anthropic provider rides the OpenAI-shaped body until
/// `anthropic::to_anthropic_body` translates it: same generation
/// knobs, but the client's `reasoning` field must survive for the
/// translator (it becomes the `thinking` block on the wire).
pub(crate) fn adapt_body_preserving_reasoning(body: &mut Value, cfg: &LlmConfig) {
    adapt_generation_knobs(body, cfg);
}

/// The generation knobs shared by every non-Ollama provider:
/// `options` strip, `max_tokens` injection, and the `stream_options`
/// policy. `stream_options` is only valid when `stream: true` —
/// strict hosted APIs answer 400 on it otherwise, and the
/// non-streaming callers (blueprint `llm.prompt` nodes, subtasks,
/// compaction) must not send it at all. Asking for `include_usage`
/// on a stream is what makes hosted APIs emit the `usage` object
/// that feeds the context-usage indicator.
pub(crate) fn adapt_generation_knobs(body: &mut Value, cfg: &LlmConfig) {
    if let Some(obj) = body.as_object_mut() {
        obj.remove("options");
    }
    let max_tokens = cfg.max_tokens.or(cfg.ollama_num_predict);
    if let (Some(mt), Some(obj)) = (max_tokens, body.as_object_mut()) {
        obj.insert("max_tokens".into(), json!(mt));
    }
    if let Some(obj) = body.as_object_mut() {
        if obj.get("stream").and_then(Value::as_bool) == Some(true) {
            let opts = obj.entry("stream_options").or_insert_with(|| json!({}));
            if let Some(opts) = opts.as_object_mut() {
                opts.entry("include_usage").or_insert(json!(true));
            }
        } else {
            obj.remove("stream_options");
        }
    }
}

/// The generic OpenAI-compatible context-window probe, owned by this
/// module: llama.cpp's llama-server (the canonical self-hosted
/// OpenAI-compatible upstream) exposes `GET {base}/slots`, and the
/// largest `n_ctx` across slots is the window the server can actually
/// hold. Non-llama servers answer 404 or a different shape, which
/// degrades to `None` — the caller then falls back to the configured
/// window or treats the window as unknown. `model` is unused: slots
/// describe the server, not one model.
pub(crate) async fn probe_context_window(
    _model: &str,
    cfg: &LlmConfig,
    http: &reqwest::Client,
) -> Option<u64> {
    probe_slots_window(cfg, http).await
}

/// The llama.cpp `/slots` probe, shared with the Ollama module (whose
/// native `/api/show` probe falls back to it for Ollama-compatible
/// servers that only expose slots).
pub(crate) async fn probe_slots_window(cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    let base = cfg.base_url.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{}/slots", base.trim_end_matches("/v1"))
    } else {
        format!("{base}/slots")
    };
    let resp = http
        .get(&url)
        .timeout(crate::context_window::PROBE_TIMEOUT)
        .send()
        .await
        .ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LlmProvider;
    use crate::provider::adapt_request_body;

    fn cfg(provider: LlmProvider) -> LlmConfig {
        LlmConfig {
            provider,
            ..LlmConfig::default()
        }
    }

    fn body() -> Value {
        json!({
            "model": "m",
            "stream": true,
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
    fn caller_supplied_stream_options_survive() {
        let mut b = body();
        b["stream_options"] = json!({"include_usage": false});
        adapt_request_body(&mut b, &cfg(LlmProvider::OpenAiCompatible));
        assert_eq!(
            b["stream_options"]["include_usage"],
            json!(false),
            "an explicit caller value wins over our default"
        );
    }

    #[test]
    fn generic_strips_options_and_sets_max_tokens() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.max_tokens = Some(4096);
        let mut b = body();
        // A stray Ollama-native `options` object (e.g. left by an
        // older client) must not reach a strict hosted API.
        b["options"] = json!({"num_predict": 128});
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("options").is_none(), "options must be stripped");
        assert_eq!(b["max_tokens"], json!(4096));
    }

    #[test]
    fn non_ollama_honours_ollama_num_predict_as_max_tokens_alias() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.ollama_num_predict = Some(2048);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("options").is_none());
        assert_eq!(b["max_tokens"], json!(2048));
    }

    #[test]
    fn generic_max_tokens_wins_over_ollama_num_predict_alias() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.max_tokens = Some(1024);
        cfg.ollama_num_predict = Some(2048);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["max_tokens"], json!(1024));
    }

    #[test]
    fn non_ollama_without_knobs_leaves_body_untouched() {
        let cfg = cfg(LlmProvider::OpenAiCompatible);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("options").is_none());
        assert!(b.get("max_tokens").is_none());
        assert_eq!(b["model"], json!("m"));
    }

    #[test]
    fn adapt_is_idempotent_across_rounds() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.max_tokens = Some(512);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        let once = b.clone();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b, once);
    }

    #[test]
    fn reasoning_config_map_enables_custom_family_and_filters_levels() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.reasoning_models = vec![crate::config::ReasoningModelCapability {
            patterns: vec!["local-thinker*".into()],
            levels: vec!["low".into()],
        }];
        let mut b = body_with_reasoning("local-thinker:7b", json!("low"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("low"));

        let mut b = body_with_reasoning("local-thinker:7b", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("reasoning_effort").is_none(),
            "levels outside the configured set are dropped"
        );

        let mut b = body_with_reasoning("other-model:7b", json!("low"));
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("reasoning_effort").is_none());
    }

    #[test]
    fn reasoning_low_maps_to_reasoning_effort_for_gpt5() {
        let cfg = cfg(LlmProvider::OpenAiCompatible);
        let mut b = body_with_reasoning("gpt-5", json!("low"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("low"));
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_off_maps_to_minimal_for_gpt5_and_is_dropped_for_o_series() {
        let cfg = cfg(LlmProvider::OpenAiCompatible);
        let mut b = body_with_reasoning("gpt-5-mini", json!("off"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("minimal"));

        let mut b = body_with_reasoning("o3", json!("off"));
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("reasoning_effort").is_none(),
            "o-series cannot disable reasoning; the parameter must not be sent"
        );
    }

    #[test]
    fn reasoning_effort_maps_for_o_series_and_dropped_for_plain_models() {
        let cfg = cfg(LlmProvider::OpenAiCompatible);
        let mut b = body_with_reasoning("o4-mini", json!("medium"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("medium"));

        let mut b = body_with_reasoning("gpt-4o", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("reasoning_effort").is_none());
    }

    #[test]
    fn reads_max_n_ctx_across_slots() {
        let body = json!([
            {"id": 0, "n_ctx": 4096u64},
            {"id": 1, "n_ctx": 32768u64},
            {"id": 2, "n_ctx": 0u64},
        ]);
        assert_eq!(max_n_ctx(&body), Some(32_768));
    }

    #[test]
    fn non_llama_slots_shapes_yield_none() {
        assert_eq!(max_n_ctx(&json!({"error": "not found"})), None);
        assert_eq!(max_n_ctx(&json!([])), None);
    }
}

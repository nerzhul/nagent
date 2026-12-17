//! `llm::ollama` — the Ollama-native wire rules.
//!
//! Ollama keeps the `options` object (`num_predict`, `num_ctx`, …)
//! instead of the OpenAI top-level knobs and never gets
//! `stream_options` injected (it reports usage natively). It speaks
//! `reasoning_effort` for the reasoning families shared with the
//! generic OpenAI-compatible module ([`crate::openai`]), with `off`
//! mapped to Ollama's `"none"` dialect. When a reasoning-family model
//! runs without `options.num_ctx`, Ollama's small default context
//! window truncates thinking mid-thought — [`adapt_body`] keeps the
//! one-time operator nudge for that case, owned here.

use serde_json::{Value, json};

use crate::config::LlmConfig;
use crate::openai;
use crate::provider::{
    body_model, inject_reasoning_effort, reasoning_levels_for, take_reasoning_level,
};

/// Inject `options.num_predict` from the operator-configured
/// `ollama_num_predict`, preserving any caller-supplied `options`
/// object (Ollama merges them). The server knob wins on conflict so
/// a misbehaving client cannot override the operator's setting.
pub(crate) fn inject_ollama_num_predict(body: &mut Value, ollama_num_predict: Option<u32>) {
    let Some(np) = ollama_num_predict else { return };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let options = obj.entry("options").or_insert_with(|| json!({}));
    let Some(options_obj) = options.as_object_mut() else {
        // `options` was set by the client to a non-object
        // (e.g. a string). Don't overwrite — let the upstream
        // surface the mismatch. Logging here is enough; the
        // request is malformed regardless.
        tracing::warn!("forward body `options` is not an object; skipping num_predict injection");
        return;
    };
    options_obj.insert("num_predict".into(), json!(np));
}

/// Merge the admin-configured `ollama_num_ctx` into the
/// `options.num_ctx` slot of the upstream body so reasoning
/// models (deepseek-r1, qwen3.5 with thinking on) see enough
/// context to finish a long reasoning + tool-call round in one
/// upstream request. The Ollama default `num_ctx` of `2048`
/// otherwise cuts them off mid-thought and trips the
/// `llm_max_auto_continues` heuristic into a loop. A no-op
/// when the operator has not opted in (`ollama_num_ctx = None`)
/// so the upstream keeps its own default (e.g. a Modelfile
/// `PARAMETER num_ctx 32768`, or a server-wide
/// `OLLAMA_CONTEXT_LENGTH`); the proxy only injects the field
/// when explicitly told to. The server knob wins on conflict so a
/// misbehaving client cannot shrink the context window.
pub(crate) fn inject_ollama_num_ctx(body: &mut Value, ollama_num_ctx: Option<u32>) {
    let Some(ctx) = ollama_num_ctx else { return };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let options = obj.entry("options").or_insert_with(|| json!({}));
    let Some(options_obj) = options.as_object_mut() else {
        // `options` was set by the client to a non-object
        // (e.g. a string). Don't overwrite — let the upstream
        // surface the mismatch. Logging here is enough; the
        // request is malformed regardless.
        tracing::warn!("forward body `options` is not an object; skipping num_ctx injection");
        return;
    };
    options_obj.insert("num_ctx".into(), json!(ctx));
}

/// Ollama's default 2048-token
/// context window truncates thinking models mid-thought. True when the
/// selected model is a known reasoning family (built-in or operator
/// capability map) AND `ollama_num_ctx` is left unset, so the request
/// path can nudge the operator to raise it. Pure predicate — the
/// testable half of the nudge.
fn ollama_num_ctx_nudge_needed(model: &str, cfg: &LlmConfig) -> bool {
    cfg.ollama_num_ctx.is_none()
        && !model.is_empty()
        && reasoning_levels_for(model, cfg, openai::REASONING_FAMILIES).is_some()
}

/// Emit the `num_ctx` nudge at most once per model per process.
/// [`adapt_body`] runs on every tool-loop round, so an unguarded
/// `warn!` would spam the log; the decision lives in
/// [`ollama_num_ctx_nudge_needed`], this only handles fire-once logging.
fn warn_ollama_num_ctx_once(model: &str) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = match warned.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if !guard.insert(model.to_string()) {
        return;
    }
    drop(guard);
    tracing::warn!(
        model = %model,
        "Ollama thinking model selected without `ollama_num_ctx` — the default 2048-token \
         context window truncates reasoning mid-thought. Raise it via `[llm].ollama_num_ctx` \
         / `LLM_OLLAMA_NUM_CTX` / `OLLAMA_CONTEXT_LENGTH`."
    );
}

/// The Ollama adaptation: `options.num_predict` / `options.num_ctx`
/// injection, the num_ctx nudge for reasoning-family models, and the
/// `reasoning.level` → `reasoning_effort` mapping. `stream_options`
/// is never injected — Ollama reports usage natively.
pub(crate) fn adapt_body(body: &mut Value, cfg: &LlmConfig) {
    let model = body_model(body);
    inject_ollama_num_predict(body, cfg.ollama_num_predict);
    inject_ollama_num_ctx(body, cfg.ollama_num_ctx);
    // Nudge the operator when a thinking
    // model runs on the 2048-token default context window.
    if ollama_num_ctx_nudge_needed(&model, cfg) {
        warn_ollama_num_ctx_once(&model);
    }
    let level = take_reasoning_level(body);
    inject_reasoning_effort(body, &model, level, cfg, openai::REASONING_FAMILIES);
}

/// The Ollama context-window probe, owned by this module like every
/// other Ollama wire rule: `POST {base}/api/show` carries the model's
/// `model_info` with the architecture-namespaced `*.context_length`
/// key. Ollama-compatible servers that only expose llama.cpp slots
/// fall back to the generic slots probe owned by [`crate::openai`].
/// `None` when neither answers — the caller then falls back to the
/// configured window or treats the window as unknown.
pub(crate) async fn probe_context_window(
    model: &str,
    cfg: &LlmConfig,
    http: &reqwest::Client,
) -> Option<u64> {
    probe_ollama_show(model, cfg, http)
        .await
        .or(openai::probe_slots_window(cfg, http).await)
}

async fn probe_ollama_show(model: &str, cfg: &LlmConfig, http: &reqwest::Client) -> Option<u64> {
    let url = format!("{}/api/show", cfg.base_url.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .timeout(crate::context_window::PROBE_TIMEOUT)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LlmProvider, ReasoningModelCapability};
    use crate::provider::adapt_request_body;

    fn cfg() -> LlmConfig {
        LlmConfig {
            provider: LlmProvider::Ollama,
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
    fn ollama_keeps_and_merges_options() {
        let mut cfg = cfg();
        cfg.ollama_num_predict = Some(2048);
        cfg.ollama_num_ctx = Some(32768);
        let mut b = body();
        b["options"] = json!({"seed": 42});
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["options"]["num_predict"], json!(2048));
        assert_eq!(b["options"]["num_ctx"], json!(32768));
        assert_eq!(b["options"]["seed"], json!(42), "client options survive");
        assert!(b.get("max_tokens").is_none());
    }

    #[test]
    fn ollama_noop_when_knobs_unset() {
        let cfg = cfg();
        let mut b = body();
        b["options"] = json!({"seed": 42});
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["options"], json!({"seed": 42}));
        assert!(b.get("max_tokens").is_none());
        assert!(
            b.get("stream_options").is_none(),
            "ollama reports usage natively; no stream_options"
        );
    }

    #[test]
    fn num_ctx_nudge_fires_for_reasoning_model_without_ollama_num_ctx() {
        let cfg = cfg();
        assert!(cfg.ollama_num_ctx.is_none());
        assert!(
            ollama_num_ctx_nudge_needed("qwen4-35b-a3b", &cfg),
            "a built-in reasoning family on the default window needs the nudge"
        );
        assert!(
            !ollama_num_ctx_nudge_needed("llama3.1", &cfg),
            "a non-reasoning model does not need the nudge"
        );
        assert!(!ollama_num_ctx_nudge_needed("", &cfg), "no model, no nudge");
    }

    #[test]
    fn num_ctx_nudge_silent_when_ollama_num_ctx_set() {
        let mut cfg = cfg();
        cfg.ollama_num_ctx = Some(8192);
        assert!(
            !ollama_num_ctx_nudge_needed("qwen4-35b-a3b", &cfg),
            "an explicitly raised window needs no nudge"
        );
    }

    #[test]
    fn num_ctx_nudge_uses_the_operator_capability_map() {
        let mut cfg = cfg();
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["strata-thinker*".into()],
            levels: vec!["medium".into()],
        }];
        assert!(
            ollama_num_ctx_nudge_needed("strata-thinker:7b", &cfg),
            "an operator-mapped reasoning model needs the nudge"
        );
        assert!(!ollama_num_ctx_nudge_needed("llama3.1", &cfg));
    }

    #[test]
    fn reasoning_low_maps_to_reasoning_effort_for_qwen3_ollama() {
        let cfg = cfg();
        let mut b = body_with_reasoning("qwen3:32b", json!("low"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("low"));
        assert!(
            b.get("think").is_none(),
            "the Ollama-bound `think` knob is gone — the whole \
             OpenAI-compatible family speaks `reasoning_effort`"
        );
        assert!(
            b.get("reasoning").is_none(),
            "the client-facing field must never reach the upstream"
        );
    }

    #[test]
    fn reasoning_off_maps_to_none_for_ollama() {
        let cfg = cfg();
        let mut b = body_with_reasoning("deepseek-r1:70b", json!("off"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("none"));
    }

    #[test]
    fn reasoning_high_maps_to_effort_high_for_deepseek_r1_ollama() {
        let cfg = cfg();
        let mut b = body_with_reasoning("deepseek-r1:70b", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("high"));
    }

    #[test]
    fn reasoning_dropped_outside_capability_map() {
        let cfg = cfg();
        let mut b = body_with_reasoning("llama3.1", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("reasoning_effort").is_none(),
            "fail open on models outside the capability map"
        );
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_qwen4_works_out_of_the_box() {
        let cfg = cfg();
        let mut b = body_with_reasoning("qwen4-35b-a3b-gsq-ico-q3_xxs", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("high"));
    }

    #[test]
    fn reasoning_auto_and_invalid_levels_inject_nothing() {
        let cfg = cfg();
        let mut b = body_with_reasoning("qwen3:32b", json!("auto"));
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("reasoning_effort").is_none());
        assert!(b.get("reasoning").is_none());

        let mut b = body_with_reasoning("qwen3:32b", json!("banana"));
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("reasoning_effort").is_none());
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn reads_ollama_model_info_context_length() {
        let body = json!({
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
        let zero = json!({"model_info": {"qwen3.context_length": 0u64}});
        assert_eq!(context_length_from_model_info(&zero), None);
        let missing = json!({"model_info": {"general.architecture": "qwen3"}});
        assert_eq!(context_length_from_model_info(&missing), None);
        assert_eq!(context_length_from_model_info(&json!({})), None);
    }
}

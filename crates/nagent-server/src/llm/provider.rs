//! `llm::provider` — per-provider adaptation of the upstream request body.
//!
//! The proxy speaks the same OpenAI-compatible wire protocol to every
//! [`LlmProvider`], but two things differ per provider family:
//!
//! 1. The generation-cap knob: Ollama spells it
//!    `options.num_predict` / `options.num_ctx` (native parameters
//!    forwarded under the `options.*` slot), while every other
//!    OpenAI-compatible API (Mistral, OpenAI, vLLM, …) uses the
//!    top-level `max_tokens`. The Ollama-native `options` object is
//!    not part of the OpenAI schema and strict servers may reject the
//!    whole request with a 422 when it is present.
//! 2. `adapt_request_body` is the single place that applies both, so
//!    `proxy::chat_completions` (round 0) and `tool_loop::run_tool_loop`
//!    (round 1+) can never drift apart.

use serde_json::{Value, json};

use crate::config::{LlmConfig, LlmProvider};

/// Reasoning-effort level a chat client may request per turn via the
/// `reasoning.level` field of the `/v1/chat/completions` body
/// (plan `1797985400000` R2). Mapped to each provider's own knob by
/// [`adapt_request_body`]; `Auto` means "keep whatever the provider
/// defaults to", so nothing is injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReasoningLevel {
    Off,
    Auto,
    Low,
    Medium,
    High,
}

impl ReasoningLevel {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    /// The shared wire spelling for the effort levels (`Off`/`Auto`
    /// have none — they map to provider-specific shapes elsewhere).
    fn wire(self) -> Option<&'static str> {
        match self {
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Off | Self::Auto => None,
        }
    }
}

/// Read and strip the client-supplied `reasoning` object. Returns
/// `None` when the field is absent (the common case — no behaviour
/// change) or present but invalid (logged at debug; the request is
/// forwarded without any reasoning knob). The key is always removed:
/// the OpenAI schema has no `reasoning` slot the client may own, and
/// some upstreams reject unknown fields.
fn take_reasoning_level(body: &mut Value) -> Option<ReasoningLevel> {
    let raw = body
        .pointer("/reasoning/level")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(obj) = body.as_object_mut() {
        obj.remove("reasoning");
    }
    let raw = raw?;
    match ReasoningLevel::parse(&raw) {
        Some(level) => Some(level),
        None => {
            tracing::debug!(level = %raw, "ignoring unknown reasoning level in chat request");
            None
        }
    }
}

/// Built-in model families whose reasoning levels the generic
/// OpenAI-compatible `reasoning_effort` knob honours. Operator
/// config (`[llm].reasoning_models`, plan `1797985400000` R1) adds
/// families on top; anything outside both fails open — the knob is
/// dropped and the provider default stands.
pub(crate) const OPENAI_REASONING_FAMILIES: &[&str] = &[
    "qwen3*",
    "qwen4*",
    "deepseek-r1*",
    "o1*",
    "o3*",
    "o4*",
    "gpt-5*",
];

/// Case-insensitive glob match: `*` is the only wildcard (ordered
/// segment match); a pattern without `*` matches by prefix — the
/// historical gate semantics.
fn model_matches_pattern(model: &str, pattern: &str) -> bool {
    let m = model.to_ascii_lowercase();
    let p = pattern.to_ascii_lowercase();
    if !p.contains('*') {
        return m.starts_with(&p);
    }
    let mut cursor = m.as_str();
    for segment in p.split('*') {
        if segment.is_empty() {
            continue;
        }
        match cursor.find(segment) {
            Some(pos) => cursor = &cursor[pos + segment.len()..],
            None => return false,
        }
    }
    true
}

/// Capability hint for one model id (plan `1797985400000` R1-e): the
/// reasoning levels the resolved provider would honour for this model,
/// as wire strings. `None` = the model sits outside every known family
/// — the composer selector then shows every level and no dropped-level
/// badge, because the server cannot know. `anthropic` selects the
/// Claude family set; every other provider family uses the generic
/// OpenAI-compatible set. The operator's `[llm].reasoning_models` map
/// is additive on both.
pub(crate) fn reasoning_capability_hint(
    model: &str,
    cfg: &LlmConfig,
    anthropic: bool,
) -> Option<Vec<String>> {
    let builtins: &[&str] = if anthropic {
        crate::llm::anthropic::ANTHROPIC_REASONING_FAMILIES
    } else {
        OPENAI_REASONING_FAMILIES
    };
    reasoning_levels_for(model, cfg, builtins).map(|levels| {
        levels
            .iter()
            .filter_map(|l| l.wire().map(str::to_string))
            .collect()
    })
}

/// Resolve the reasoning levels a model honours: built-in families
/// first, then the operator's `[llm].reasoning_models` entries
/// (additive). `None` = no known support.
pub(crate) fn reasoning_levels_for(
    model: &str,
    cfg: &LlmConfig,
    builtins: &[&str],
) -> Option<Vec<ReasoningLevel>> {
    for pattern in builtins {
        if model_matches_pattern(model, pattern) {
            return Some(vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
            ]);
        }
    }
    for entry in &cfg.reasoning_models {
        if entry
            .patterns
            .iter()
            .any(|p| model_matches_pattern(model, p))
        {
            return Some(
                entry
                    .levels
                    .iter()
                    .filter_map(|l| ReasoningLevel::parse(l))
                    .collect(),
            );
        }
    }
    None
}

/// P1-1 (consolidated plan §1.1 item 3): Ollama's default 2048-token
/// context window truncates thinking models mid-thought. True when the
/// selected model is a known reasoning family (built-in or operator
/// capability map) AND `ollama_num_ctx` is left unset, so the request
/// path can nudge the operator to raise it. Pure predicate — the
/// testable half of the nudge.
fn ollama_num_ctx_nudge_needed(model: &str, cfg: &LlmConfig) -> bool {
    cfg.ollama_num_ctx.is_none()
        && !model.is_empty()
        && reasoning_levels_for(model, cfg, OPENAI_REASONING_FAMILIES).is_some()
}

/// Emit the `num_ctx` nudge at most once per model per process.
/// [`adapt_request_body`] runs on every tool-loop round, so an unguarded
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

/// Map a requested reasoning level onto the generic OpenAI-compatible
/// `reasoning_effort` knob — the field Ollama documents for its
/// `/v1/chat/completions` endpoint as well as OpenAI's own, so the
/// whole OpenAI-compatible family (Ollama included) shares one path
/// instead of an Ollama-bound special case. `Off` is dialect-specific:
/// Ollama documents `"none"` as the disable value, real OpenAI only
/// accepts `minimal` (gpt-5) and the o-series cannot disable reasoning
/// at all (dropped with a debug log). Models outside the capability
/// map fail open.
fn inject_openai_reasoning(
    body: &mut Value,
    model: &str,
    level: Option<ReasoningLevel>,
    cfg: &LlmConfig,
) {
    let Some(level) = level else { return };
    if level == ReasoningLevel::Auto {
        return;
    }
    let Some(levels) = reasoning_levels_for(model, cfg, OPENAI_REASONING_FAMILIES) else {
        tracing::debug!(
            model = %model,
            "reasoning level requested for a model outside the capability map; leaving provider default"
        );
        return;
    };
    if level != ReasoningLevel::Off && !levels.contains(&level) {
        tracing::debug!(
            model = %model,
            "requested reasoning level is not in the model's supported set; leaving provider default"
        );
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    match level {
        ReasoningLevel::Off => {
            if cfg.provider == LlmProvider::Ollama {
                obj.insert("reasoning_effort".into(), json!("none"));
            } else if model.to_ascii_lowercase().starts_with("gpt-5") {
                obj.insert("reasoning_effort".into(), json!("minimal"));
            } else {
                tracing::debug!(
                    model = %model,
                    "this upstream cannot disable reasoning; leaving provider default"
                );
            }
        }
        ReasoningLevel::Low | ReasoningLevel::Medium | ReasoningLevel::High => {
            if let Some(wire) = level.wire() {
                obj.insert("reasoning_effort".into(), json!(wire));
            }
        }
        ReasoningLevel::Auto => {}
    }
}

/// Adapt the forwarded `/v1/chat/completions` body to the configured
/// provider. Idempotent — safe to call on every tool-loop round.
///
/// - `provider = "ollama"` → current behaviour: merge
///   `options.num_predict` / `options.num_ctx` from
///   `ollama_num_predict` / `ollama_num_ctx` (the two helpers below,
///   unchanged since they lived in `proxy.rs`).
/// - any other provider → remove the `options` object entirely (it is
///   Ollama-native; the browser never sends one today, but stripping
///   is the safe default against strict validation), and inject the
///   top-level `max_tokens` from `[llm].max_tokens`
///   (`LLM_MAX_TOKENS`). `ollama_num_predict` is honoured as
///   `max_tokens` on non-Ollama providers when `max_tokens` itself is
///   unset, so one knob covers both families — the generic
///   `max_tokens` wins when both are set.
/// - a client-supplied `reasoning: {"level": …}` object (plan
///   `1797985400000` R2) is consumed and stripped here for every
///   provider except Anthropic, and mapped onto the provider's own
///   knob (`think` for Ollama's thinking families, `reasoning_effort`
///   for the OpenAI reasoning families). Anthropic keeps the field —
///   [`crate::llm::anthropic::to_anthropic_body`] turns it into the
///   `thinking` block on every send. Unknown models fail open: the
///   knob is dropped and the provider default stands.
pub(crate) fn adapt_request_body(body: &mut Value, cfg: &LlmConfig) {
    sanitize_messages(body);
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match cfg.provider {
        LlmProvider::Ollama => {
            inject_ollama_num_predict(body, cfg.ollama_num_predict);
            inject_ollama_num_ctx(body, cfg.ollama_num_ctx);
            // P1-1 (§1.1 item 3): nudge the operator when a thinking
            // model runs on the 2048-token default context window.
            if ollama_num_ctx_nudge_needed(&model, cfg) {
                warn_ollama_num_ctx_once(&model);
            }
            let level = take_reasoning_level(body);
            inject_openai_reasoning(body, &model, level, cfg);
        }
        LlmProvider::OpenAiCompatible | LlmProvider::Mistral | LlmProvider::Anthropic => {
            if let Some(obj) = body.as_object_mut() {
                obj.remove("options");
            }
            let max_tokens = cfg.max_tokens.or(cfg.ollama_num_predict);
            if let (Some(mt), Some(obj)) = (max_tokens, body.as_object_mut()) {
                obj.insert("max_tokens".into(), json!(mt));
            }
            // OpenAI's `usage` object only shows up on a streamed
            // response when the request asks for it. Asking costs one
            // extra chunk and is what feeds the context-usage
            // indicator; an upstream that ignores the field simply
            // reports nothing and the indicator falls back to an
            // estimate.
            if let Some(obj) = body.as_object_mut() {
                let opts = obj.entry("stream_options").or_insert_with(|| json!({}));
                if let Some(opts) = opts.as_object_mut() {
                    opts.entry("include_usage").or_insert(json!(true));
                }
            }
            // Anthropic deliberately keeps the client's `reasoning`
            // field: the Anthropic wire translation consumes it on
            // every send and whitelists its output keys, so it never
            // reaches the Anthropic wire. The OpenAI-compatible family
            // (Ollama included) strips it here and speaks the generic
            // `reasoning_effort` knob.
            if !matches!(cfg.provider, LlmProvider::Anthropic) {
                let level = take_reasoning_level(body);
                inject_openai_reasoning(body, &model, level, cfg);
            }
        }
    }
}

/// Join the configured `base_url` with an OpenAI-style endpoint path
/// (`chat/completions`, `models`). A base that already ends in `/v1`
/// — Mistral's default `https://api.mistral.ai/v1`, or a gateway that
/// pins the version segment — keeps it: the path is appended without
/// a second `/v1`, which hosted APIs answer with 404
/// "no Route matched with those values". Any other base (Ollama's
/// `http://localhost:11434`, test fixtures) gets the `/v1` segment
/// added as before.
pub(crate) fn upstream_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/{path}")
    } else {
        format!("{base}/v1/{path}")
    }
}

/// Drop history entries that strict OpenAI-compatible APIs reject: an
/// `assistant` message with neither content nor `tool_calls` (Mistral
/// answers 400 "Assistant message must have either content or
/// tool_calls, but not none") and a `tool` message whose `tool_call_id`
/// has no matching assistant tool call. Ollama tolerates both; hosted
/// APIs do not. Runs for every provider — the dropped entries carry no
/// information.
///
/// The tool-call pairing is also repaired in place: an `assistant`
/// `tool_calls[]` that is NOT immediately followed by the matching
/// `tool` messages (e.g. a fork cut at the assistant bubble, or a
/// hand-crafted curl body) has the unanswered calls stripped first,
/// because strict upstreams reject `assistant(tool_calls)` followed
/// by a non-`tool` message with 400 code 3230
/// "invalid_request_message_order".
fn sanitize_messages(body: &mut Value) {
    let Some(arr) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };
    // Pass 1: strip the tool_calls that the contiguous run of `tool`
    // messages right after the assistant does not answer.
    let len = arr.len();
    for i in 0..len {
        if arr[i].get("role").and_then(|r| r.as_str()) != Some("assistant") {
            continue;
        }
        let Some(calls) = arr[i].get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };
        if calls.is_empty() {
            continue;
        }
        let call_ids: std::collections::HashSet<String> = calls
            .iter()
            .filter_map(|tc| tc.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        let mut covered: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut j = i + 1;
        while j < len {
            let m = &arr[j];
            if m.get("role").and_then(|r| r.as_str()) != Some("tool") {
                break;
            }
            match m.get("tool_call_id").and_then(|v| v.as_str()) {
                Some(id) if call_ids.contains(id) => {
                    covered.insert(id.to_string());
                    j += 1;
                }
                _ => break,
            }
        }
        if covered.len() == call_ids.len() {
            continue;
        }
        let strip_empty = match arr[i].get_mut("tool_calls").and_then(|t| t.as_array_mut()) {
            Some(calls_mut) => {
                calls_mut.retain(|tc| {
                    tc.get("id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| covered.contains(id))
                });
                calls_mut.is_empty()
            }
            None => false,
        };
        if strip_empty && let Some(obj) = arr[i].as_object_mut() {
            obj.remove("tool_calls");
        }
    }
    // Pass 2: drop empty assistants and orphan tool messages.
    let call_ids: std::collections::HashSet<String> = arr
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"))
        .filter_map(|m| m.get("tool_calls").and_then(|t| t.as_array()))
        .flatten()
        .filter_map(|tc| tc.get("id").and_then(|i| i.as_str()).map(str::to_string))
        .collect();
    arr.retain(|m| {
        let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "assistant" {
            let has_calls = m
                .get("tool_calls")
                .and_then(|t| t.as_array())
                .is_some_and(|a| !a.is_empty());
            has_calls || has_content(m)
        } else if role == "tool" {
            m.get("tool_call_id")
                .and_then(|i| i.as_str())
                .is_some_and(|id| call_ids.contains(id))
        } else {
            true
        }
    });
}

fn has_content(m: &Value) -> bool {
    match m.get("content") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

pub(crate) fn inject_ollama_num_predict(forward_body: &mut Value, ollama_num_predict: Option<u32>) {
    let Some(np) = ollama_num_predict else { return };
    let Some(obj) = forward_body.as_object_mut() else {
        return;
    };
    let options = if let Some(existing) = obj.get_mut("options") {
        existing
    } else {
        obj.insert("options".into(), json!({}));
        obj.get_mut("options")
            .expect("just inserted `options` as object")
    };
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
/// when explicitly told to. Preserves any pre-existing
/// `options.num_ctx` the browser set on the request — the
/// server knob wins on conflict so a misbehaving client
/// cannot shrink the context window. Moved here unchanged
/// from `proxy.rs`.
pub(crate) fn inject_ollama_num_ctx(forward_body: &mut Value, ollama_num_ctx: Option<u32>) {
    let Some(ctx) = ollama_num_ctx else { return };
    let Some(obj) = forward_body.as_object_mut() else {
        return;
    };
    let options = if let Some(existing) = obj.get_mut("options") {
        existing
    } else {
        obj.insert("options".into(), json!({}));
        obj.get_mut("options")
            .expect("just inserted `options` as object")
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ReasoningModelCapability;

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

    #[test]
    fn ollama_keeps_and_merges_options() {
        let mut cfg = cfg(LlmProvider::Ollama);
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
        let cfg = cfg(LlmProvider::Ollama);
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
        let cfg = cfg(LlmProvider::Ollama);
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
        let mut cfg = cfg(LlmProvider::Ollama);
        cfg.ollama_num_ctx = Some(8192);
        assert!(
            !ollama_num_ctx_nudge_needed("qwen4-35b-a3b", &cfg),
            "an explicitly raised window needs no nudge"
        );
    }

    #[test]
    fn num_ctx_nudge_uses_the_operator_capability_map() {
        let mut cfg = cfg(LlmProvider::Ollama);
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
    fn non_ollama_requests_stream_usage() {
        for provider in [
            LlmProvider::OpenAiCompatible,
            LlmProvider::Mistral,
            LlmProvider::Anthropic,
        ] {
            let mut b = body();
            adapt_request_body(&mut b, &cfg(provider));
            assert_eq!(
                b["stream_options"]["include_usage"],
                json!(true),
                "provider {provider:?} must ask for usage on the stream"
            );
        }
    }

    #[test]
    fn caller_supplied_stream_options_survive() {
        let mut b = body();
        b["stream_options"] = json!({"include_usage": false});
        adapt_request_body(&mut b, &cfg(LlmProvider::Mistral));
        assert_eq!(
            b["stream_options"]["include_usage"],
            json!(false),
            "an explicit caller value wins over our default"
        );
    }

    #[test]
    fn mistral_strips_options_and_sets_max_tokens() {
        let mut cfg = cfg(LlmProvider::Mistral);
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
        let mut cfg = cfg(LlmProvider::Mistral);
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
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        assert!(b.get("options").is_none());
        assert!(b.get("max_tokens").is_none());
        assert_eq!(b["model"], json!("m"));
    }

    #[test]
    fn adapt_is_idempotent_across_rounds() {
        let mut cfg = cfg(LlmProvider::Mistral);
        cfg.max_tokens = Some(512);
        let mut b = body();
        adapt_request_body(&mut b, &cfg);
        let once = b.clone();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b, once);
    }

    #[test]
    fn upstream_url_appends_v1_to_bare_base() {
        assert_eq!(
            upstream_url("http://localhost:11434", "chat/completions"),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            upstream_url("http://localhost:11434/", "models"),
            "http://localhost:11434/v1/models"
        );
    }

    #[test]
    fn sanitize_drops_empty_assistant_and_orphan_tool_messages() {
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": ""},
                {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "get_datetime", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "{}"},
                {"role": "tool", "tool_call_id": "call_ghost", "content": "{}"},
                {"role": "assistant", "content": "done"}
            ]
        });
        adapt_request_body(&mut b, &cfg);
        let msgs = b["messages"].as_array().unwrap();
        let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
        assert_eq!(msgs[1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(msgs[2]["tool_call_id"], "call_1");
    }

    #[test]
    fn sanitize_strips_unanswered_tool_calls_when_tool_run_is_cut() {
        // Regression for the C5 fork bug: forking at an assistant
        // bubble with tool_calls used to cut the `tool` results off,
        // and the next turn sent `assistant(tool_calls) -> user`,
        // which Mistral rejects with 400 code 3230. The unanswered
        // call must be stripped; the now-empty assistant (no content)
        // is dropped too.
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = json!({
            "messages": [
                {"role": "user", "content": "what time is it?"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "get_datetime", "arguments": "{}"}}
                ]},
                {"role": "user", "content": "and tomorrow?"}
            ]
        });
        adapt_request_body(&mut b, &cfg);
        let msgs = b["messages"].as_array().unwrap();
        let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "user"]);
    }

    #[test]
    fn sanitize_keeps_assistant_with_content_when_calls_are_stripped() {
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "let me check", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "get_datetime", "arguments": "{}"}}
                ]},
                {"role": "user", "content": "so?"}
            ]
        });
        adapt_request_body(&mut b, &cfg);
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["content"], "let me check");
        assert!(msgs[1].get("tool_calls").is_none());
    }

    #[test]
    fn sanitize_keeps_fully_answered_tool_round_untouched() {
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "get_datetime", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "{}"},
                {"role": "assistant", "content": "done"},
                {"role": "user", "content": "thanks"}
            ]
        });
        let before = b.clone();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["messages"], before["messages"]);
    }

    #[test]
    fn sanitize_keeps_only_the_answered_calls_on_partial_coverage() {
        let cfg = cfg(LlmProvider::Mistral);
        let mut b = json!({
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_a", "type": "function", "function": {"name": "x", "arguments": "{}"}},
                    {"id": "call_b", "type": "function", "function": {"name": "y", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_a", "content": "{}"},
                {"role": "user", "content": "ok"}
            ]
        });
        adapt_request_body(&mut b, &cfg);
        let msgs = b["messages"].as_array().unwrap();
        let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "user"]);
        assert_eq!(msgs[1]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(msgs[1]["tool_calls"][0]["id"], "call_a");
    }

    #[test]
    fn upstream_url_does_not_double_v1() {
        assert_eq!(
            upstream_url("https://api.mistral.ai/v1", "models"),
            "https://api.mistral.ai/v1/models"
        );
        assert_eq!(
            upstream_url("https://api.mistral.ai/v1/", "models"),
            "https://api.mistral.ai/v1/models"
        );
        assert_eq!(
            upstream_url("https://gateway.example.com/api/v3", "models"),
            "https://gateway.example.com/api/v3/v1/models"
        );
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
    fn reasoning_low_maps_to_reasoning_effort_for_qwen3_ollama() {
        let cfg = cfg(LlmProvider::Ollama);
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
        let cfg = cfg(LlmProvider::Ollama);
        let mut b = body_with_reasoning("deepseek-r1:70b", json!("off"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("none"));
    }

    #[test]
    fn reasoning_high_maps_to_effort_high_for_deepseek_r1_ollama() {
        let cfg = cfg(LlmProvider::Ollama);
        let mut b = body_with_reasoning("deepseek-r1:70b", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("high"));
    }

    #[test]
    fn reasoning_dropped_outside_capability_map() {
        let cfg = cfg(LlmProvider::Ollama);
        let mut b = body_with_reasoning("llama3.1", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert!(
            b.get("reasoning_effort").is_none(),
            "fail open on models outside the capability map"
        );
        assert!(b.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_config_map_enables_custom_family_and_filters_levels() {
        let mut cfg = cfg(LlmProvider::OpenAiCompatible);
        cfg.reasoning_models = vec![ReasoningModelCapability {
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
    fn reasoning_qwen4_works_out_of_the_box() {
        let cfg = cfg(LlmProvider::Ollama);
        let mut b = body_with_reasoning("qwen4-35b-a3b-gsq-ico-q3_xxs", json!("high"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b["reasoning_effort"], json!("high"));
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
    fn reasoning_auto_and_invalid_levels_inject_nothing() {
        let cfg = cfg(LlmProvider::Ollama);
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
    fn reasoning_field_survives_adapt_for_anthropic() {
        let cfg = cfg(LlmProvider::Anthropic);
        let mut b = body_with_reasoning("claude-sonnet-4-5", json!("medium"));
        adapt_request_body(&mut b, &cfg);
        assert_eq!(
            b["reasoning"]["level"],
            json!("medium"),
            "to_anthropic_body consumes the field on every send; \
             stripping it here would silently drop the knob"
        );
        assert!(b.get("reasoning_effort").is_none());
    }

    #[test]
    fn adapt_is_idempotent_with_a_reasoning_request() {
        let cfg = cfg(LlmProvider::OpenAiCompatible);
        let mut b = body_with_reasoning("gpt-5", json!("high"));
        adapt_request_body(&mut b, &cfg);
        let once = b.clone();
        adapt_request_body(&mut b, &cfg);
        assert_eq!(b, once);
        assert_eq!(b["reasoning_effort"], json!("high"));
    }

    #[test]
    fn capability_hint_lists_levels_for_builtin_families() {
        let cfg = cfg(LlmProvider::Ollama);
        assert_eq!(
            reasoning_capability_hint("qwen3:32b", &cfg, false),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("gpt-5-mini", &cfg, false),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("llama3.1", &cfg, false),
            None,
            "models outside every family carry no hint"
        );
    }

    #[test]
    fn capability_hint_uses_the_anthropic_families_when_asked() {
        let cfg = cfg(LlmProvider::Anthropic);
        assert_eq!(
            reasoning_capability_hint("claude-sonnet-4-5", &cfg, true),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("claude-3-5-sonnet", &cfg, true),
            None,
            "claude-3-5 sits outside the extended-thinking families"
        );
        assert_eq!(
            reasoning_capability_hint("qwen3:32b", &cfg, true),
            None,
            "the Anthropic family set does not cover OpenAI-compatible families"
        );
    }

    #[test]
    fn capability_hint_is_additive_on_the_operator_map() {
        let mut cfg = cfg(LlmProvider::Ollama);
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["local-thinker*".into()],
            levels: vec!["medium".into()],
        }];
        assert_eq!(
            reasoning_capability_hint("local-thinker:7b", &cfg, false),
            Some(vec!["medium".to_string()])
        );
        assert_eq!(reasoning_capability_hint("llama3.1", &cfg, false), None);
    }
}

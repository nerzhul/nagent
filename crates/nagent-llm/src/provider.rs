//! `llm::provider` — shared helpers and the exhaustive per-provider
//! dispatch for upstream request-body adaptation.
//!
//! Every wire rule is owned by the provider module that needs it:
//!
//! - [`crate::ollama`] — the Ollama-native `options.num_predict` /
//!   `options.num_ctx` knobs, the num_ctx nudge, no `stream_options`.
//! - [`crate::openai`] — the generic OpenAI-compatible rules
//!   (`options` strip, top-level `max_tokens`, `stream_options`
//!   gated on `stream: true`, the `reasoning_effort` mapping).
//! - [`crate::mistral`] — the Mistral rules (temperature lock and
//!   reasoning families for the Mistral 5 family) on top of the
//!   generic knobs.
//! - [`crate::anthropic`] — rides the generic knobs here, then
//!   translates the body to `/v1/messages` on send.
//!
//! This module keeps only what is genuinely shared: the
//! `ReasoningLevel` type, the glob matcher, the message sanitizer,
//! `upstream_url`, and [`adapt_request_body`] — the single entry
//! point whose `match` on [`LlmProvider`] is exhaustive, so adding a
//! provider variant without wiring its rule set is a compile error.

use serde_json::{Value, json};

use crate::config::{LlmConfig, LlmProvider};
use crate::{mistral, ollama, openai};

/// Reasoning-effort level a chat client may request per turn via the
/// `reasoning.level` field of the `/v1/chat/completions` body.
/// Mapped to each provider's own knob by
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
pub(crate) fn take_reasoning_level(body: &mut Value) -> Option<ReasoningLevel> {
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

/// The model id of a request body (`""` when absent).
pub(crate) fn body_model(body: &Value) -> String {
    body.get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Case-insensitive glob match: `*` is the only wildcard (ordered
/// segment match); a pattern without `*` matches by prefix — the
/// historical gate semantics.
pub(crate) fn model_matches_pattern(model: &str, pattern: &str) -> bool {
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

/// Which built-in reasoning-family list a provider's models are
/// checked against. Replaces the old `anthropic: bool` parameter:
/// the family set follows the provider, and the Mistral 5 family is
/// its own set since [`crate::mistral`] owns those rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningFamilySet {
    OpenAiCompatible,
    Mistral,
    Anthropic,
}

impl ReasoningFamilySet {
    /// The family set for an internal (boot-config) provider.
    pub fn for_provider(provider: LlmProvider) -> Self {
        match provider {
            LlmProvider::Anthropic => Self::Anthropic,
            LlmProvider::Mistral => Self::Mistral,
            LlmProvider::OpenAiCompatible | LlmProvider::Ollama => Self::OpenAiCompatible,
        }
    }

    /// The family set for a user-provider row, from its `kind`
    /// string (`openai`, `anthropic`, `mistral`, `ollama`,
    /// `openai_compatible`).
    pub fn for_kind(kind: &str) -> Self {
        match kind {
            "anthropic" => Self::Anthropic,
            "mistral" => Self::Mistral,
            _ => Self::OpenAiCompatible,
        }
    }

    fn families(self) -> &'static [&'static str] {
        match self {
            Self::OpenAiCompatible => openai::REASONING_FAMILIES,
            Self::Mistral => mistral::REASONING_FAMILIES,
            Self::Anthropic => crate::anthropic::ANTHROPIC_REASONING_FAMILIES,
        }
    }
}

/// Capability hint for one model id: the reasoning levels the
/// resolved provider would honour for this model, as wire strings.
/// `None` = the model sits outside every known family — the composer
/// selector then shows every level and no dropped-level badge,
/// because the server cannot know.
///
/// Resolved discovered-first (plan `1797532119304` §6): a fresh card
/// from [`crate::capabilities`] declares `capabilities.reasoning` and
/// overrides the family lists both ways (`Some(true)` → the standard
/// effort levels, `Some(false)` → no hint). Without a fresh card the
/// built-in families apply, with the operator's
/// `[llm].reasoning_models` map additive on top, exactly as before.
/// `upstream_key` is the registry namespace of the upstream being
/// listed — callers listing a *user* provider must pass that
/// provider's key, not the internal one.
pub fn reasoning_capability_hint(
    model: &str,
    cfg: &LlmConfig,
    families: ReasoningFamilySet,
    upstream_key: &str,
) -> Option<Vec<String>> {
    if let Some(card) = crate::capabilities::lookup_discovered(upstream_key, model)
        && let Some(reasoning) = card.reasoning
    {
        return reasoning.then_some(vec![
            "low".to_string(),
            "medium".to_string(),
            "high".to_string(),
        ]);
    }
    reasoning_levels_for(model, cfg, families.families()).map(|levels| {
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

/// Map a requested reasoning level onto the generic OpenAI-compatible
/// `reasoning_effort` knob — the field Ollama documents for its
/// `/v1/chat/completions` endpoint as well as OpenAI's own, so the
/// whole OpenAI-compatible family (Ollama included) shares one path
/// instead of an Ollama-bound special case. `Off` is dialect-specific:
/// Ollama documents `"none"` as the disable value, real OpenAI only
/// accepts `minimal` (gpt-5) and the o-series cannot disable reasoning
/// at all (dropped with a debug log). Models outside the capability
/// map fail open. `families` is the calling provider module's own
/// family list.
pub(crate) fn inject_reasoning_effort(
    body: &mut Value,
    model: &str,
    level: Option<ReasoningLevel>,
    cfg: &LlmConfig,
    families: &[&str],
) {
    let Some(level) = level else { return };
    if level == ReasoningLevel::Auto {
        return;
    }
    // Discovered-first (plan `1797532119304` §6): a fresh card's
    // `capabilities.reasoning` declares support both ways — `Some(true)`
    // honours the standard effort levels, `Some(false)` drops the knob
    // even for a family-matching id. Without a fresh card the built-in
    // families + operator map decide, as before. This keeps the wire
    // consistent with [`reasoning_capability_hint`], which resolves
    // the same way for the UI — a level the selector offers must
    // actually reach the upstream.
    let key = crate::capabilities::upstream_key(&cfg.base_url);
    let discovered = crate::capabilities::lookup_discovered(&key, model).and_then(|c| c.reasoning);
    let levels = match discovered {
        Some(true) => Some(vec![
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
        ]),
        Some(false) => None,
        None => reasoning_levels_for(model, cfg, families),
    };
    let Some(levels) = levels else {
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
/// The dispatch is an exhaustive `match` on [`LlmProvider`]: each
/// arm delegates to the provider module that owns the rules
/// ([`ollama`], [`openai`], [`mistral`]; Anthropic rides the generic
/// knobs and keeps the client's `reasoning` field for
/// [`crate::anthropic::to_anthropic_body`]). Adding an `LlmProvider`
/// variant without wiring its arm is a compile error, so the chosen
/// provider's rules are the ones applied — enforced by the type
/// system, not by convention.
///
/// Two behaviour changes vs. the pre-module layout, both ratified in
/// plan `1797532119304` §4:
///
/// - the Mistral 5 temperature lock is scoped to the Mistral
///   dispatch — a gateway serving `mistral-5*` ids must declare
///   `provider = "mistral"` to get the drop;
/// - the Mistral 5 family is a reasoning family, so
///   `reasoning.level` now reaches the upstream as
///   `reasoning_effort` instead of failing open.
pub fn adapt_request_body(body: &mut Value, cfg: &LlmConfig) {
    sanitize_messages(body);
    match cfg.provider {
        LlmProvider::Ollama => ollama::adapt_body(body, cfg),
        LlmProvider::OpenAiCompatible => openai::adapt_body(body, cfg),
        LlmProvider::Mistral => mistral::adapt_body(body, cfg),
        LlmProvider::Anthropic => openai::adapt_body_preserving_reasoning(body, cfg),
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
pub fn upstream_url(base_url: &str, path: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ReasoningModelCapability;

    /// Registry namespace no test ever records into — the hint tests
    /// exercise the family fallback, not the discovered tier.
    const NO_REGISTRY: &str = "http://hint-test-no-registry";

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

    #[test]
    fn glob_matcher_prefix_and_ordered_segments() {
        assert!(model_matches_pattern("qwen3:32b", "qwen3*"));
        assert!(model_matches_pattern("Mistral5-Nano", "mistral5*"));
        assert!(model_matches_pattern("qwen3:32b", "qwen3"));
        assert!(!model_matches_pattern("llama3.1", "qwen3*"));
        assert!(
            model_matches_pattern("a-b-c", "a*c"),
            "ordered segment match"
        );
        assert!(!model_matches_pattern("c-b-a", "a*c"));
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
    fn non_streaming_request_gets_no_stream_options() {
        // The blueprint `llm.prompt` / subtask / compaction calls are
        // `stream: false`; `stream_options` is invalid there and
        // strict hosted APIs answer 400 on it.
        for provider in [
            LlmProvider::OpenAiCompatible,
            LlmProvider::Mistral,
            LlmProvider::Anthropic,
        ] {
            let mut b = json!({
                "model": "m",
                "stream": false,
                "messages": [{"role": "user", "content": "hi"}],
            });
            adapt_request_body(&mut b, &cfg(provider));
            assert!(
                b.get("stream_options").is_none(),
                "stream_options must be absent on a non-streaming request for {provider:?}"
            );

            let mut b = json!({
                "model": "m",
                "stream": false,
                "stream_options": {"include_usage": true},
                "messages": [{"role": "user", "content": "hi"}],
            });
            adapt_request_body(&mut b, &cfg(provider));
            assert!(
                b.get("stream_options").is_none(),
                "a pre-existing stream_options must be stripped when stream is false ({provider:?})"
            );
        }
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
        let families = ReasoningFamilySet::for_provider(cfg.provider);
        assert_eq!(
            reasoning_capability_hint("qwen3:32b", &cfg, families, NO_REGISTRY),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("gpt-5-mini", &cfg, families, NO_REGISTRY),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("llama3.1", &cfg, families, NO_REGISTRY),
            None,
            "models outside every family carry no hint"
        );
    }

    #[test]
    fn capability_hint_uses_the_anthropic_families_when_asked() {
        let cfg = cfg(LlmProvider::Anthropic);
        let families = ReasoningFamilySet::for_provider(cfg.provider);
        assert_eq!(
            reasoning_capability_hint("claude-sonnet-4-5", &cfg, families, NO_REGISTRY),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("claude-3-5-sonnet", &cfg, families, NO_REGISTRY),
            None,
            "claude-3-5 sits outside the extended-thinking families"
        );
        assert_eq!(
            reasoning_capability_hint("qwen3:32b", &cfg, families, NO_REGISTRY),
            None,
            "the Anthropic family set does not cover OpenAI-compatible families"
        );
    }

    #[test]
    fn capability_hint_uses_the_mistral_families_when_asked() {
        let cfg = cfg(LlmProvider::Mistral);
        let families = ReasoningFamilySet::for_provider(cfg.provider);
        assert_eq!(
            reasoning_capability_hint("mistral-5", &cfg, families, NO_REGISTRY),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ])
        );
        assert_eq!(
            reasoning_capability_hint("mistral-small-latest", &cfg, families, NO_REGISTRY),
            None,
            "non-reasoning Mistral models carry no hint"
        );
        assert_eq!(
            reasoning_capability_hint("qwen3:32b", &cfg, families, NO_REGISTRY),
            None,
            "the Mistral family set does not cover OpenAI-compatible families"
        );
    }

    #[test]
    fn capability_hint_is_additive_on_the_operator_map() {
        let mut cfg = cfg(LlmProvider::Ollama);
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["local-thinker*".into()],
            levels: vec!["medium".into()],
        }];
        let families = ReasoningFamilySet::for_provider(cfg.provider);
        assert_eq!(
            reasoning_capability_hint("local-thinker:7b", &cfg, families, NO_REGISTRY),
            Some(vec!["medium".to_string()])
        );
        assert_eq!(
            reasoning_capability_hint("llama3.1", &cfg, families, NO_REGISTRY),
            None
        );
    }

    #[test]
    fn capability_hint_is_discovered_first() {
        let cfg = cfg(LlmProvider::Mistral);
        let families = ReasoningFamilySet::for_provider(cfg.provider);
        let key = "http://hint-test-discovered";
        crate::capabilities::record_cards(
            key,
            &[
                crate::capabilities::ModelCard {
                    reasoning: Some(true),
                    ..crate::capabilities::ModelCard::bare("mistral-small-latest")
                },
                crate::capabilities::ModelCard {
                    reasoning: Some(false),
                    ..crate::capabilities::ModelCard::bare("mistral-5")
                },
            ],
        );
        assert_eq!(
            reasoning_capability_hint("mistral-small-latest", &cfg, families, key),
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string()
            ]),
            "a discovered reasoning card hints the standard levels"
        );
        assert_eq!(
            reasoning_capability_hint("mistral-5", &cfg, families, key),
            None,
            "a card declaring reasoning:false overrides the family hint"
        );
    }

    #[test]
    fn family_set_maps_provider_and_kind_consistently() {
        assert_eq!(
            ReasoningFamilySet::for_provider(LlmProvider::Anthropic),
            ReasoningFamilySet::for_kind("anthropic")
        );
        assert_eq!(
            ReasoningFamilySet::for_provider(LlmProvider::Mistral),
            ReasoningFamilySet::for_kind("mistral")
        );
        for kind in ["openai", "ollama", "openai_compatible"] {
            assert_eq!(
                ReasoningFamilySet::for_kind(kind),
                ReasoningFamilySet::OpenAiCompatible
            );
        }
    }

    #[test]
    fn temperature_lock_is_scoped_to_the_mistral_provider() {
        // Plan 1797532119304 §4 decision 1: the drop is owned by the
        // Mistral dispatch. A gateway serving mistral-5 ids under
        // another provider keeps the client's temperature — it must
        // declare `provider = "mistral"` to get the rule.
        for provider in [
            LlmProvider::OpenAiCompatible,
            LlmProvider::Ollama,
            LlmProvider::Anthropic,
        ] {
            let mut b = json!({
                "model": "mistral-5",
                "stream": true,
                "temperature": 0.8,
                "messages": [{"role": "user", "content": "hi"}],
            });
            adapt_request_body(&mut b, &cfg(provider));
            assert_eq!(
                b["temperature"],
                json!(0.8),
                "temperature survives on {provider:?} — the lock is Mistral-scoped"
            );
        }

        let mut b = json!({
            "model": "mistral-5",
            "stream": true,
            "temperature": 0.8,
            "messages": [{"role": "user", "content": "hi"}],
        });
        adapt_request_body(&mut b, &cfg(LlmProvider::Mistral));
        assert!(b.get("temperature").is_none());
    }

    #[test]
    fn wire_contract_matrix() {
        // Plan 1797532119304 §3: one matrix over
        // provider × stream × model × temperature pinning the wire
        // contract each provider module owns.
        let models = [
            "mistral-5",
            "mistral-5-nano",
            "mistral-small-latest",
            "gpt-4o",
            "qwen3:32b",
            "claude-sonnet-4-5",
        ];
        for provider in [
            LlmProvider::Ollama,
            LlmProvider::OpenAiCompatible,
            LlmProvider::Mistral,
            LlmProvider::Anthropic,
        ] {
            for stream in [true, false] {
                for model in models {
                    for temperature in [None, Some(0.7)] {
                        let mut cfg = cfg(provider);
                        cfg.max_tokens = Some(1024);
                        cfg.ollama_num_predict = Some(512);
                        cfg.ollama_num_ctx = Some(4096);
                        let mut b = json!({
                            "model": model,
                            "stream": stream,
                            "options": {"seed": 42},
                            "messages": [{"role": "user", "content": "hi"}],
                            "reasoning": {"level": "high"},
                        });
                        if let Some(t) = temperature {
                            b["temperature"] = json!(t);
                        }
                        adapt_request_body(&mut b, &cfg);
                        let ctx = format!(
                            "{provider:?} stream={stream} model={model} temp={temperature:?}"
                        );

                        // stream_options ⟺ stream && non-Ollama.
                        let want_usage = stream && provider != LlmProvider::Ollama;
                        assert_eq!(
                            b.get("stream_options").is_some(),
                            want_usage,
                            "stream_options presence ({ctx})"
                        );

                        // options: Ollama merges the knobs, everyone
                        // else strips the object.
                        if provider == LlmProvider::Ollama {
                            assert_eq!(b["options"]["seed"], json!(42), "{ctx}");
                            assert_eq!(b["options"]["num_predict"], json!(512), "{ctx}");
                            assert_eq!(b["options"]["num_ctx"], json!(4096), "{ctx}");
                            assert!(b.get("max_tokens").is_none(), "{ctx}");
                        } else {
                            assert!(b.get("options").is_none(), "{ctx}");
                            assert_eq!(b["max_tokens"], json!(1024), "{ctx}");
                        }

                        // temperature: dropped only on the Mistral
                        // dispatch for the locked families.
                        let locked = provider == LlmProvider::Mistral
                            && (model.starts_with("mistral-5") || model.starts_with("mistral5"));
                        if temperature.is_some() {
                            assert_eq!(b.get("temperature").is_none(), locked, "{ctx}");
                        }

                        // reasoning: Anthropic keeps the client field;
                        // reasoning_effort only for mapped families.
                        if provider == LlmProvider::Anthropic {
                            assert_eq!(b["reasoning"]["level"], json!("high"), "{ctx}");
                            assert!(b.get("reasoning_effort").is_none(), "{ctx}");
                        } else {
                            assert!(b.get("reasoning").is_none(), "{ctx}");
                            let mapped = match provider {
                                LlmProvider::Mistral => {
                                    model.starts_with("mistral-5") || model.starts_with("mistral5")
                                }
                                LlmProvider::Ollama | LlmProvider::OpenAiCompatible => {
                                    model.starts_with("qwen3")
                                }
                                LlmProvider::Anthropic => unreachable!(),
                            };
                            assert_eq!(
                                b.get("reasoning_effort").is_some(),
                                mapped,
                                "reasoning_effort presence ({ctx})"
                            );
                            if mapped {
                                assert_eq!(b["reasoning_effort"], json!("high"), "{ctx}");
                            }
                        }
                    }
                }
            }
        }
    }
}

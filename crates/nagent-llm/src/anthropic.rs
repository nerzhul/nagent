//! Anthropic wire translation.
//!
//! The proxy speaks OpenAI-shaped `/v1/chat/completions` to the
//! browser and the tool loop; when the resolved provider is
//! `anthropic`, this module translates both directions at the seam:
//!
//! - outbound: [`to_anthropic_body`] rewrites the OpenAI request body
//!   into an Anthropic `/v1/messages` body (system split out,
//!   `max_tokens` defaulted — Anthropic requires it — `tools` /
//!   `tool_choice` / `tool_calls` / `tool` messages remapped to
//!   content blocks), [`request_url`] points at `/v1/messages`, and
//!   [`auth_headers`] sends `x-api-key` + `anthropic-version` instead
//!   of the OpenAI `Authorization: Bearer`;
//! - inbound: [`wrap_stream`] rewrites the Anthropic SSE event stream
//!   into OpenAI `chat.completion.chunk` frames so the tool loop and
//!   the browser see the exact same shape as every other provider.

use axum::http::{HeaderName, HeaderValue};
use futures_util::Stream;
use serde_json::{Value, json};

use crate::config::{LlmConfig, LlmProvider};
use crate::provider::ReasoningLevel;
use crate::sse::UpstreamByteStream;

pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireFormat {
    OpenAi,
    Anthropic,
}

pub fn wire_format(cfg: &LlmConfig) -> WireFormat {
    match cfg.provider {
        LlmProvider::Anthropic => WireFormat::Anthropic,
        _ => WireFormat::OpenAi,
    }
}

pub fn request_url(cfg: &LlmConfig) -> String {
    match wire_format(cfg) {
        WireFormat::OpenAi => crate::provider::upstream_url(&cfg.base_url, "chat/completions"),
        // The Anthropic base default (`https://api.anthropic.com`) has
        // no `/v1` segment, so append it explicitly.
        WireFormat::Anthropic => {
            format!("{}/v1/messages", cfg.base_url.trim_end_matches('/'))
        }
    }
}

/// Auth headers for the resolved provider. Anthropic uses `x-api-key`
/// (not `Authorization: Bearer`); every other provider uses the
/// bearer header. The key never enters a log or error string
/// (AGENTS.md §6).
pub fn auth_headers(cfg: &LlmConfig) -> Vec<(HeaderName, HeaderValue)> {
    match wire_format(cfg) {
        WireFormat::Anthropic => {
            let mut out = Vec::new();
            if let Some(key) = cfg.api_key.as_deref()
                && let Ok(v) = HeaderValue::from_str(key)
            {
                out.push((HeaderName::from_static("x-api-key"), v));
            }
            out.push((
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(ANTHROPIC_VERSION),
            ));
            out
        }
        WireFormat::OpenAi => crate::client::bearer_header(cfg.api_key.as_deref())
            .into_iter()
            .collect(),
    }
}

/// The Anthropic context-window probe: Anthropic's `GET /v1/models`
/// listing publishes no context-window field, so there is nothing to
/// probe — the window stays unknown unless the operator pins it in
/// `[llm].model_context_lengths`. Kept as a module-owned stub so the
/// dispatch in [`crate::context_window`] stays exhaustive over
/// [`LlmProvider`]: adding a provider variant without wiring its probe
/// is a compile error, exactly like [`crate::provider::adapt_request_body`].
pub(crate) async fn probe_context_window(
    _model: &str,
    _cfg: &LlmConfig,
    _http: &reqwest::Client,
) -> Option<u64> {
    None
}

/// Extended-thinking budget presets for the three UI effort levels.
/// Anthropic requires
/// `max_tokens > budget_tokens`; [`to_anthropic_body`] raises the
/// request's `max_tokens` when the budget would not fit.
fn thinking_budget(level: &ReasoningLevel) -> Option<u32> {
    match level {
        ReasoningLevel::Low => Some(2_048),
        ReasoningLevel::Medium => Some(8_192),
        ReasoningLevel::High => Some(16_384),
        ReasoningLevel::Off | ReasoningLevel::Auto => None,
    }
}

/// Built-in Claude families with known extended-thinking support.
/// Operator config (`[llm].reasoning_models`)
/// adds families on top; anything outside both fails open — no
/// `thinking` block, provider default stands.
pub(crate) const ANTHROPIC_REASONING_FAMILIES: &[&str] = &[
    "claude-3-7*",
    "claude*sonnet-4*",
    "claude*opus-4*",
    "claude*haiku-4*",
    "claude*fable*",
];

/// Resolve the client's `reasoning.level`
/// into an Anthropic `thinking` budget, gated on the capability map.
/// Anthropic rejects `thinking` on models that do not support it, so
/// unlike the OpenAI-compatible family this gate is hard: no match,
/// no block.
fn anthropic_thinking_budget(body: &Value, cfg: &LlmConfig) -> Option<u32> {
    let raw = body.pointer("/reasoning/level").and_then(Value::as_str)?;
    let level = ReasoningLevel::parse(raw)?;
    let budget = thinking_budget(&level)?;
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let Some(levels) =
        crate::provider::reasoning_levels_for(model, cfg, ANTHROPIC_REASONING_FAMILIES)
    else {
        tracing::debug!(
            model = %model,
            "reasoning level requested for a model outside the capability map; leaving provider default"
        );
        return None;
    };
    if !levels.contains(&level) {
        tracing::debug!(
            model = %model,
            "requested reasoning level is not in the model's supported set; leaving provider default"
        );
        return None;
    }
    Some(budget)
}

/// Rewrite an OpenAI-shaped chat body into an Anthropic
/// `/v1/messages` body. `tools` / `tool_calls` / `tool` result
/// messages are remapped to Anthropic content blocks; `system`
/// messages are joined into the top-level `system` field;
/// `max_tokens` defaults to 4096 (Anthropic rejects requests
/// without it). A `reasoning.level` field becomes the `thinking`
/// block (see [`anthropic_thinking_budget`]); the client-facing
/// field itself is never copied to the wire.
pub fn to_anthropic_body(body: &Value, cfg: &LlmConfig) -> Value {
    let obj = body.as_object().cloned().unwrap_or_default();
    let mut out = serde_json::Map::new();
    out.insert(
        "model".into(),
        obj.get("model").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "max_tokens".into(),
        obj.get("max_tokens").cloned().unwrap_or(json!(4096)),
    );
    out.insert("stream".into(), json!(true));
    let thinking = anthropic_thinking_budget(body, cfg);
    if let Some(budget) = thinking {
        out.insert(
            "thinking".into(),
            json!({ "type": "enabled", "budget_tokens": budget }),
        );
        // Anthropic rejects `max_tokens <= budget_tokens`; leave 4096
        // tokens of answer headroom beyond the thinking budget.
        let current = out
            .get("max_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(4096);
        if current <= u64::from(budget) {
            out.insert("max_tokens".into(), json!(u64::from(budget) + 4096));
        }
    }
    for key in ["temperature", "top_p", "stop_sequences"] {
        // Extended thinking forbids temperature/top_p overrides.
        if thinking.is_some() && matches!(key, "temperature" | "top_p") {
            continue;
        }
        if let Some(v) = obj.get(key) {
            out.insert(key.into(), v.clone());
        }
    }

    let mut system_parts: Vec<String> = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    for m in obj
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default()
    {
        let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("user");
        match role {
            "system" => {
                if let Some(text) = content_text(&m) {
                    system_parts.push(text);
                }
            }
            "tool" => {
                // A `tool` result becomes a user-role tool_result block.
                let tool_use_id = m
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let content = m.get("content").map(content_to_string).unwrap_or_default();
                messages.push(json!({
                    "role": "user",
                    "content": [{ "type": "tool_result", "tool_use_id": tool_use_id, "content": content }]
                }));
            }
            "assistant" => {
                let mut blocks: Vec<Value> = Vec::new();
                if let Some(text) = content_text(&m)
                    && !text.is_empty()
                {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                if let Some(calls) = m.get("tool_calls").and_then(|t| t.as_array()) {
                    for call in calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.get("id").cloned().unwrap_or(Value::Null),
                            "name": call.pointer("/function/name").cloned().unwrap_or(Value::Null),
                            "input": call.pointer("/function/arguments")
                                .and_then(|a| serde_json::from_str::<Value>(a.as_str().unwrap_or("{}")).ok())
                                .unwrap_or(json!({})),
                        }));
                    }
                }
                messages.push(json!({ "role": "assistant", "content": blocks }));
            }
            _ => {
                let content = match m.get("content") {
                    Some(Value::String(s)) => Value::String(s.clone()),
                    Some(Value::Array(parts)) => Value::Array(
                        parts
                            .iter()
                            .filter_map(|p| match p.get("type").and_then(|t| t.as_str()) {
                                Some("text") => Some(json!({
                                    "type": "text",
                                    "text": p.get("text").cloned().unwrap_or(Value::Null)
                                })),
                                Some("image_url") => p
                                    .pointer("/image_url/url")
                                    .and_then(|u| u.as_str())
                                    .and_then(|u| u.strip_prefix("data:"))
                                    .and_then(|rest| {
                                        rest.split_once(";base64,").map(|(mime, data)| json!({
                                            "type": "image",
                                            "source": { "type": "base64", "media_type": mime, "data": data }
                                        }))
                                    }),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => Value::String(String::new()),
                };
                messages.push(json!({ "role": "user", "content": content }));
            }
        }
    }
    if !system_parts.is_empty() {
        out.insert("system".into(), Value::String(system_parts.join("\n\n")));
    }
    out.insert("messages".into(), Value::Array(messages));

    if let Some(tools) = obj.get("tools").and_then(|t| t.as_array()) {
        let mapped: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                Some(json!({
                    "name": f.get("name").cloned().unwrap_or(Value::Null),
                    "description": f.get("description").cloned().unwrap_or(Value::Null),
                    "input_schema": f.get("parameters").cloned().unwrap_or(json!({"type":"object"})),
                }))
            })
            .collect();
        out.insert("tools".into(), Value::Array(mapped));
    }
    if let Some(tc) = obj.get("tool_choice") {
        let mapped = match tc {
            Value::String(s) if s == "auto" => json!({"type": "auto"}),
            Value::String(s) if s == "none" => json!({"type": "none"}),
            Value::String(s) if s == "required" => json!({"type": "any"}),
            other => other.clone(),
        };
        out.insert("tool_choice".into(), mapped);
    }
    Value::Object(out)
}

fn content_text(m: &Value) -> Option<String> {
    match m.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let text: Vec<String> = parts
                .iter()
                .filter_map(|p| {
                    if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                        p.get("text").and_then(|t| t.as_str()).map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect();
            Some(text.join("\n"))
        }
        _ => None,
    }
}

fn content_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Identity for every non-Anthropic provider.
pub fn wrap_stream(stream: UpstreamByteStream, cfg: &LlmConfig, model: &str) -> UpstreamByteStream {
    if wire_format(cfg) != WireFormat::Anthropic {
        return stream;
    }
    Box::pin(AnthropicTranslator::new(stream, model.to_string()))
}

struct AnthropicTranslator {
    inner: UpstreamByteStream,
    model: String,
    buf: String,
    pending_tool: Option<(String, String, String)>,
    tool_index: u32,
    done: bool,
}

impl AnthropicTranslator {
    fn new(inner: UpstreamByteStream, model: String) -> Self {
        Self {
            inner,
            model,
            buf: String::new(),
            pending_tool: None,
            tool_index: 0,
            done: false,
        }
    }

    fn chunk(&self, delta: Value, finish_reason: Value) -> String {
        let payload = json!({
            "id": "chatcmpl-nagent",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        format!("data: {payload}\n\n")
    }

    fn translate_frame(&mut self, raw: &str) -> String {
        let mut event = String::new();
        let mut data = String::new();
        for line in raw.split('\n') {
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("event:") {
                event = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data.push_str(rest.trim_start());
                data.push('\n');
            }
        }
        let Ok(v) = serde_json::from_str::<Value>(&data) else {
            return String::new();
        };
        match event.as_str() {
            "content_block_start" => {
                if let Some(block) = v.get("content_block")
                    && block.get("type").and_then(|t| t.as_str()) == Some("tool_use")
                {
                    self.pending_tool = Some((
                        block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string(),
                        block
                            .get("name")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string(),
                        String::new(),
                    ));
                }
                String::new()
            }
            "content_block_delta" => match v.pointer("/delta/type").and_then(|t| t.as_str()) {
                Some("text_delta") => {
                    let text = v
                        .pointer("/delta/text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    self.chunk(json!({ "content": text }), Value::Null)
                }
                Some("thinking_delta") => {
                    let text = v
                        .pointer("/delta/thinking")
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    self.chunk(json!({ "reasoning": text }), Value::Null)
                }
                Some("input_json_delta") => {
                    if let Some((_, _, args)) = self.pending_tool.as_mut() {
                        args.push_str(
                            v.pointer("/delta/partial_json")
                                .and_then(|t| t.as_str())
                                .unwrap_or(""),
                        );
                    }
                    String::new()
                }
                // `signature_delta` (extended-thinking signatures) is
                // intentionally dropped: v1 is display-only per plan
                // `1797985400000` R1 — re-sending signed thinking
                // blocks across multi-turn tool use is deferred, it
                // needs signature plumbing through the OpenAI-shaped
                // message history, which has no slot for them.
                _ => String::new(),
            },
            "content_block_stop" => {
                if let Some((id, name, args)) = self.pending_tool.take() {
                    let index = self.tool_index;
                    self.tool_index += 1;
                    self.chunk(
                        json!({
                            "tool_calls": [{
                                "index": index,
                                "id": id,
                                "type": "function",
                                "function": { "name": name, "arguments": args },
                            }]
                        }),
                        Value::Null,
                    )
                } else {
                    String::new()
                }
            }
            "message_delta" => {
                let stop = v.pointer("/delta/stop_reason").and_then(|s| s.as_str());
                let finish = match stop {
                    Some("end_turn") | Some("stop_sequence") => json!("stop"),
                    Some("tool_use") => json!("tool_calls"),
                    Some("max_tokens") => json!("length"),
                    _ => Value::Null,
                };
                self.chunk(json!({}), finish)
            }
            "message_stop" => {
                self.done = true;
                String::new()
            }
            "error" => {
                let msg = v
                    .pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("anthropic upstream error");
                format!(
                    "event: error\ndata: {}\n\n",
                    json!({ "error": "upstream error", "detail": msg })
                )
            }
            _ => String::new(),
        }
    }
}

impl Stream for AnthropicTranslator {
    type Item = Result<bytes::Bytes, reqwest::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        loop {
            while let Some(pos) = self.buf.find("\n\n") {
                let raw: String = self.buf.drain(..pos + 2).collect();
                let out = self.translate_frame(&raw);
                if !out.is_empty() {
                    return Poll::Ready(Some(Ok(bytes::Bytes::from(out))));
                }
            }
            if self.done {
                return Poll::Ready(None);
            }
            match std::pin::Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    self.buf.push_str(&String::from_utf8_lossy(&chunk));
                }
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e))),
                Poll::Ready(None) => {
                    if !self.buf.trim().is_empty() {
                        let raw = std::mem::take(&mut self.buf);
                        let out = self.translate_frame(&raw);
                        if !out.is_empty() {
                            return Poll::Ready(Some(Ok(bytes::Bytes::from(out))));
                        }
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    fn cfg() -> LlmConfig {
        LlmConfig {
            provider: LlmProvider::Anthropic,
            base_url: "https://api.anthropic.com".into(),
            default_model: "claude-sonnet-4-5".into(),
            ..Default::default()
        }
    }

    #[test]
    fn request_url_and_headers() {
        let mut c = cfg();
        c.api_key = Some("sk-ant-test".into());
        assert_eq!(request_url(&c), "https://api.anthropic.com/v1/messages");
        let headers = auth_headers(&c);
        assert!(headers.iter().any(|(n, _)| n.as_str() == "x-api-key"));
        assert!(
            headers
                .iter()
                .any(|(n, _)| n.as_str() == "anthropic-version")
        );
        assert!(
            !headers
                .iter()
                .any(|(n, _)| *n == axum::http::header::AUTHORIZATION)
        );
    }

    #[test]
    fn body_translation_splits_system_and_tool_messages() {
        let body = json!({
            "model": "claude-sonnet-4-5",
            "messages": [
                {"role": "system", "content": "be nice"},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "{\"temp\": 20}"},
                {"role": "user", "content": "thanks"}
            ],
            "tools": [{"type": "function", "function": {"name": "get_weather", "description": "weather", "parameters": {"type": "object"}}}],
            "tool_choice": "auto",
        });
        let out = to_anthropic_body(&body, &cfg());
        assert_eq!(out["system"], "be nice");
        assert_eq!(out["max_tokens"], json!(4096));
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["input"]["city"], "Paris");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(out["tools"][0]["name"], "get_weather");
        assert_eq!(out["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(out["tool_choice"]["type"], "auto");
    }

    #[tokio::test]
    async fn stream_translation_emits_openai_chunks() {
        let frames = concat_frames();
        let raw: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![Ok(bytes::Bytes::from(frames))];
        let stream: UpstreamByteStream = Box::pin(futures_util::stream::iter(raw.into_iter()));
        let mut out = wrap_stream(stream, &cfg(), "claude-sonnet-4-5");
        let mut text = String::new();
        while let Some(chunk) = out.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert!(text.contains("\"content\":\"Hello"));
        assert!(text.contains("\"tool_calls\""));
        assert!(text.contains("get_weather"));
        assert!(
            text.contains("\"finish_reason\":\"tool_calls\"")
                || text.contains("\"finish_reason\":\"stop\"")
        );
    }

    fn concat_frames() -> String {
        let mut s = String::new();
        s.push_str("event: message_start\ndata: {\"type\":\"message_start\"}\n\n");
        s.push_str("event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\"}}\n\n");
        s.push_str("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n");
        s.push_str("event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\"}}\n\n");
        s.push_str("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\"}}\n\n");
        s.push_str("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"Paris\\\"}\"}}\n\n");
        s.push_str("event: content_block_stop\ndata: {\"type\":\"content_block_stop\"}\n\n");
        s.push_str("event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n");
        s.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
        s
    }

    #[test]
    fn thinking_block_maps_reasoning_levels_to_budgets() {
        let body = json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 4096,
            "temperature": 0.7,
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": "medium"},
        });
        let out = to_anthropic_body(&body, &cfg());
        assert_eq!(out["thinking"]["type"], json!("enabled"));
        assert_eq!(out["thinking"]["budget_tokens"], json!(8192));
        assert_eq!(
            out["max_tokens"],
            json!(12288),
            "8192 budget + 4096 answer headroom"
        );
        assert!(
            out.get("temperature").is_none(),
            "extended thinking forbids temperature overrides"
        );
        assert!(
            out.get("reasoning").is_none(),
            "the client-facing field must not appear on the Anthropic wire"
        );
    }

    #[test]
    fn thinking_keeps_a_max_tokens_already_large_enough() {
        let body = json!({
            "model": "claude-opus-4-1",
            "max_tokens": 32768,
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": "high"},
        });
        let out = to_anthropic_body(&body, &cfg());
        assert_eq!(out["thinking"]["budget_tokens"], json!(16384));
        assert_eq!(out["max_tokens"], json!(32768));
    }

    #[test]
    fn thinking_is_skipped_for_unsupported_models_and_passive_levels() {
        for model in ["claude-3-5-sonnet-20241022", "gpt-5"] {
            let body = json!({
                "model": model,
                "messages": [{"role": "user", "content": "hi"}],
                "temperature": 0.7,
                "reasoning": {"level": "high"},
            });
            let out = to_anthropic_body(&body, &cfg());
            assert!(
                out.get("thinking").is_none(),
                "{model} must not get a thinking block"
            );
            assert_eq!(
                out["temperature"],
                json!(0.7),
                "without a thinking block the temperature survives"
            );
        }
        let body = json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": "auto"},
        });
        assert!(to_anthropic_body(&body, &cfg()).get("thinking").is_none());
    }

    #[test]
    fn thinking_honours_the_configured_capability_map() {
        use crate::config::ReasoningModelCapability;
        let mut cfg = cfg();
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["local-thinker*".into()],
            levels: vec!["medium".into()],
        }];
        let body = json!({
            "model": "local-thinker:8b",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": "medium"},
        });
        let out = to_anthropic_body(&body, &cfg);
        assert_eq!(out["thinking"]["budget_tokens"], json!(8192));

        let body = json!({
            "model": "local-thinker:8b",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"level": "high"},
        });
        assert!(
            to_anthropic_body(&body, &cfg).get("thinking").is_none(),
            "levels outside the configured set get no thinking block"
        );
    }

    #[tokio::test]
    async fn thinking_delta_translates_to_reasoning_deltas() {
        let mut frames = String::new();
        frames.push_str("event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"thinking\"}}\n\n");
        frames.push_str("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Hmm\"}}\n\n");
        frames.push_str("event: content_block_stop\ndata: {\"type\":\"content_block_stop\"}\n\n");
        frames.push_str("event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"answer\"}}\n\n");
        frames.push_str("event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n");
        let raw: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![Ok(bytes::Bytes::from(frames))];
        let stream: UpstreamByteStream = Box::pin(futures_util::stream::iter(raw.into_iter()));
        let mut out = wrap_stream(stream, &cfg(), "claude-sonnet-4-5");
        let mut text = String::new();
        while let Some(chunk) = out.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
        assert!(
            text.contains("\"reasoning\":\"Hmm"),
            "thinking deltas must surface as delta.reasoning for the existing UI path"
        );
        assert!(text.contains("\"content\":\"answer"));
    }
}

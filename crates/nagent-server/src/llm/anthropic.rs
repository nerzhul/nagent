//! Anthropic wire translation (plan 1796220971384 phase 3).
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
use serde_json::{json, Value};

use crate::config::{LlmConfig, LlmProvider};
use crate::llm::sse::UpstreamByteStream;

/// Anthropic API version header sent on every translated request.
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Which wire protocol the resolved provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireFormat {
    OpenAi,
    Anthropic,
}

pub(crate) fn wire_format(cfg: &LlmConfig) -> WireFormat {
    match cfg.provider {
        LlmProvider::Anthropic => WireFormat::Anthropic,
        _ => WireFormat::OpenAi,
    }
}

/// Upstream URL for a chat completion under the resolved provider.
pub(crate) fn request_url(cfg: &LlmConfig) -> String {
    match wire_format(cfg) {
        WireFormat::OpenAi => crate::llm::provider::upstream_url(&cfg.base_url, "chat/completions"),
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
pub(crate) fn auth_headers(cfg: &LlmConfig) -> Vec<(HeaderName, HeaderValue)> {
    match wire_format(cfg) {
        WireFormat::Anthropic => {
            let mut out = Vec::new();
            if let Some(key) = cfg.api_key.as_deref() {
                if let Ok(v) = HeaderValue::from_str(key) {
                    out.push((HeaderName::from_static("x-api-key"), v));
                }
            }
            out.push((
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(ANTHROPIC_VERSION),
            ));
            out
        }
        WireFormat::OpenAi => crate::llm::client::bearer_header(cfg.api_key.as_deref())
            .into_iter()
            .collect(),
    }
}

/// Rewrite an OpenAI-shaped chat body into an Anthropic
/// `/v1/messages` body. `tools` / `tool_calls` / `tool` result
/// messages are remapped to Anthropic content blocks; `system`
/// messages are joined into the top-level `system` field;
/// `max_tokens` defaults to 4096 (Anthropic rejects requests
/// without it).
pub(crate) fn to_anthropic_body(body: &Value) -> Value {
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
    for key in ["temperature", "top_p", "stop_sequences"] {
        if let Some(v) = obj.get(key) {
            out.insert(key.into(), v.clone());
        }
    }

    // System messages → top-level `system` (concatenated).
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
                if let Some(text) = content_text(&m) {
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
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
                // user (or unknown): keep text / image blocks.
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

/// Extract the text of a message's `content` (string or text blocks).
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

/// Wrap an upstream byte stream so an Anthropic SSE event stream is
/// rewritten into OpenAI `chat.completion.chunk` frames. Identity for
/// every non-Anthropic provider.
pub(crate) fn wrap_stream(
    stream: UpstreamByteStream,
    cfg: &LlmConfig,
    model: &str,
) -> UpstreamByteStream {
    if wire_format(cfg) != WireFormat::Anthropic {
        return stream;
    }
    Box::pin(AnthropicTranslator::new(stream, model.to_string()))
}

struct AnthropicTranslator {
    inner: UpstreamByteStream,
    model: String,
    buf: String,
    /// Pending tool_use block: (id, name, accumulated input JSON).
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

    /// Translate one complete Anthropic SSE frame (`event: …\ndata: …`)
    /// into zero or more OpenAI frames.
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
                if let Some(block) = v.get("content_block") {
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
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
            // Drain complete frames from the buffer first.
            while let Some(pos) = self.buf.find("\n\n") {
                let raw: String = self.buf.drain(..pos + 2).collect();
                let out = self.translate_frame(&raw);
                if !out.is_empty() {
                    // Push the remainder back and yield the translated
                    // bytes; the buffer keeps whatever followed.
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
                    // Flush any trailing partial frame.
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
        assert!(headers
            .iter()
            .any(|(n, _)| n.as_str() == "anthropic-version"));
        assert!(!headers
            .iter()
            .any(|(n, _)| *n == axum::http::header::AUTHORIZATION));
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
        let out = to_anthropic_body(&body);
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
}

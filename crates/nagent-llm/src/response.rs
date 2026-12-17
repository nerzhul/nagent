//! Response-side normalization for non-streaming chat completions.
//!
//! The request side has per-provider wire rules ([`crate::mistral`],
//! [`crate::openai`], [`crate::anthropic`]); the response side was
//! re-parsed at every call site with a bare `/choices/0/message/content`
//! string lookup, so any dialect answering with structured content
//! parts (reasoning models, some gateways) was silently read as an
//! empty answer. This module is the single place that turns a
//! non-streaming response body into the visible assistant text, across
//! the shapes the streaming path ([`crate::sse`]) already accepts.

use serde_json::Value;

/// Part types that carry visible answer text inside a structured
/// `content` array. Reasoning parts (`reasoning`, `thinking`, …) are
/// deliberately excluded even when they carry a `text` field.
const TEXT_PART_TYPES: &[&str] = &["text", "output_text"];

/// The visible text of one assistant `message` object: `content` as a
/// plain string, or `content` as an array of typed parts whose
/// [`TEXT_PART_TYPES`] entries are concatenated. `None` when neither
/// shape is present, so callers can fail loudly instead of reading an
/// unrecognized dialect as an empty answer.
pub fn message_text(message: &Value) -> Option<String> {
    match message.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => parts_text(parts),
        _ => None,
    }
}

/// The visible assistant text of a non-streaming response body: the
/// OpenAI `choices[0].message` shape first, then the Anthropic
/// top-level `content` array. See [`message_text`] for the accepted
/// content shapes.
pub fn response_assistant_text(body: &Value) -> Option<String> {
    if let Some(message) = body.pointer("/choices/0/message") {
        return message_text(message);
    }
    match body.get("content") {
        Some(Value::Array(parts)) => parts_text(parts),
        _ => None,
    }
}

fn parts_text(parts: &[Value]) -> Option<String> {
    let mut out = String::new();
    let mut found = false;
    for part in parts {
        let carries_text = match part.get("type").and_then(Value::as_str) {
            Some(t) => TEXT_PART_TYPES.contains(&t),
            None => true,
        };
        if !carries_text {
            continue;
        }
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            out.push_str(text);
            found = true;
        }
    }
    found.then_some(out)
}

/// One-line, response-side-only description of a body's shape for
/// error messages and logs: where the text was looked for, what was
/// found instead, the finish reason and the reported usage. Never
/// includes request data (AGENTS.md §6).
pub fn describe_response_shape(body: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(message) = body.pointer("/choices/0/message") {
        let keys: Vec<&str> = message
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        parts.push(format!("message keys={keys:?}"));
        match message.get("content") {
            Some(Value::String(s)) => parts.push(format!("content=string({} chars)", s.len())),
            Some(Value::Array(p)) => parts.push(format!("content=array({} parts)", p.len())),
            Some(other) => parts.push(format!("content={}", json_type(other))),
            None => parts.push("content=missing".into()),
        }
    } else {
        parts.push("no choices[0].message".into());
    }
    let finish = body
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("n/a");
    parts.push(format!("finish_reason={finish}"));
    if let Some(usage) = body.get("usage") {
        let completion = usage.get("completion_tokens").and_then(Value::as_u64);
        let reasoning = usage
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64);
        let prompt = usage.get("prompt_tokens").and_then(Value::as_u64);
        parts.push(format!(
            "usage: completion={} reasoning={} prompt={}",
            completion
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".into()),
            reasoning
                .map(|v| v.to_string())
                .unwrap_or_else(|| "?".into()),
            prompt.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
        ));
    }
    parts.join("; ")
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn string_content_passes_through() {
        let body = json!({"choices": [{"message": {"content": "hi"}}]});
        assert_eq!(response_assistant_text(&body).as_deref(), Some("hi"));
    }

    #[test]
    fn empty_string_content_is_recognized() {
        let body = json!({"choices": [{"message": {"content": ""}}]});
        assert_eq!(response_assistant_text(&body).as_deref(), Some(""));
    }

    #[test]
    fn part_arrays_concatenate_text_parts_only() {
        let body = json!({"choices": [{"message": {"content": [
            {"type": "reasoning", "text": "thinking…"},
            {"type": "text", "text": "Brief "},
            {"type": "output_text", "text": "answer"},
        ]}}]});
        assert_eq!(
            response_assistant_text(&body).as_deref(),
            Some("Brief answer")
        );
    }

    #[test]
    fn untyped_parts_with_text_are_kept() {
        let message = json!({"content": [{"text": "hi"}]});
        assert_eq!(message_text(&message).as_deref(), Some("hi"));
    }

    #[test]
    fn reasoning_only_arrays_yield_none() {
        let body = json!({"choices": [{"message": {"content": [
            {"type": "reasoning", "text": "thinking…"}
        ]}}]});
        assert_eq!(response_assistant_text(&body), None);
    }

    #[test]
    fn null_or_missing_content_yields_none() {
        let null_content = json!({"choices": [{"message": {"content": null}}]});
        assert_eq!(response_assistant_text(&null_content), None);
        let missing = json!({"choices": [{"message": {"role": "assistant"}}]});
        assert_eq!(response_assistant_text(&missing), None);
    }

    #[test]
    fn anthropic_top_level_content_array_is_read() {
        let body = json!({"content": [{"type": "text", "text": "bonjour"}]});
        assert_eq!(response_assistant_text(&body).as_deref(), Some("bonjour"));
    }

    #[test]
    fn shape_description_carries_response_metadata_only() {
        let body = json!({
            "choices": [{
                "message": {"role": "assistant", "content": [{"type": "text", "text": "x"}]},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 2397,
                "completion_tokens": 2010,
                "completion_tokens_details": {"reasoning_tokens": 1591}
            }
        });
        let desc = describe_response_shape(&body);
        assert!(desc.contains("finish_reason=stop"), "{desc}");
        assert!(desc.contains("content=array(1 parts)"), "{desc}");
        assert!(desc.contains("completion=2010"), "{desc}");
        assert!(desc.contains("reasoning=1591"), "{desc}");
        assert!(desc.contains("message keys="), "{desc}");
    }
}

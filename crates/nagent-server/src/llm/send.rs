//! `llm::send` — the one place that turns an adapted request body
//! into an upstream POST.
//!
//! The provider wire rules stay owned by the provider modules
//! ([`crate::llm::provider`] for the adaptation,
//! [`crate::llm::anthropic`] for the wire-format translation, url and
//! auth headers); this module only composes them, so the one-shot
//! callers (adjudication, blueprint `llm` nodes, compaction
//! summaries, subtask rounds) cannot drift apart — a skipped
//! translation or a forgotten auth header becomes impossible.

use serde_json::Value;

use crate::config::LlmConfig;

/// Translate an already-adapted body into the upstream's wire format.
/// Streaming paths that build their own request (the tool loop
/// rounds) use this alone.
pub fn translate(cfg: &LlmConfig, adapted_body: &Value) -> Value {
    match crate::llm::anthropic::wire_format(cfg) {
        crate::llm::anthropic::WireFormat::Anthropic => {
            crate::llm::anthropic::to_anthropic_body(adapted_body, cfg)
        }
        crate::llm::anthropic::WireFormat::OpenAi => adapted_body.clone(),
    }
}

/// Build the upstream POST for an already-adapted body: wire-format
/// translation, request url, auth headers, JSON content type. The
/// caller keeps control of the adapt ordering (several callers insert
/// their own `max_tokens` between adapt and translate) and of the
/// send itself (timeout, error mapping).
pub fn chat_request(
    http: &reqwest::Client,
    cfg: &LlmConfig,
    adapted_body: &Value,
) -> reqwest::RequestBuilder {
    let mut req = http
        .post(crate::llm::anthropic::request_url(cfg))
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    for (name, value) in crate::llm::anthropic::auth_headers(cfg) {
        req = req.header(name, value);
    }
    req.body(translate(cfg, adapted_body).to_string())
}

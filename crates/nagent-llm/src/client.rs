//! `llm::client` — the upstream HTTP client + the proxy-wide error type.
//!
//! `LlmClient` is the cheaply-cloneable handle shared across every
//! `/v1/*` request. `LlmError` is mapped to HTTP responses by the
//! `IntoResponse` impl below so each handler stays free of status-code
//! arithmetic.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use crate::config::LlmConfig;

/// Header the browser uses to propagate the active chat-session id
/// into per-session agents (`read_document` reads it through
/// `UserContext::chat_session_id`). Lowercased per the SSE/header
/// spec; case-insensitive lookup via `HeaderMap::get` makes this
/// safe regardless.
pub const CHAT_SESSION_HEADER: &str = "x-chat-session-id";

#[derive(Clone, Debug)]
pub struct LlmClient {
    pub http: reqwest::Client,
    pub cfg: Arc<LlmConfig>,
}

impl LlmClient {
    /// Build a client. The `request_timeout` is used as the per-byte
    /// idle timeout on the streaming body; we deliberately do **not**
    /// apply a global request timeout because long generations would
    /// otherwise be cut short.
    pub fn new(cfg: Arc<LlmConfig>) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            // Long-running streams need this off; the per-chunk idle
            // timeout below is the only thing that should ever close
            // a generation.
            .timeout(Duration::from_secs(86_400))
            .connect_timeout(Duration::from_secs(10))
            // Some hosted OpenAI-compatible APIs (Mistral included)
            // reject requests without a User-Agent; identify the
            // proxy on every upstream call (chat completions, /models,
            // tool-loop rounds all share this client).
            .user_agent(concat!("nagent/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| LlmError::BadRequest(format!("reqwest build failed: {e}")))?;
        Ok(Self { http, cfg })
    }

    /// Borrow the live config (CORS allow-list, upstream URL, etc.).
    /// Used by the router builder to wire the CORS middleware without
    /// keeping a duplicate `Arc<LlmConfig>` in [`crate::AppState`].
    pub fn cfg(&self) -> &LlmConfig {
        &self.cfg
    }

    pub fn auth_header(&self) -> Option<(HeaderName, HeaderValue)> {
        bearer_header(self.cfg.api_key.as_deref())
    }
}

/// Build the outbound `Authorization: Bearer …` header pair from an
/// upstream API key. Shared by the proxy's per-request forward (which
/// uses the *resolved* provider's key) and the
/// `/v1/models` fetch. The key never enters a log or error string
/// (AGENTS.md §6).
pub fn bearer_header(api_key: Option<&str>) -> Option<(HeaderName, HeaderValue)> {
    let key = api_key?;
    let value = format!("Bearer {key}");
    // `Bearer ` is ASCII so this never fails in practice.
    let hv = HeaderValue::from_str(&value).ok()?;
    Some((header::AUTHORIZATION, hv))
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("chat proxy is disabled on this server")]
    Disabled,
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("upstream returned {status}: {body}")]
    Upstream { status: StatusCode, body: String },
    /// The upstream rejected the request because the requested model
    /// is not known to it (Ollama `"model 'X' not found"`, OpenAI
    /// `"model_not_found"`). The chat UI surfaces the friendly form
    /// with a list of models the upstream *does* serve, so the user
    /// can pick one and retry instead of staring at a 404 + raw JSON.
    #[error("model `{name}` not found")]
    ModelNotFound {
        /// The model name the caller requested.
        name: String,
        /// Optional plain upstream message (Ollama `"model 'llama3.1'
        /// not found"`, …) — preserved for transparency.
        upstream_message: Option<String>,
        /// Models the upstream actually serves, as best we could
        /// fetch. `None` when the follow-up `/v1/models` call also
        /// failed (the upstream is degraded but the not-found signal
        /// is still actionable).
        available: Option<Vec<String>>,
    },
    #[error("context length exceeded")]
    ContextLengthExceeded {
        /// The upstream's own message, already truncated. Never the raw
        /// body: it can echo prompt content (AGENTS.md §6).
        upstream_message: Option<String>,
    },
    /// Mistral error 3051: the model controls its sampling through
    /// `reasoning_effort` and rejected an explicit `temperature`.
    /// Surfaced as a structured, actionable error (plan
    /// `1797532119304` §4.4) — the chat UI renders the hints instead
    /// of a raw 400, the same treatment `ModelNotFound` gets.
    #[error("temperature is controlled by reasoning_effort for this model")]
    TemperatureControlledByReasoning {
        /// The upstream's own message, already truncated.
        upstream_message: Option<String>,
    },
    #[error("agents disabled on this server")]
    AgentsDisabled,
    #[error("agent `{0}` not found")]
    AgentNotFound(String),
}

impl IntoResponse for LlmError {
    fn into_response(self) -> Response {
        match self {
            // 404 makes the chat view render its "disabled" notice
            // without the user having to read a stack trace.
            LlmError::Disabled => (StatusCode::NOT_FOUND, "llm disabled").into_response(),
            LlmError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
            LlmError::Upstream { status, body } => {
                let mut resp = (status, body).into_response();
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                resp
            }
            LlmError::ModelNotFound {
                name,
                upstream_message,
                available,
            } => {
                // Stable, machine-friendly shape: the chat UI checks
                // `error.type === "model_not_found"` and renders a
                // picker over `error.available` rather than the raw
                // upstream body. `param` carries the offending name
                // (matches OpenAI's convention for invalid_request_error
                // payloads so JS code doesn't need a special case for
                // this single error type).
                let message = upstream_message
                    .clone()
                    .unwrap_or_else(|| format!("model `{name}` not found"));
                let mut payload = serde_json::json!({
                    "error": {
                        "type": "model_not_found",
                        "message": message,
                        "param": name,
                    }
                });
                if let Some(models) = available {
                    payload["error"]["available"] = serde_json::Value::Array(
                        models.into_iter().map(serde_json::Value::String).collect(),
                    );
                }
                let body = payload.to_string();
                let mut resp = Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(axum::body::Body::from(body))
                    .expect("static response builder is valid");
                resp.headers_mut()
                    .entry(HeaderName::from_static("x-error-type"))
                    .or_insert(HeaderValue::from_static("model_not_found"));
                resp
            }
            LlmError::ContextLengthExceeded { upstream_message } => {
                // Same envelope as `ModelNotFound`: the chat UI keys off
                // `error.type` and renders the hints instead of a wall of
                // raw upstream JSON.
                let payload = serde_json::json!({
                    "error": {
                        "type": "context_length_exceeded",
                        "message": upstream_message
                            .unwrap_or_else(|| "the request exceeds the upstream context window".to_string()),
                        "hints": [
                            "Start a new chat, or shorten the conversation.",
                            "Raise the context window: `ollama_num_ctx` / `LLM_OLLAMA_NUM_CTX` / `OLLAMA_CONTEXT_LENGTH`.",
                            "Or switch to a model with a larger context window.",
                        ],
                    }
                });
                let body = payload.to_string();
                let mut resp = Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(axum::body::Body::from(body))
                    .expect("static response builder is valid");
                resp.headers_mut()
                    .entry(HeaderName::from_static("x-error-type"))
                    .or_insert(HeaderValue::from_static("context_length_exceeded"));
                resp
            }
            LlmError::TemperatureControlledByReasoning { upstream_message } => {
                // Same envelope as `ModelNotFound` / `ContextLengthExceeded`:
                // the chat UI keys off `error.type` and renders the
                // hints instead of a wall of raw upstream JSON.
                let payload = serde_json::json!({
                    "error": {
                        "type": "temperature_controlled_by_reasoning",
                        "message": upstream_message.unwrap_or_else(|| {
                            "this model controls its temperature through reasoning_effort".to_string()
                        }),
                        "hints": [
                            "Omit the temperature parameter for this model.",
                            "Pick a reasoning level instead (the chevron on the model's row in the picker) — it drives sampling for reasoning models.",
                        ],
                    }
                });
                let body = payload.to_string();
                let mut resp = Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(axum::body::Body::from(body))
                    .expect("static response builder is valid");
                resp.headers_mut()
                    .entry(HeaderName::from_static("x-error-type"))
                    .or_insert(HeaderValue::from_static(
                        "temperature_controlled_by_reasoning",
                    ));
                resp
            }
            LlmError::AgentsDisabled => (StatusCode::NOT_FOUND, "agents disabled").into_response(),
            LlmError::AgentNotFound(name) => {
                (StatusCode::NOT_FOUND, format!("agent `{name}` not found")).into_response()
            }
        }
    }
}

/// Detect a "requested model does not exist" upstream response and
/// pull the offending model name out of the body. Returns `None`
/// when the response is something else (a generic 5xx, a JSON
/// parse error, a model name that happens to contain the substring
/// "not found", …).
///
/// We support two shapes:
///
/// 1. Ollama (and most OpenAI-compatible forges that mirror the
///    Ollama error envelope):
/// ```json
/// {"error":{"message":"model 'llama3.1' not found","type":"not_found_error",...}}
/// ```
/// Matched by `type == "not_found_error"` AND a `model '…' not
/// found` substring inside the message — either alone is not
/// strict enough (the message substring could appear in a tool
/// prompt; `not_found_error` alone covers other 404s the upstream
/// emits, e.g. "model not loaded yet").
///
/// 2. OpenAI:
/// ```json
/// {"error":{"message":"The model `foo` does not exist.","type":"invalid_request_error","code":"model_not_found"}}
/// ```
/// Matched by `code == "model_not_found"`. Some OpenAI-compatible
/// forges flip the location of the code (`param` instead of
/// `code`) so we also accept `param == "model"` with a
/// "does not exist" / "not found" substring.
///
/// The function is pure (no I/O) so it can be unit-tested against
/// canned bodies.
pub fn detect_model_not_found(status: StatusCode, body: &str) -> Option<(String, Option<String>)> {
    if status != StatusCode::NOT_FOUND && status != StatusCode::BAD_REQUEST {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    let err = parsed.get("error")?;
    let message = err
        .get("message")
        .and_then(|v| v.as_str())
        .map(String::from);
    let kind = err.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let code = err.get("code").and_then(|v| v.as_str()).unwrap_or("");

    if kind == "not_found_error" {
        if let Some(name) = message
            .as_deref()
            .and_then(extract_single_quoted_model_name)
        {
            return Some((name, message));
        }
        // Some Ollama versions use double quotes.
        if let Some(name) = message
            .as_deref()
            .and_then(extract_double_quoted_model_name)
        {
            return Some((name, message));
        }
    }

    if code == "model_not_found" {
        let name = message
            .as_deref()
            .and_then(extract_single_quoted_model_name)
            .or_else(|| {
                message
                    .as_deref()
                    .and_then(extract_double_quoted_model_name)
            })
            .unwrap_or_default();
        return Some((name, message));
    }
    if err.get("param").and_then(|v| v.as_str()) == Some("model")
        && let Some(msg) = message.as_deref()
    {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("not found") || lower.contains("does not exist") {
            let name = extract_single_quoted_model_name(msg)
                .or_else(|| extract_double_quoted_model_name(msg))
                .unwrap_or_default();
            return Some((name, message));
        }
    }

    None
}

/// Detect a "the prompt does not fit the context window" upstream
/// rejection and pull the upstream's own message out of the body.
///
/// Only HTTP 400 is considered: a 5xx during a long prompt is not a
/// context problem, and every provider we speak to signals the
/// over-long prompt with 400. The returned message is truncated to
/// [`CONTEXT_MESSAGE_MAX_CHARS`] because some upstreams echo the whole
/// prompt back in `error.message` — see AGENTS.md §6.
///
/// Recognized shapes:
///
/// 1. OpenAI / LM Studio: `error.code == "context_length_exceeded"`,
///    or `error.type == "invalid_request_error"` whose message names
///    the maximum context length.
/// 2. Ollama / llama-server: a top-level `error` *string* naming the
///    context window (`"the input length exceeds the context length"`,
///    `"exceeds the available context size"`).
/// 3. Anthropic: `invalid_request_error` with "prompt is too long".
/// 4. Fallback: any 400 whose lowercased message contains one of
///    [`CONTEXT_HINTS`] — the wording drifts between releases, so the
///    keyword list is the durable part.
pub fn detect_context_exceeded(status: StatusCode, body: &str) -> Option<String> {
    if status != StatusCode::BAD_REQUEST {
        return None;
    }
    let parsed: Value = serde_json::from_str(body).ok()?;
    // Ollama historically sends `{"error":"<string>"}`; OpenAI-style
    // upstreams send `{"error":{"message":…,"type":…,"code":…}}`.
    let err = parsed.get("error")?;
    let (message, kind, code) = match err {
        Value::String(s) => (Some(s.as_str()), "", ""),
        Value::Object(_) => (
            err.get("message").and_then(|v| v.as_str()),
            err.get("type").and_then(|v| v.as_str()).unwrap_or(""),
            err.get("code").and_then(|v| v.as_str()).unwrap_or(""),
        ),
        _ => return None,
    };
    let message = message?;
    let lower = message.to_ascii_lowercase();

    let matched = code == "context_length_exceeded"
        || (kind == "invalid_request_error"
            && (lower.contains("maximum context length") || lower.contains("prompt is too long")))
        || CONTEXT_HINTS.iter().any(|h| lower.contains(h));
    if !matched {
        return None;
    }
    Some(truncate_chars(message, CONTEXT_MESSAGE_MAX_CHARS))
}

/// Detect a Mistral "temperature is controlled by reasoning_effort"
/// rejection (error code 3051) and pull the upstream message out of
/// the body. The proxy already prevents the error by dropping
/// `temperature` for locked models ([`crate::mistral`]); this
/// detector is the safety net for when a lock is missed — a stale
/// card, a gateway that declares another provider, a hand-crafted
/// body — so the chat UI can surface an actionable error instead of
/// a raw 400 (plan `1797532119304` §4.4).
///
/// Two envelope shapes are accepted, because Mistral-style upstreams
/// are not consistent about nesting:
///
/// 1. `{"error":{"message":…,"code":"3051"}}` (OpenAI-style nesting);
/// 2. `{"message":…,"code":"3051"}` (Mistral's top-level envelope).
///
/// Matched by `code == "3051"` (string or number) or, as the durable
/// fallback, a message naming `reasoning_effort` control — the
/// wording is the stable part across releases. Pure (no I/O) so it
/// can be unit-tested against canned bodies.
pub fn detect_temperature_locked(status: StatusCode, body: &str) -> Option<String> {
    if status != StatusCode::BAD_REQUEST {
        return None;
    }
    let parsed: Value = serde_json::from_str(body).ok()?;
    let err = parsed.get("error").unwrap_or(&parsed);
    let (message, code) = match err {
        Value::Object(_) => (
            err.get("message").and_then(|v| v.as_str()),
            err.get("code").and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            }),
        ),
        _ => return None,
    };
    let message = message?;
    let matched = code.as_deref() == Some("3051")
        || message
            .to_ascii_lowercase()
            .contains("controlled by reasoning_effort");
    if !matched {
        return None;
    }
    Some(truncate_chars(message, CONTEXT_MESSAGE_MAX_CHARS))
}

/// Upper bound on the upstream message we carry to the client. The
/// text is diagnostic, not data: a longer string is almost certainly
/// the upstream echoing the request back.
const CONTEXT_MESSAGE_MAX_CHARS: usize = 300;

/// Substrings that identify an over-long prompt. Kept lowercase; the
/// message is lowercased before matching.
const CONTEXT_HINTS: &[&str] = &[
    "context_length_exceeded",
    "exceeds context window",
    "exceeds the context length",
    "exceeds the available context",
    "maximum context length",
    "context window of",
    "prompt is too long",
    "too many tokens",
];

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

fn extract_single_quoted_model_name(s: &str) -> Option<String> {
    let start = s.find("model '")? + "model '".len();
    let rest = &s[start..];
    let end = rest.find('\'')?;
    let name = rest[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn extract_double_quoted_model_name(s: &str) -> Option<String> {
    let start = s.find("model \"")? + "model \"".len();
    let rest = &s[start..];
    let end = rest.find('"')?;
    let name = rest[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

#[cfg(test)]
mod tests_detect {
    use super::*;

    #[test]
    fn detects_ollama_not_found_error() {
        let body = r#"{"error":{"message":"model 'llama3.1' not found","type":"not_found_error","param":null,"code":null}}"#;
        let (name, msg) = detect_model_not_found(StatusCode::NOT_FOUND, body).unwrap();
        assert_eq!(name, "llama3.1");
        assert!(msg.unwrap().contains("llama3.1"));
    }

    #[test]
    fn detects_ollama_double_quoted_name() {
        let body =
            r#"{"error":{"message":"model \"qwen2.5:14b\" not found","type":"not_found_error"}}"#;
        let (name, _) = detect_model_not_found(StatusCode::NOT_FOUND, body).unwrap();
        assert_eq!(name, "qwen2.5:14b");
    }

    #[test]
    fn detects_openai_code_model_not_found() {
        let body = r#"{"error":{"message":"The model `foo` does not exist.","type":"invalid_request_error","code":"model_not_found"}}"#;
        let (name, _) = detect_model_not_found(StatusCode::NOT_FOUND, body).unwrap();
        // No single-quote present, so name defaults to ""; the chat
        // UI uses the upstream message in that case.
        assert_eq!(name, "");
    }

    #[test]
    fn detects_param_model_with_not_found_message() {
        let body = r#"{"error":{"message":"model 'gpt-x' not found","type":"invalid_request_error","param":"model"}}"#;
        let (name, _) = detect_model_not_found(StatusCode::BAD_REQUEST, body).unwrap();
        assert_eq!(name, "gpt-x");
    }

    #[test]
    fn ignores_unrelated_404() {
        let body = r#"{"error":{"message":"endpoint not found","type":"not_found_error"}}"#;
        assert!(detect_model_not_found(StatusCode::NOT_FOUND, body).is_none());
    }

    #[test]
    fn ignores_non_404_status() {
        let body = r#"{"error":{"message":"model 'foo' not found","type":"not_found_error"}}"#;
        assert!(detect_model_not_found(StatusCode::INTERNAL_SERVER_ERROR, body).is_none());
        assert!(detect_model_not_found(StatusCode::OK, body).is_none());
    }

    #[test]
    fn ignores_malformed_body() {
        assert!(detect_model_not_found(StatusCode::NOT_FOUND, "not json").is_none());
        assert!(detect_model_not_found(StatusCode::NOT_FOUND, "").is_none());
        assert!(detect_model_not_found(StatusCode::NOT_FOUND, "{}").is_none());
    }
}
/// as a UUID. Returns `None` for a missing header AND for a
/// malformed value (the chat-completions handler treats both as
/// "no session scoping"; the agent that needs a session id is
/// responsible for surfacing a clear error).
pub fn parse_chat_session_header(headers: &axum::http::HeaderMap) -> Option<uuid::Uuid> {
    let raw = headers.get(CHAT_SESSION_HEADER)?;
    let s = raw.to_str().ok()?.trim();
    uuid::Uuid::parse_str(s).ok()
}

#[cfg(test)]
mod tests_detect_context {
    use super::*;

    fn detect(body: &str) -> Option<String> {
        detect_context_exceeded(StatusCode::BAD_REQUEST, body)
    }

    #[test]
    fn detects_openai_context_length_exceeded_code() {
        let body = r#"{"error":{"message":"This model's maximum context length is 8192 tokens. However, your messages resulted in 9000 tokens.","type":"invalid_request_error","code":"context_length_exceeded"}}"#;
        let msg = detect(body).expect("must match");
        assert!(msg.contains("maximum context length"), "{msg}");
    }

    #[test]
    fn detects_lm_studio_invalid_request_wording() {
        let body = r#"{"error":{"message":"Trying to keep the first 4096 tokens when context overflows is not possible since the model's maximum context length is 1 tokens.","type":"invalid_request_error"}}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn detects_ollama_error_string() {
        let body = r#"{"error":"the input length exceeds the context length"}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn detects_llama_server_wording() {
        let body =
            r#"{"error":"the request exceeds the available context size, try increasing it"}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn detects_anthropic_prompt_too_long() {
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn detects_generic_too_many_tokens() {
        let body = r#"{"error":{"message":"Too many tokens in the request"}}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn rejects_model_not_found_400() {
        let body = r#"{"error":{"message":"The model `foo` does not exist.","type":"invalid_request_error","code":"model_not_found"}}"#;
        assert!(detect(body).is_none());
    }

    #[test]
    fn rejects_non_400_status() {
        let body = r#"{"error":{"message":"maximum context length exceeded"}}"#;
        assert!(detect_context_exceeded(StatusCode::INTERNAL_SERVER_ERROR, body).is_none());
        assert!(detect_context_exceeded(StatusCode::OK, body).is_none());
    }

    #[test]
    fn rejects_non_json_and_shapeless_bodies() {
        assert!(detect("upstream exploded").is_none());
        assert!(detect(r#"{"detail":"nope"}"#).is_none());
        assert!(detect(r#"{"error":{"message":"bad api key"}}"#).is_none());
    }

    #[test]
    fn truncates_long_upstream_messages() {
        let repeated = "context length ".repeat(200);
        let body = serde_json::json!({"error": {"message": format!("exceeds context window: {repeated}")}}).to_string();
        let msg = detect(&body).expect("must match");
        assert!(
            msg.chars().count() <= CONTEXT_MESSAGE_MAX_CHARS + 1,
            "message must be truncated, got {} chars",
            msg.chars().count()
        );
        assert!(msg.ends_with('…'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn parse_chat_session_header_returns_uuid_when_valid() {
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            CHAT_SESSION_HEADER,
            HeaderValue::from_static("01234567-89ab-cdef-0123-456789abcdef"),
        );
        let id = parse_chat_session_header(&h).expect("valid uuid must parse");
        assert_eq!(
            id,
            uuid::Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap()
        );
    }

    #[test]
    fn parse_chat_session_header_returns_none_for_missing_header() {
        let h = axum::http::HeaderMap::new();
        assert_eq!(parse_chat_session_header(&h), None);
    }

    #[test]
    fn parse_chat_session_header_returns_none_for_malformed_value() {
        // Garbage in the header must not crash the LLM proxy —
        // direct callers (curl, SDKs) that forget the header still
        // get a streaming response. The session-scoped agents
        // surface a clear tool error when the header is missing.
        let mut h = axum::http::HeaderMap::new();
        h.insert(CHAT_SESSION_HEADER, HeaderValue::from_static("not-a-uuid"));
        assert_eq!(parse_chat_session_header(&h), None);
    }
}

#[cfg(test)]
mod tests_detect_temperature_locked {
    use super::*;

    fn detect(body: &str) -> Option<String> {
        detect_temperature_locked(StatusCode::BAD_REQUEST, body)
    }

    #[test]
    fn detects_mistral_top_level_envelope() {
        let body = r#"{"object":"error","message":"temperature is controlled by reasoning_effort for this model; omit it or use 1.0","type":"invalid_request_error","code":"3051"}"#;
        let msg = detect(body).expect("must match");
        assert!(msg.contains("reasoning_effort"), "{msg}");
    }

    #[test]
    fn detects_nested_envelope_with_numeric_code() {
        let body = r#"{"error":{"message":"temperature is controlled by reasoning_effort for this model","code":3051}}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn detects_by_wording_without_code() {
        let body = r#"{"error":{"message":"Temperature is controlled by reasoning_effort for this model"}}"#;
        assert!(detect(body).is_some());
    }

    #[test]
    fn rejects_unrelated_400s() {
        assert!(
            detect(r#"{"error":{"message":"model 'x' not found","code":"model_not_found"}}"#)
                .is_none()
        );
        assert!(
            detect(r#"{"error":{"message":"maximum context length is 8192 tokens"}}"#).is_none()
        );
        assert!(detect("not json").is_none());
        assert!(detect(r#"{"error":"a plain string error"}"#).is_none());
    }

    #[test]
    fn rejects_non_400_statuses() {
        let body = r#"{"message":"temperature is controlled by reasoning_effort","code":"3051"}"#;
        assert!(detect_temperature_locked(StatusCode::NOT_FOUND, body).is_none());
        assert!(detect_temperature_locked(StatusCode::INTERNAL_SERVER_ERROR, body).is_none());
    }
}

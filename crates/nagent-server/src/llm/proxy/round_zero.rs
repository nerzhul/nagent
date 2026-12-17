//! Round 0 of the chat-completions proxy (P1-5 stage extraction).
//!
//! Opens the first upstream request eagerly — before the tool loop
//! takes over — so a non-2xx response surfaces as its original HTTP
//! status (the same way the non-streaming proxy did): the wire
//! translation (Anthropic vs OpenAI-shaped body), the upstream error
//! mapping (structured model-not-found with the `/v1/models`
//! fan-out, context-exceeded hints, raw upstream passthrough) and
//! the SSE stream wrap all live here. The tool loop then owns the
//! returned byte stream for every subsequent round.
//!
//! Moved verbatim out of the `chat_completions` handler in the P1-5
//! decomposition: no behaviour change.

use axum::http::StatusCode;
use serde_json::Value;
use tracing::warn;

use crate::config::LlmConfig;
use crate::llm::client::{LlmClient, LlmError};
use crate::llm::sse::UpstreamByteStream;

/// Open round 0 and return the (possibly translated) upstream byte
/// stream. `body` is the final wire body for the round (permission
/// intercept + rebuild + pre-send gate already applied); `fwd` carries
/// the forwarded request headers including the resolved provider's
/// auth header.
pub(super) async fn open_round_zero(
    llm: &LlmClient,
    cfg: &LlmConfig,
    model: &str,
    upstream_url: &str,
    fwd: &reqwest::header::HeaderMap,
    body: &Value,
) -> Result<UpstreamByteStream, LlmError> {
    // Open the upstream connection eagerly so non-2xx responses
    // surface as their original HTTP status (the same way the
    // non-streaming proxy did). The streaming loop then owns the
    // body. We must NOT call `.error_for_status()` because a 4xx/5xx
    // body is still a valid SSE stream we want to forward verbatim.
    // Round 0 is sent with `body_for_loop` — the permission intercept
    // above already stripped any decision sentinel and spliced in the
    // synthetic tool round, so the upstream never sees the raw
    // sentinel.
    // Anthropic speaks a different request schema — translate the
    // OpenAI-shaped body once here; the tool loop re-translates on
    // every round it opens itself (it carries the resolved config).
    let wire_body = match crate::llm::anthropic::wire_format(cfg) {
        crate::llm::anthropic::WireFormat::Anthropic => {
            crate::llm::anthropic::to_anthropic_body(body, cfg)
        }
        crate::llm::anthropic::WireFormat::OpenAi => body.clone(),
    };
    let first_upstream = llm
        .http
        .post(upstream_url)
        .headers(fwd.clone())
        .body(wire_body.to_string())
        .send()
        .await
        .map_err(|e| LlmError::BadRequest(format!("upstream connect failed: {e}")))?;
    if !first_upstream.status().is_success() {
        let upstream_status = first_upstream.status();
        let status =
            StatusCode::from_u16(upstream_status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let resp_text = first_upstream.text().await.unwrap_or_default();
        warn!(%status, "upstream chat completion failed");

        // Upstream rejected the request because the requested model
        // is unknown to it. Surface a structured, friendly error with
        // the upstream's model list so the chat UI can render a
        // picker instead of a wall of JSON. We also fan out a
        // follow-up `/v1/models` so the response includes the
        // available alternatives even when the upstream hides them
        // behind a 404. If that follow-up also fails (degraded
        // upstream), the response is still actionable — `available`
        // is `None` and the UI falls back to the raw message.
        if let Some((name, upstream_message)) =
            crate::llm::client::detect_model_not_found(status, &resp_text)
        {
            let models_url = crate::llm::provider::upstream_url(&cfg.base_url, "models");
            let available = match llm.http.get(&models_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<serde_json::Value>().await {
                        Ok(v) => v.get("data").and_then(|d| d.as_array()).map(|arr| {
                            arr.iter()
                                .filter_map(|m| {
                                    m.get("id").and_then(|id| id.as_str()).map(str::to_string)
                                })
                                .collect::<Vec<_>>()
                        }),
                        Err(_) => None,
                    }
                }
                _ => None,
            };
            return Err(LlmError::ModelNotFound {
                name,
                upstream_message,
                available,
            });
        }

        // The prompt does not fit the upstream window. Round 0 has no
        // history of our own to rewrite (the client sent it), so the
        // caller decides: we only turn the raw 400 into a structured
        // error carrying actionable hints.
        if let Some(upstream_message) =
            crate::llm::client::detect_context_exceeded(status, &resp_text)
        {
            return Err(LlmError::ContextLengthExceeded {
                upstream_message: Some(upstream_message),
            });
        }

        // Mistral 3051: the model locks its temperature to
        // reasoning_effort. The wire rules already drop `temperature`
        // for locked models; this is the safety net when a lock was
        // missed, surfaced as a structured error with hints (plan
        // `1797532119304` §4.4).
        if let Some(upstream_message) =
            crate::llm::client::detect_temperature_locked(status, &resp_text)
        {
            return Err(LlmError::TemperatureControlledByReasoning {
                upstream_message: Some(upstream_message),
            });
        }

        return Err(LlmError::Upstream {
            status,
            body: resp_text,
        });
    }
    let first_stream: crate::llm::sse::UpstreamByteStream =
        crate::llm::anthropic::wrap_stream(Box::pin(first_upstream.bytes_stream()), cfg, model);
    Ok(first_stream)
}

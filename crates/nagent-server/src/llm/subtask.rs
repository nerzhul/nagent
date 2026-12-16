//! Per-request subtask LLM runner (consolidated plan §3.5 X10 /
//! §2.1 H6 — the `task_spawn` agent's nested loop).
//!
//! [`UpstreamRunner`] implements
//! [`nagent_agents::agents::SubtaskLlmSource`] over the CALLER's
//! resolved upstream — the same provider, model and key as the parent
//! turn (the proxy resolves them per request, so the runner is built
//! per request and attached to the `UserContext` exactly like the
//! credential/memory sources). The nested loop is non-streaming: one
//! `stream: false` completion per round, mirroring the compaction
//! summarizer (`tool_loop::summarize_history`), which is the
//! established non-streaming precedent — including the Anthropic wire
//! translation.
//!
//! Known limitation (same as the summarizer): a non-streaming
//! Anthropic upstream replies in Anthropic's response shape, which
//! `choices[0].message` does not match — the nested round then fails
//! closed with a clear tool error instead of looping on a wrong parse.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::config::LlmConfig;
use crate::llm::provider::adapt_request_body;

/// Per-round wall clock for one nested completion. The nested loop
/// adds its own total wall-clock cap on top (in the agent); this is
/// the per-request bound so one stuck round cannot hold the turn.
const SUBTASK_ROUND_TIMEOUT: Duration = Duration::from_secs(120);

/// A [`SubtaskLlmSource`] bound to one resolved upstream. Built by
/// `chat_completions` after provider resolution; cheap to clone
/// (all fields are clones of already-`Arc`/shared state or small
/// strings).
pub struct UpstreamRunner {
    http: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    model: String,
    llm_cfg: Arc<LlmConfig>,
}

impl std::fmt::Debug for UpstreamRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamRunner")
            .field("url", &self.url)
            .field("model", &self.model)
            // `headers` and `llm_cfg` are deliberately NOT printed:
            // they carry the upstream auth / API key (AGENTS.md §6).
            .finish_non_exhaustive()
    }
}

impl UpstreamRunner {
    pub fn new(
        http: reqwest::Client,
        url: String,
        headers: reqwest::header::HeaderMap,
        model: String,
        llm_cfg: Arc<LlmConfig>,
    ) -> Self {
        Self {
            http,
            url,
            headers,
            model,
            llm_cfg,
        }
    }
}

#[async_trait]
impl nagent_agents::agents::SubtaskLlmSource for UpstreamRunner {
    async fn complete(
        &self,
        messages: &[Value],
        tools: &[Value],
    ) -> Result<Value, nagent_agents::AgentError> {
        let mut request = json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
        });
        if !tools.is_empty() {
            request["tools"] = json!(tools);
        }
        adapt_request_body(&mut request, &self.llm_cfg);
        let wire_body = match crate::llm::anthropic::wire_format(&self.llm_cfg) {
            crate::llm::anthropic::WireFormat::Anthropic => {
                crate::llm::anthropic::to_anthropic_body(&request, &self.llm_cfg)
            }
            crate::llm::anthropic::WireFormat::OpenAi => request,
        };
        let resp = self
            .http
            .post(&self.url)
            .headers(self.headers.clone())
            .body(wire_body.to_string())
            .timeout(SUBTASK_ROUND_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                nagent_agents::AgentError::AgentFailed(format!(
                    "subtask upstream request failed: {e}"
                ))
            })?;
        if !resp.status().is_success() {
            // Status only — the upstream error body can carry provider
            // details that have no business in a tool error the model
            // reads.
            return Err(nagent_agents::AgentError::AgentFailed(format!(
                "subtask upstream returned HTTP {}",
                resp.status()
            )));
        }
        let parsed: Value = resp.json().await.map_err(|e| {
            nagent_agents::AgentError::AgentFailed(format!(
                "subtask upstream returned invalid JSON: {e}"
            ))
        })?;
        parsed
            .pointer("/choices/0/message")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| {
                nagent_agents::AgentError::AgentFailed(
                    "subtask upstream returned no assistant message".into(),
                )
            })
    }
}

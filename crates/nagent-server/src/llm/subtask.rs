//! Per-request subtask LLM runner (the `task_spawn` agent's nested
//! loop).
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
use axum::http::HeaderMap;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_agents::agents::{SubtaskLlmResolver, SubtaskLlmSource, SubtaskRunner};

use crate::AppState;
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
    model: String,
    llm_cfg: Arc<LlmConfig>,
}

impl std::fmt::Debug for UpstreamRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamRunner")
            .field("model", &self.model)
            // `llm_cfg` is deliberately NOT printed: it carries the
            // upstream auth / API key (AGENTS.md §6).
            .finish_non_exhaustive()
    }
}

impl UpstreamRunner {
    pub fn new(http: reqwest::Client, model: String, llm_cfg: Arc<LlmConfig>) -> Self {
        Self {
            http,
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
        let resp = crate::llm::send::chat_request(&self.http, &self.llm_cfg, &request)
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

/// Which ladder tier supplied a subtask model candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateTier {
    ToolArgument,
    UserPreference,
    OperatorDefault,
}

/// Normalize a user-supplied model reference to a `provider/model`
/// full id (a bare id means the `internal` provider).
fn normalize_full_id(raw: &str) -> String {
    let (provider, model) = crate::llm::resolve::split_full_id(raw.trim());
    match provider {
        Some(p) => format!("{p}/{model}"),
        None => format!("{}/{model}", crate::llm::providers::INTERNAL_PROVIDER_ID),
    }
}

/// The selection ladder, pure: first non-empty candidate wins
/// (tool argument > per-user preference > operator default).
fn pick_candidate(
    hint: Option<&str>,
    pref: Option<&str>,
    operator: Option<&str>,
) -> Option<(String, CandidateTier)> {
    for (raw, tier) in [
        (hint, CandidateTier::ToolArgument),
        (pref, CandidateTier::UserPreference),
        (operator, CandidateTier::OperatorDefault),
    ] {
        if let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            return Some((normalize_full_id(raw), tier));
        }
    }
    None
}

/// The allowlist rail: every pattern is matched against the full id
/// with the shared glob semantics (`*` wildcard, prefix without `*`).
/// An empty allowlist means no rail.
fn allowlist_allows(allowlist: &[String], full_id: &str) -> bool {
    allowlist.is_empty()
        || allowlist
            .iter()
            .any(|p| crate::llm::provider::model_matches_pattern(full_id, p.trim()))
}

/// Server-side [`SubtaskLlmResolver`]: applies the selection ladder
/// (tool argument > per-user Settings preference > operator
/// `[llm].subtask_model` default > the parent turn's model) and the
/// `[llm].subtask_models_allowlist` rail on the two choice tiers —
/// the operator's own default is exempt. Resolution goes through
/// [`crate::llm::resolve::resolve_upstream`], so a user can only ever
/// pick models from their own catalog, with their own vault keys.
pub struct ServerSubtaskResolver {
    http: reqwest::Client,
    app: Arc<AppState>,
    user_id: Option<Uuid>,
    parent: Arc<dyn SubtaskLlmSource>,
    parent_model: String,
}

impl std::fmt::Debug for ServerSubtaskResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerSubtaskResolver")
            .field("user_id", &self.user_id)
            .field("parent_model", &self.parent_model)
            // `app` is deliberately NOT printed: its config carries
            // upstream auth / API keys (AGENTS.md §6).
            .finish_non_exhaustive()
    }
}

impl ServerSubtaskResolver {
    pub fn new(
        http: reqwest::Client,
        app: Arc<AppState>,
        user_id: Option<Uuid>,
        parent: Arc<dyn SubtaskLlmSource>,
        parent_model: String,
    ) -> Self {
        Self {
            http,
            app,
            user_id,
            parent,
            parent_model,
        }
    }

    /// The per-user Settings preference, best-effort: a store error
    /// logs and skips — a prefs read never fails the spawn.
    async fn user_pref(&self) -> Option<String> {
        let auth = self.app.auth.as_ref()?;
        let uid = self.user_id?;
        match auth.store.for_user(uid).preferences().get().await {
            Ok(prefs) => prefs.subtask_model,
            Err(e) => {
                tracing::warn!(error = %e, "subtask model pref read failed; skipping");
                None
            }
        }
    }
}

#[async_trait]
impl SubtaskLlmResolver for ServerSubtaskResolver {
    async fn resolve(
        &self,
        model_hint: Option<&str>,
    ) -> Result<SubtaskRunner, nagent_agents::AgentError> {
        let pref = self.user_pref().await;
        let operator = self.app.config.llm.subtask_model.as_deref();
        let Some((full_id, tier)) = pick_candidate(model_hint, pref.as_deref(), operator) else {
            return Ok(SubtaskRunner {
                source: Arc::clone(&self.parent),
                model: self.parent_model.clone(),
            });
        };
        let allowlist = &self.app.config.llm.subtask_models_allowlist;
        if tier != CandidateTier::OperatorDefault && !allowlist_allows(allowlist, &full_id) {
            let what = match tier {
                CandidateTier::ToolArgument => format!("model `{full_id}`"),
                CandidateTier::UserPreference => {
                    format!("your Settings subtask model `{full_id}`")
                }
                CandidateTier::OperatorDefault => {
                    unreachable!("the operator default is exempt from the allowlist")
                }
            };
            let rendered = allowlist
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(nagent_agents::AgentError::InvalidArguments(format!(
                "task_spawn: {what} is not in the instance subtask allowlist ({rendered})"
            )));
        }
        // Catalog validation gates the model-chosen tier only: the
        // preference was picked from the same catalog in Settings and
        // the operator default is operator-trusted. A failed catalog
        // fetch (None) skips the check rather than rejecting a valid
        // model because an upstream was unreachable.
        if tier == CandidateTier::ToolArgument
            && let Some(catalog) =
                crate::http::features::catalog_full_ids(&self.app, self.user_id).await
            && !catalog.is_empty()
            && !catalog.iter().any(|id| id == &full_id)
        {
            let valid = catalog
                .iter()
                .take(8)
                .map(|id| format!("`{id}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let more = if catalog.len() > 8 {
                format!(", … ({} total)", catalog.len())
            } else {
                String::new()
            };
            return Err(nagent_agents::AgentError::InvalidArguments(format!(
                "task_spawn: unknown model `{full_id}`; valid models: {valid}{more}"
            )));
        }
        let resolved = crate::llm::resolve::resolve_upstream(
            self.app.llm.as_ref(),
            self.app.auth.as_ref(),
            self.user_id,
            &HeaderMap::new(),
            Some(full_id.clone()),
        )
        .await
        .map_err(|e| {
            let what = match tier {
                CandidateTier::ToolArgument => "requested model",
                CandidateTier::UserPreference => "Settings subtask model",
                CandidateTier::OperatorDefault => "operator subtask model",
            };
            nagent_agents::AgentError::AgentFailed(format!(
                "task_spawn: cannot use {what} `{full_id}`: {e}"
            ))
        })?;
        let effective = format!("{}/{}", resolved.provider_id, resolved.model);
        let runner = UpstreamRunner::new(self.http.clone(), resolved.model, Arc::new(resolved.cfg));
        Ok(SubtaskRunner {
            source: Arc::new(runner),
            model: effective,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_bare_id_to_internal() {
        assert_eq!(normalize_full_id("qwen3:32b"), "internal/qwen3:32b");
        assert_eq!(normalize_full_id("perso/gpt-4o"), "perso/gpt-4o");
        assert_eq!(
            normalize_full_id("  internal/qwen3:32b "),
            "internal/qwen3:32b"
        );
    }

    #[test]
    fn ladder_prefers_hint_then_pref_then_operator() {
        let (id, tier) = pick_candidate(Some("a/x"), Some("b/y"), Some("c/z")).unwrap();
        assert_eq!((id.as_str(), tier), ("a/x", CandidateTier::ToolArgument));
        let (id, tier) = pick_candidate(None, Some("b/y"), Some("c/z")).unwrap();
        assert_eq!((id.as_str(), tier), ("b/y", CandidateTier::UserPreference));
        let (id, tier) = pick_candidate(None, None, Some("c/z")).unwrap();
        assert_eq!((id.as_str(), tier), ("c/z", CandidateTier::OperatorDefault));
        // Blank candidates fall through to the next tier.
        let (id, _) = pick_candidate(Some("  "), Some(""), Some("c/z")).unwrap();
        assert_eq!(id, "c/z");
        assert!(pick_candidate(None, None, None).is_none());
        // Bare ids normalize to the internal provider.
        let (id, _) = pick_candidate(Some("qwen3:32b"), None, None).unwrap();
        assert_eq!(id, "internal/qwen3:32b");
    }

    #[test]
    fn allowlist_globs_match_the_full_id() {
        let allow = vec!["internal/qwen*".to_string()];
        assert!(allowlist_allows(&allow, "internal/qwen3:32b"));
        assert!(!allowlist_allows(&allow, "perso/gpt-4o"));
        assert!(allowlist_allows(&[], "anything/goes"));
        // Prefix semantics without `*` (the shared gate semantics).
        let prefix = vec!["internal/qwen".to_string()];
        assert!(allowlist_allows(&prefix, "internal/qwen3:32b"));
        // Case-insensitive, like the reasoning-family gate.
        let upper = vec!["INTERNAL/QWEN*".to_string()];
        assert!(allowlist_allows(&upper, "internal/qwen3:32b"));
    }
}

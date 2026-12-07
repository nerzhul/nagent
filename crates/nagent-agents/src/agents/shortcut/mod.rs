//! Shortcut agent family (plan 1795597719369) — ten **read-only**
//! chat tools over the Shortcut REST API v3
//! (`https://api.app.shortcut.com/api/v3`) with the calling user's
//! API token:
//!
//! | Tool | Endpoint |
//! | --- | --- |
//! | `shortcut_me` | `GET /members` (member picked by mention name) |
//! | `shortcut_list_workflows` | `GET /workflows` |
//! | `shortcut_list_projects` | `GET /projects` |
//! | `shortcut_list_epics` | `GET /epics` |
//! | `shortcut_get_epic` | `GET /epics/{id}` |
//! | `shortcut_list_iterations` | `GET /iterations` |
//! | `shortcut_search_stories` | `GET /search/stories` |
//! | `shortcut_list_backlog` | `GET /search/stories` with the configured backlog query |
//! | `shortcut_get_story` | `GET /stories/{id}` (+ `/comments`) |
//! | `shortcut_list_labels` | `GET /labels` |
//!
//! All tools share one [`client::ShortcutClient`] shape (per-tool
//! instance built by the descriptor table, all draining the
//! shared `EgressPool::public()` client) and one short-lived
//! in-process cache keyed by `(user_id, tool, args)` — the
//! Shortcut quota is 200 req/min per token, so the
//! `cache_ttl_secs` default of 60 s keeps repeated questions
//! cheap.
//!
//! Write tools (create story / comment / move story) are
//! deliberately out of scope for v1; the descriptor table does
//! not register them, so the LLM tool loop returns "unknown
//! tool" if a model tries.
//!
//! ## Confirmation posture
//!
//! Every tool is read-only but still hits a third-party service
//! with the user's credentials, so every call requires the
//! inline approval card (strict per-call, plan 1791834996882 —
//! no same-turn re-call shortcut). The session-wide "Toujours
//! pour cette session" override is allowed for all of them
//! (the trait default).

pub mod client;
pub mod create_story;
pub mod get_epic;
pub mod get_story;
pub mod list_backlog;
pub mod list_epics;
pub mod list_iterations;
pub mod list_labels;
pub mod list_projects;
pub mod list_teams;
pub mod list_templates;
pub mod list_workflows;
pub mod me;
pub mod search_stories;

pub use client::ShortcutClient;

// The wire client and the JSON projections live in the
// `nagent-shortcut` crate so `nagent-server`'s pure-API dashboard
// endpoints share them without depending on the agent machinery.
// Re-exported here so the tool implementations keep their
// `super::…` import paths (`find_member` stays `pub` because the
// server-side setup probe used it before the extraction; it now
// calls `nagent_shortcut::find_member` directly).
pub use nagent_shortcut::find_member;
pub(crate) use nagent_shortcut::{
    find_team, label_names, mention_name_of, name_of_member, project_story, project_team,
    rank_open_epics,
};

use serde_json::Value;

use crate::ShortcutAgentConfig;
use crate::agents::{AgentError, ConfirmationDecision, UserContext};

/// Run one tool end-to-end: cache lookup → authenticated GET →
/// projection → JSON encode → cache store. `project` receives
/// the raw upstream JSON and the agent config and returns the
/// LLM-facing envelope.
pub(crate) async fn run<F>(
    client: &ShortcutClient,
    ctx: &UserContext,
    tool: &str,
    args: &Value,
    path: &str,
    query: Vec<(String, String)>,
    project: F,
) -> Result<String, AgentError>
where
    F: FnOnce(&Value, &ShortcutAgentConfig) -> Value,
{
    if let Some(cached) = client.cache_get(ctx.user_id(), tool, args) {
        tracing::debug!(agent = tool, user_id = %ctx.user_id(), "shortcut cache hit");
        return Ok(cached);
    }
    let raw = client.get(ctx, path, &query).await?;
    let out = project(&raw, &client.cfg);
    let encoded = serde_json::to_string(&out)
        .map_err(|e| AgentError::AgentFailed(format!("shortcut encode: {e}")))?;
    client.cache_put(ctx.user_id(), tool, args, encoded.clone());
    Ok(encoded)
}

/// Shared confirmation reason for every `shortcut_*` tool. The
/// reason names the tool so the approval card is specific.
pub(crate) fn confirm_reason(tool: &str) -> ConfirmationDecision {
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` reads the user's Shortcut (app.shortcut.com) workspace through the \
             Shortcut API with their API token. The user must explicitly confirm in chat \
             before this call runs. Wait for the user to click \"Autoriser\" in the chat \
             UI; the tool will execute on their next message and you will see its result \
             then.",
        ),
    }
}

/// Confirmation reason for write tools (`shortcut_create_story`).
/// Names the story being created so the approval card is specific.
pub(crate) fn confirm_reason_write(tool: &str, summary: &str) -> ConfirmationDecision {
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` WRITES to the user's Shortcut (app.shortcut.com) workspace through the \
             Shortcut API with their API token: {summary}. The user must explicitly confirm \
             in chat before this call runs. Wait for the user to click \"Autoriser\" (or \
             \"Toujours pour cette session\") in the chat UI; the tool will execute on their \
             next message and you will see its result then.",
        ),
    }
}

/// `UserContext::secret` maps a missing vault row to
/// `Err(CredentialsMissing)`; optional fields treat that as
/// "absent" rather than a hard error.
pub(crate) fn optional_secret(
    res: Result<Option<secrecy::SecretString>, AgentError>,
) -> Result<Option<secrecy::SecretString>, AgentError> {
    match res {
        Err(AgentError::CredentialsMissing { .. }) => Ok(None),
        other => other,
    }
}

/// Load + parse the per-user `story_templates` vault field (a JSON
/// array of `{name, story_type?, labels?, description_template?}`
/// objects). Empty / absent field yields an empty list; malformed
/// JSON is an `InvalidArguments` error (the raw value is never
/// included in the message).
pub(crate) async fn load_templates(ctx: &UserContext) -> Result<Vec<Value>, AgentError> {
    use secrecy::ExposeSecret;
    let Some(secret) = optional_secret(ctx.secret("shortcut", "story_templates").await)? else {
        return Ok(Vec::new());
    };
    let text = secret.expose_secret();
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(text).map_err(|e| {
        AgentError::InvalidArguments(format!(
            "the saved `story_templates` field is not valid JSON ({e}); fix it in \
             Settings → Integrations → Shortcut"
        ))
    })?;
    match parsed.as_array() {
        Some(arr) => Ok(arr.clone()),
        None => Err(AgentError::InvalidArguments(
            "the saved `story_templates` field must be a JSON array of template objects".into(),
        )),
    }
}

/// Load the per-user `language` vault field (the writing language
/// for stories / comments, picked in Settings → Integrations →
/// Shortcut). Returns `Some((value, label))` where `value` is the
/// canonical [`LANGUAGE_OPTIONS`] token (e.g. `"fr"`) and `label`
/// its human-readable label. Absent / blank / `"auto"` yields
/// `None` — the caller then matches the user's chat language. An
/// unknown value is an `InvalidArguments` error pointing at the
/// settings form (the raw value is never included in the message).
pub(crate) async fn load_language(
    ctx: &UserContext,
) -> Result<Option<(&'static str, &'static str)>, AgentError> {
    use secrecy::ExposeSecret;
    let Some(secret) = optional_secret(ctx.secret("shortcut", "language").await)? else {
        return Ok(None);
    };
    let text = secret.expose_secret();
    let v = text.trim().to_lowercase();
    if v.is_empty() || v == "auto" {
        return Ok(None);
    }
    match crate::LANGUAGE_OPTIONS.iter().find(|o| o.value == v) {
        Some(opt) => Ok(Some((opt.value, opt.label))),
        None => Err(AgentError::InvalidArguments(format!(
            "the saved `language` field is not one of {}; pick a language in \
             Settings → Integrations → Shortcut",
            crate::LANGUAGE_OPTIONS
                .iter()
                .map(|o| o.value)
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Look up one template by name (case-insensitive) in the parsed
/// `story_templates` array.
pub(crate) fn find_template<'a>(templates: &'a [Value], name: &str) -> Option<&'a Value> {
    let q = name.trim().to_lowercase();
    templates.iter().find(|t| {
        t.get("name")
            .and_then(|v| v.as_str())
            .is_some_and(|n| n.to_lowercase() == q)
    })
}

/// Cached GET helper for the intermediate lookups inside
/// `shortcut_create_story` (teams / members / epics). Uses a fixed
/// empty-args cache key under `tool` so repeated creations in one
/// session share the upstream response within `cache_ttl_secs`.
pub(crate) async fn cached_get(
    client: &ShortcutClient,
    ctx: &UserContext,
    tool: &str,
    path: &str,
) -> Result<Value, AgentError> {
    let args = serde_json::json!({});
    if let Some(cached) = client.cache_get(ctx.user_id(), tool, &args) {
        return serde_json::from_str(&cached)
            .map_err(|e| AgentError::AgentFailed(format!("shortcut cache decode: {e}")));
    }
    let raw = client.get(ctx, path, &[]).await?;
    let encoded = serde_json::to_string(&raw)
        .map_err(|e| AgentError::AgentFailed(format!("shortcut encode: {e}")))?;
    client.cache_put(ctx.user_id(), tool, &args, encoded);
    Ok(raw)
}

/// Cached `GET /groups` (legacy-alias fallback included) for the
/// group-list lookups inside `shortcut_create_story` and
/// `shortcut_list_teams`. Same cache discipline as [`cached_get`].
pub(crate) async fn cached_get_groups(
    client: &ShortcutClient,
    ctx: &UserContext,
    tool: &str,
) -> Result<Value, AgentError> {
    let args = serde_json::json!({});
    if let Some(cached) = client.cache_get(ctx.user_id(), tool, &args) {
        return serde_json::from_str(&cached)
            .map_err(|e| AgentError::AgentFailed(format!("shortcut cache decode: {e}")));
    }
    let raw = client.get_groups(ctx).await?;
    let encoded = serde_json::to_string(&raw)
        .map_err(|e| AgentError::AgentFailed(format!("shortcut encode: {e}")))?;
    client.cache_put(ctx.user_id(), tool, &args, encoded);
    Ok(raw)
}

/// Parse the `limit` argument: default `default`, clamped to
/// `[1, cfg.max_items]`.
pub(crate) fn parse_limit(args: &Value, cfg: &ShortcutAgentConfig, default: usize) -> usize {
    args.get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(default)
        .min(cfg.max_items)
        .max(1)
}

/// Parse an enum-ish string argument against an allow-list.
/// Returns `default` when absent; `InvalidArguments` when the
/// value is not one of `allowed`.
pub(crate) fn parse_enum(
    args: &Value,
    key: &str,
    allowed: &[&str],
    default: &str,
) -> Result<String, AgentError> {
    match args.get(key).and_then(|v| v.as_str()) {
        None => Ok(default.to_string()),
        Some(v) if allowed.contains(&v) => Ok(v.to_string()),
        Some(other) => Err(AgentError::InvalidArguments(format!(
            "`{key}` must be one of {}, got `{other}`",
            allowed.join(", ")
        ))),
    }
}

/// Parse a required positive-integer id argument (`story_id`,
/// `epic_id`). Shortcut entity ids are positive integers.
pub(crate) fn parse_id(args: &Value, key: &str) -> Result<u64, AgentError> {
    args.get(key)
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            AgentError::InvalidArguments(format!(
                "`{key}` is required and must be a positive integer (the numeric Shortcut id)"
            ))
        })
}

/// Parse a required non-empty string argument.
pub(crate) fn parse_required_str(args: &Value, key: &str) -> Result<String, AgentError> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            AgentError::InvalidArguments(format!(
                "`{key}` is required and must be a non-empty string"
            ))
        })
}

/// Truncate a JSON string field (description, comment text, …)
/// to `cap` bytes at a char boundary, appending a marker.
/// Returns the original value when it fits.
pub(crate) fn cap_text(value: &Value, cap: usize) -> Value {
    match value {
        Value::String(s) => Value::String(client::truncate(s, cap)),
        other => other.clone(),
    }
}

// `find_member`, `mention_name_of`, `name_of_member`,
// `label_names` and `project_story` are re-exported from
// `nagent_shortcut` at the top of this module — see the block
// right after `pub use client::ShortcutClient;`.

#[cfg(test)]
mod tests;

/// Loopback HTTP fixture + wire-level tests for the Shortcut
/// client: happy path, 404, 401, 429, body cap, search-query
/// passthrough, backlog default query, cache, and the AGENTS.md
/// §6 redaction rule (the token never appears in an error path).
#[cfg(test)]
mod loopback;

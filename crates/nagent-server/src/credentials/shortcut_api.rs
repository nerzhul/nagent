//! `GET /api/integrations/shortcut/stories` + `GET /api/integrations/shortcut/stories/:id`
//! — the **pure-API** backing endpoints for the "Stories" dashboard tab.
//!
//! Unlike the `shortcut_*` chat tools, these endpoints never go
//! through the LLM: the handler reads the caller's API token from
//! the per-user vault (decrypting the `shortcut.api_token` row),
//! and calls the Shortcut REST API through the shared
//! `nagent_shortcut::ShortcutClient` (the same wire client the
//! chat agents use, extracted into its own crate for exactly this
//! purpose).
//!
//! ## Endpoints
//!
//! - `GET /api/integrations/shortcut/stories?query=&limit=&include_done=`
//!   — `GET /search/stories` projected for the list view. The query
//!   is composed **server-side** and always scoped to the caller:
//!   `owner:<mention_name>` (from the saved `username`) unless the
//!   `query` text already pins an `owner:`, plus `!is:archived`
//!   always, plus `!is:done` unless `include_done=true`. With no
//!   saved `username`, the configured `[agents.shortcut].backlog_query`
//!   is the base. `limit` defaults to 30 and is clamped to
//!   `[1, max_items]`.
//! - `GET /api/integrations/shortcut/stories/:id` —
//!   `GET /stories/{id}` + `/comments`, with the **full**
//!   description (no LLM body cap) projected for the detail view.
//! - `GET /api/integrations/shortcut/teams` — `GET /groups`
//!   projected for the integrations UI's
//!   "Default group" dropdown (feeds the `default_team` vault field
//!   used as `group_id` by `shortcut_create_story`).
//! - `GET /api/integrations/shortcut/workflows` — `GET /workflows`
//!   projected as a workflow list + a flattened state list, for the
//!   integrations UI's "Default workflow" / "Default workflow state"
//!   dropdowns (feed the `default_workflow` / `default_workflow_state`
//!   vault fields used as `workflow_state_id` by
//!   `shortcut_create_story`).
//! - `GET /api/integrations/shortcut/defaults` — the caller's saved
//!   Shortcut defaults (`default_team`, `default_workflow(_state)`,
//!   `username` → owner member, `language`, `story_templates`)
//!   resolved into one JSON document with id + human-readable name
//!   per field. Feeds the PR dashboard "Stories" button, which embeds
//!   the resolved values in the chat prompt so the story-creation
//!   tool receives them even on the MCP path (plan
//!   1796166350675). Answers `configured: false` when no token is
//!   saved. Never returns a credential (AGENTS.md §6).
//!
//! ## Hardening
//!
//! - Same egress SSRF pre-flight + `[agents.shortcut].allowlist`
//!   as the chat agents (enforced inside `ShortcutClient::get`).
//! - The token never lands in an audit row, a log line, or an
//!   error response (AGENTS.md §6): `ShortcutError` variants carry
//!   only upstream statuses / bodies, and the audit rows use the
//!   `shortcut_api_*` kind prefix.
//! - One `auth_events` row per call (kind `shortcut_api_list_*`
//!   / `shortcut_api_story_*`), same plumbing as the probes.
//! - Both endpoints are GET (read-only), so no CSRF token is
//!   required; they sit behind `RequireAuth` like every
//!   `/api/integrations*` route.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use nagent_db::NewAuthEvent;
use nagent_shortcut::{ShortcutAuth, ShortcutClient, ShortcutError};
use secrecy::{ExposeSecret, SecretString};

use crate::auth::error::AuthError;
use crate::auth::AuthUser;
use crate::credentials::crypto::decrypt_row;
use crate::credentials::key::CredentialsKey;
use crate::probe::ProbeOutcome;

/// Per-route state. The `ShortcutClient` is built once at router
/// construction so the reqwest connection pool stays warm across
/// dashboard polls.
#[derive(Clone)]
pub struct ShortcutApiState {
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub client: ShortcutClient,
}

impl std::fmt::Debug for ShortcutApiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShortcutApiState")
            .field("store", &self.store)
            .field("key", &"<redacted>")
            .field("client", &self.client)
            .finish()
    }
}

/// Query string for the story list.
#[derive(Debug, Deserialize)]
pub struct ListStoriesQuery {
    /// Free-form Shortcut search text from the dashboard's search
    /// box. It is ALWAYS scoped to the caller (`owner:<mention_name>`
    /// is prepended unless the text already pins an `owner:`), so a
    /// generic filter like `is:started` can never list other people's
    /// stories.
    #[serde(default)]
    pub query: String,
    /// Page size; default 30, clamped to `[1, max_items]`.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Include done (closed) stories. Default false — the dashboard
    /// lists open stories only unless the user explicitly ticks the
    /// "Include done" checkbox. Archived stories are always excluded.
    #[serde(default)]
    pub include_done: Option<bool>,
}

#[derive(Debug, serde::Serialize)]
struct ApiErrorBody {
    error: String,
}

fn error_response(status: StatusCode, message: String) -> Response {
    (status, Json(ApiErrorBody { error: message })).into_response()
}

/// One `auth_events` row per dashboard call. Kind prefix
/// `shortcut_api` (distinct from `shortcut_probe`) so operators
/// can tell setup probes from dashboard reads; the `{call}_{outcome}`
/// shape mirrors the probe schema. Never carries the token.
fn write_api_audit(store: &nagent_db::Db, user_id: Uuid, call: &str, outcome: ProbeOutcome) {
    store.admin().events.record(NewAuthEvent {
        user_id: Some(user_id),
        kind: format!("shortcut_api_{call}_{}", outcome.as_str()),
        provider: "shortcut".to_string(),
        target_service: Some("shortcut".to_string()),
        ip: None,
        user_agent: None,
    });
}

/// Read + decrypt one vault row of the `shortcut` service.
/// The plaintext only lives in the returned `SecretString` — never
/// in an error path (AGENTS.md §6).
// `Response` is axum's error carrier and is large by design; boxing would
// ripple through every handler's `Ok(resp)` arm for no runtime gain on a
// cold error path.
#[allow(clippy::result_large_err)]
async fn vault_field(
    state: &ShortcutApiState,
    user_id: Uuid,
    field: &str,
) -> Result<Option<SecretString>, Response> {
    let row = state
        .store
        .for_user(user_id)
        .credentials()
        .fetch("shortcut", field)
        .await
        .map_err(|e| {
            tracing::warn!(user = %user_id, field, error = %e, "shortcut api: vault read failed");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read the Shortcut credentials from the vault".into(),
            )
        })?;
    let Some(row) = row else {
        return Ok(None);
    };
    let plaintext = decrypt_row(&state.key, &row).map_err(|e| {
        tracing::warn!(user = %user_id, field, error = %e, "shortcut api: vault decrypt failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "failed to decrypt the Shortcut `{field}` field (the credentials key may have \
                 been rotated); reconnect the integration in Settings → Integrations"
            ),
        )
    })?;
    Ok(Some(plaintext))
}

/// Resolve the caller's credential: the OAuth `access_token` when
/// the user connected via "Connect with Shortcut" (sent as
/// `Authorization: Bearer …`), else the classic `api_token` (sent
/// as `Shortcut-Token: …`). Server-side there is no refresh — a 401
/// on the dashboard just surfaces the reconnect hint; the refresh
/// itself is the chat agents' job (they own the `SecretSink`).
// `Response` is axum's error carrier and is large by design; boxing would
// ripple through every handler's `Ok(resp)` arm for no runtime gain on a
// cold error path.
#[allow(clippy::result_large_err)]
async fn vault_auth(state: &ShortcutApiState, user_id: Uuid) -> Result<ShortcutAuth, Response> {
    if let Some(access) = vault_field(state, user_id, "access_token").await? {
        if !access.expose_secret().trim().is_empty() {
            return Ok(ShortcutAuth::Bearer(access));
        }
    }
    let api_token = vault_field(state, user_id, "api_token")
        .await?
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "the Shortcut integration is not configured; use \"Connect with Shortcut\" or \
                 save an API token in Settings → Integrations → Shortcut first"
                    .into(),
            )
        })?;
    Ok(ShortcutAuth::ApiToken(api_token))
}

/// Read the saved `shortcut.username` (mention name) — used to
/// ground the default `owner:` query. Empty when not saved.
async fn vault_username(state: &ShortcutApiState, user_id: Uuid) -> String {
    vault_field(state, user_id, "username")
        .await
        .ok()
        .flatten()
        .map(|s| s.expose_secret().to_string())
        .unwrap_or_default()
}

/// Best-effort read of one decrypted `shortcut` vault field as a
/// plain string. Any failure (missing row, vault error, decrypt
/// error) degrades to `None` with a log line — the `defaults`
/// endpoint is a convenience for prompt composition, so one bad
/// field must never fail the whole call. Never logs the value.
async fn vault_field_opt(state: &ShortcutApiState, user_id: Uuid, field: &str) -> Option<String> {
    vault_field(state, user_id, field)
        .await
        .ok()
        .flatten()
        .map(|s| s.expose_secret().to_string())
}

/// Like [`vault_auth`] but `Ok(None)` when no credential is saved —
/// the `defaults` endpoint answers `configured: false` instead of a
/// 400 so the PR dashboard's "Stories" button can degrade gracefully.
/// The error is boxed because this helper has a single caller with one
/// `Err` arm, so the indirection buys the `result_large_err` lint
/// exemption its two neighbours still need.
async fn vault_auth_optional(
    state: &ShortcutApiState,
    user_id: Uuid,
) -> Result<Option<ShortcutAuth>, Box<Response>> {
    if let Some(access) = vault_field(state, user_id, "access_token")
        .await
        .map_err(Box::new)?
    {
        if !access.expose_secret().trim().is_empty() {
            return Ok(Some(ShortcutAuth::Bearer(access)));
        }
    }
    match vault_field(state, user_id, "api_token")
        .await
        .map_err(Box::new)?
    {
        Some(t) if !t.expose_secret().trim().is_empty() => Ok(Some(ShortcutAuth::ApiToken(t))),
        _ => Ok(None),
    }
}

/// Cache tool names for the raw `GET /members` / `GET /workflows`
/// payloads the `defaults` endpoint resolves against.
const DEFAULTS_MEMBERS_CACHE_TOOL: &str = "api_defaults_members";
const DEFAULTS_WORKFLOWS_CACHE_TOOL: &str = "api_defaults_workflows";

/// Fetch a raw API list through the client's per-user cache.
async fn cached_raw_get(
    client: &ShortcutClient,
    auth: &ShortcutAuth,
    user_id: Uuid,
    tool: &str,
    path: &str,
) -> Result<Value, ShortcutError> {
    let args = serde_json::json!({});
    if let Some(cached) = client.cache_get(user_id, tool, &args) {
        return serde_json::from_str(&cached)
            .map_err(|e| ShortcutError::Transport(format!("shortcut cache decode: {e}")));
    }
    let raw = client.get(auth, path, &[]).await?;
    if let Ok(encoded) = serde_json::to_string(&raw) {
        client.cache_put(user_id, tool, &args, encoded);
    }
    Ok(raw)
}

/// `GET /api/integrations/shortcut/defaults` — resolve the caller's
/// saved Shortcut defaults (the same vault fields
/// `shortcut_create_story` applies server-side) into one JSON
/// document the UI embeds in the "Stories" button's chat prompt:
///
/// ```json
/// {"data": {"configured": true,
///   "group":          {"id": "<team-uuid>", "name": "…"} | null,
///   "workflow":       {"id": 1, "name": "…"} | null,
///   "workflow_state": {"id": 500000002, "name": "…", "category": "…"} | null,
///   "owner":          {"id": "<member-uuid>", "mention_name": "…", "name": "…"} | null,
///   "language": "fr" | null,
///   "templates": […] ,
///   "warnings": ["…"]}}
/// ```
///
/// Both the machine id and the human-readable name are returned for
/// group / state / owner so the prompt and the approval card read
/// nicely. When the integration has no token, the endpoint answers
/// `200 {"data": {"configured": false, …}}` instead of an error.
/// Only non-secret fields are returned — never a token (AGENTS.md
/// §6). Resolution is best-effort: a malformed vault field or a
/// failed `/members` / `/workflows` call degrades that one field to
/// `null` (plus a `warnings` entry) instead of failing the call,
/// except a 401 which surfaces as usual. Pure API, never the LLM.
/// Audit kind: `shortcut_api_defaults_<outcome>`.
pub async fn defaults(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("defaults", user.id);
    let auth = match vault_auth_optional(&state, user.id).await {
        Ok(a) => a,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "defaults", ProbeOutcome::BadRequest);
            return Ok(*resp);
        }
    };
    let Some(auth) = auth else {
        // No credential saved: not an error for the button flow.
        write_api_audit(&state.store, user.id, "defaults", ProbeOutcome::Ok);
        return Ok(Json(serde_json::json!({
            "data": {
                "configured": false,
                "group": Value::Null,
                "workflow": Value::Null,
                "workflow_state": Value::Null,
                "owner": Value::Null,
                "language": Value::Null,
                "templates": [],
                "warnings": ["the Shortcut integration is not configured"],
            }
        }))
        .into_response());
    };

    let mut warnings: Vec<String> = Vec::new();

    // group ← saved default_team ({"id","name"}).
    let group = match vault_field_opt(&state, user.id, "default_team").await {
        Some(text) => match nagent_shortcut::parse_default_team(&text) {
            Ok(Some(t)) => serde_json::json!({ "id": t.id, "name": t.name }),
            Ok(None) => Value::Null,
            Err(e) => {
                warnings.push(e);
                Value::Null
            }
        },
        None => Value::Null,
    };

    // workflow ← saved default_workflow ({"id","name"}).
    let workflow = match vault_field_opt(&state, user.id, "default_workflow").await {
        Some(text) => match nagent_shortcut::parse_default_workflow(&text) {
            Ok(Some(w)) => serde_json::json!({ "id": w.id, "name": w.name }),
            Ok(None) => Value::Null,
            Err(e) => {
                warnings.push(e);
                Value::Null
            }
        },
        None => Value::Null,
    };

    // workflow_state ← saved default_workflow_state, else the first
    // `unstarted` state (by position) of the saved default_workflow.
    let mut workflow_state = match vault_field_opt(&state, user.id, "default_workflow_state").await
    {
        Some(text) => match nagent_shortcut::parse_default_workflow_state(&text) {
            Ok(Some(s)) => {
                serde_json::json!({ "id": s.id, "name": s.name, "category": s.category })
            }
            Ok(None) => Value::Null,
            Err(e) => {
                warnings.push(e);
                Value::Null
            }
        },
        None => Value::Null,
    };
    if workflow_state.is_null() {
        if let Some(wf) = workflow
            .as_object()
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_u64())
        {
            match cached_raw_get(
                &state.client,
                &auth,
                user.id,
                DEFAULTS_WORKFLOWS_CACHE_TOOL,
                "/workflows",
            )
            .await
            {
                Ok(raw) => {
                    if let Some(s) = nagent_shortcut::first_unstarted_state(&raw, wf) {
                        workflow_state = serde_json::json!({
                            "id": s.id, "name": s.name, "category": s.category,
                        });
                    }
                }
                Err(ShortcutError::Unauthorized(msg)) => {
                    write_api_audit(
                        &state.store,
                        user.id,
                        "defaults",
                        ProbeOutcome::AuthRejected,
                    );
                    return Ok(map_shortcut_error(ShortcutError::Unauthorized(msg)));
                }
                Err(e) => {
                    tracing::warn!(user = %user.id, error = %e, "shortcut defaults: /workflows fetch failed; workflow_state left null");
                    warnings.push("could not fetch /workflows to derive the default state".into());
                }
            }
        }
    }

    // owner ← saved username matched against GET /members.
    let mut owner = Value::Null;
    if let Some(username) = vault_field_opt(&state, user.id, "username").await {
        if !username.trim().is_empty() {
            match cached_raw_get(
                &state.client,
                &auth,
                user.id,
                DEFAULTS_MEMBERS_CACHE_TOOL,
                "/members",
            )
            .await
            {
                Ok(raw) => {
                    if let Some(o) = nagent_shortcut::resolve_owner(&raw, &username) {
                        owner = serde_json::json!({
                            "id": o.id, "mention_name": o.mention_name, "name": o.name,
                        });
                    } else {
                        warnings.push(format!(
                            "no Shortcut member matches the saved `username` `{username}`"
                        ));
                    }
                }
                Err(ShortcutError::Unauthorized(msg)) => {
                    write_api_audit(
                        &state.store,
                        user.id,
                        "defaults",
                        ProbeOutcome::AuthRejected,
                    );
                    return Ok(map_shortcut_error(ShortcutError::Unauthorized(msg)));
                }
                Err(e) => {
                    tracing::warn!(user = %user.id, error = %e, "shortcut defaults: /members fetch failed; owner left null");
                    warnings.push("could not fetch /members to resolve the owner".into());
                }
            }
        }
    }

    // language ← saved language field (null when unset or "auto").
    let language = match vault_field_opt(&state, user.id, "language").await {
        Some(text) if !text.trim().is_empty() && text.trim() != "auto" => {
            Value::String(text.trim().to_string())
        }
        _ => Value::Null,
    };

    // templates ← saved story_templates (JSON array).
    let templates = match vault_field_opt(&state, user.id, "story_templates").await {
        Some(text) => match nagent_shortcut::parse_templates(&text) {
            Ok(arr) => Value::Array(arr),
            Err(e) => {
                warnings.push(e);
                Value::Array(Vec::new())
            }
        },
        None => Value::Array(Vec::new()),
    };

    write_api_audit(&state.store, user.id, "defaults", ProbeOutcome::Ok);
    Ok(Json(serde_json::json!({
        "data": {
            "configured": true,
            "group": group,
            "workflow": workflow,
            "workflow_state": workflow_state,
            "owner": owner,
            "language": language,
            "templates": templates,
            "warnings": warnings,
        }
    }))
    .into_response())
}

/// Map a wire-client error onto an HTTP response. The messages
/// never contain the token — `ShortcutError` variants only carry
/// upstream statuses / (truncated) reply bodies.
fn map_shortcut_error(e: ShortcutError) -> Response {
    match e {
        ShortcutError::Unauthorized(msg) => error_response(StatusCode::UNAUTHORIZED, msg),
        ShortcutError::RateLimited { hint } => error_response(StatusCode::TOO_MANY_REQUESTS, hint),
        ShortcutError::Upstream { status, body } => {
            if status == 404 {
                error_response(StatusCode::NOT_FOUND, format!("story not found: {body}"))
            } else {
                error_response(
                    StatusCode::BAD_GATEWAY,
                    format!("Shortcut returned HTTP {status}: {body}"),
                )
            }
        }
        ShortcutError::SandboxDenied(msg) => error_response(StatusCode::FORBIDDEN, msg),
        ShortcutError::InvalidArguments(msg) => error_response(StatusCode::BAD_REQUEST, msg),
        ShortcutError::ResponseExceeded { budget } => error_response(
            StatusCode::BAD_GATEWAY,
            format!("Shortcut response exceeded the {budget}-byte budget"),
        ),
        ShortcutError::Transport(msg) => error_response(StatusCode::BAD_GATEWAY, msg),
    }
}

/// `GET /api/integrations/shortcut/stories?query=&limit=`
pub async fn list_stories(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Query(q): Query<ListStoriesQuery>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("stories_list", user.id);
    let auth = match vault_auth(&state, user.id).await {
        Ok(t) => t,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "list", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    // Compose the final search query server-side so the dashboard can
    // never list other people's stories:
    // - `owner:<saved mention_name>` is always added unless the user
    //   text already pins an `owner:` (power-user escape hatch);
    // - `!is:archived` is always applied;
    // - `!is:done` is applied unless `include_done=true` (the "Include
    //   done" checkbox in the UI);
    // - the user's free-text filter is appended verbatim (ANDed).
    // With no saved username at all, fall back to the configured
    // backlog query as the base.
    let user_query = q.query.trim();
    let username = vault_username(&state, user.id).await;
    let include_done = q.include_done.unwrap_or(false);
    let mut parts: Vec<String> = Vec::new();
    if !username.is_empty() && !user_query.contains("owner:") {
        parts.push(format!("owner:{username}"));
    } else if username.is_empty() {
        parts.push(state.client.cfg.backlog_query.clone());
    }
    parts.push("!is:archived".to_string());
    if !include_done {
        parts.push("!is:done".to_string());
    }
    if !user_query.is_empty() {
        parts.push(user_query.to_string());
    }
    let query = parts.join(" ");
    let limit = q.limit.unwrap_or(30);
    match nagent_shortcut::list_stories(&state.client, &auth, user.id, &query, limit).await {
        Ok(data) => {
            write_api_audit(&state.store, user.id, "list", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": data })).into_response())
        }
        Err(e) => {
            let outcome = match &e {
                ShortcutError::Unauthorized(_) => ProbeOutcome::AuthRejected,
                ShortcutError::RateLimited { .. } => ProbeOutcome::UpstreamError,
                ShortcutError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
                _ => ProbeOutcome::UpstreamError,
            };
            write_api_audit(&state.store, user.id, "list", outcome);
            Ok(map_shortcut_error(e))
        }
    }
}

/// `GET /api/integrations/shortcut/me` — resolve the vault token's
/// member (`GET /members`, matched by the saved `username`) and
/// return the display identity `{id, name, mention_name}`. Lets the
/// integrations UI show "Connected as @jane" and pre-fill the
/// mention-name field when the service is already configured — the
/// token itself is never echoed (AGENTS.md §6); the mention name is
/// the same non-secret the setup probe already returns. Pure API,
/// never the LLM.
pub async fn whoami(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let auth = match vault_auth(&state, user.id).await {
        Ok(t) => t,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "me", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    let username = vault_username(&state, user.id).await;
    let result = async {
        let raw = state.client.get(&auth, "/members", &[]).await?;
        let handle = if username.is_empty() {
            None
        } else {
            Some(username.as_str())
        };
        let member =
            nagent_shortcut::find_member(&raw, handle).ok_or_else(|| ShortcutError::Upstream {
                status: 404,
                body: "no member matches the saved mention name".into(),
            })?;
        Ok::<_, ShortcutError>(serde_json::json!({
            "id": member.get("id"),
            "name": nagent_shortcut::name_of_member(member),
            "mention_name": nagent_shortcut::mention_name_of(member),
        }))
    }
    .await;
    match result {
        Ok(data) => {
            write_api_audit(&state.store, user.id, "me", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": data })).into_response())
        }
        Err(e) => {
            let outcome = match &e {
                ShortcutError::Unauthorized(_) => ProbeOutcome::AuthRejected,
                ShortcutError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
                _ => ProbeOutcome::UpstreamError,
            };
            write_api_audit(&state.store, user.id, "me", outcome);
            Ok(map_shortcut_error(e))
        }
    }
}

/// `GET /api/integrations/shortcut/teams` — list the workspace's
/// Shortcut groups (`GET /groups`) using
/// the caller's vault token. Backs the "Default group" dropdown in the
/// integrations form: the chosen group's UUID is saved into the
/// `default_team` vault field and later sent as `group_id` by
/// `shortcut_create_story`. Pure API, never the LLM. Audit kind:
/// `shortcut_api_teams_<outcome>`.
pub async fn list_teams(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let auth = match vault_auth(&state, user.id).await {
        Ok(t) => t,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "teams", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    match nagent_shortcut::list_teams(&state.client, &auth, user.id).await {
        Ok(data) => {
            write_api_audit(&state.store, user.id, "teams", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": data })).into_response())
        }
        Err(e) => {
            let outcome = match &e {
                ShortcutError::Unauthorized(_) => ProbeOutcome::AuthRejected,
                ShortcutError::RateLimited { .. } => ProbeOutcome::UpstreamError,
                ShortcutError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
                _ => ProbeOutcome::UpstreamError,
            };
            write_api_audit(&state.store, user.id, "teams", outcome);
            Ok(map_shortcut_error(e))
        }
    }
}

/// `GET /api/integrations/shortcut/workflows` — the workspace's
/// workflows (`GET /workflows`) using the caller's vault token,
/// projected as both a workflow list and a flattened state list.
/// Backs the "Default workflow" and "Default workflow state"
/// dropdowns in the integrations form: the chosen workflow goes into
/// the `default_workflow` vault field and the chosen state's numeric
/// id into `default_workflow_state`, later sent as
/// `workflow_state_id` by `shortcut_create_story` when the chat
/// request does not name one. Pure API, never the LLM. Audit kind:
/// `shortcut_api_workflows_<outcome>`.
pub async fn list_workflows(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let auth = match vault_auth(&state, user.id).await {
        Ok(t) => t,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "workflows", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    match nagent_shortcut::list_workflows(&state.client, &auth, user.id).await {
        Ok(data) => {
            write_api_audit(&state.store, user.id, "workflows", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": data })).into_response())
        }
        Err(e) => {
            let outcome = match &e {
                ShortcutError::Unauthorized(_) => ProbeOutcome::AuthRejected,
                ShortcutError::RateLimited { .. } => ProbeOutcome::UpstreamError,
                ShortcutError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
                _ => ProbeOutcome::UpstreamError,
            };
            write_api_audit(&state.store, user.id, "workflows", outcome);
            Ok(map_shortcut_error(e))
        }
    }
}

/// `GET /api/integrations/shortcut/stories/:id`
pub async fn get_story(
    State(state): State<ShortcutApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Path(story_id): Path<u64>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("story_detail", user.id);
    let auth = match vault_auth(&state, user.id).await {
        Ok(t) => t,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "story", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    match nagent_shortcut::get_story_detail(&state.client, &auth, user.id, story_id).await {
        Ok(data) => {
            write_api_audit(&state.store, user.id, "story", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": data })).into_response())
        }
        Err(e) => {
            let outcome = match &e {
                ShortcutError::Unauthorized(_) => ProbeOutcome::AuthRejected,
                ShortcutError::InvalidArguments(_) => ProbeOutcome::BadRequest,
                ShortcutError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
                _ => ProbeOutcome::UpstreamError,
            };
            write_api_audit(&state.store, user.id, "story", outcome);
            Ok(map_shortcut_error(e))
        }
    }
}

/// Build the Shortcut dashboard router subtree. Feature-gated on
/// `shortcut-api` at the call site, mounted inside the
/// auth-protected subtree next to the setup probe.
pub fn build_shortcut_api_router(
    state: Arc<crate::AppState>,
) -> axum::Router<Arc<crate::AppState>> {
    // Same guard as `build_protected_credentials_router`: with no
    // auth / credential resolver (e.g. test apps that mount the full
    // router without wiring credentials) there is no vault to read
    // from, so mount nothing instead of panicking on the key lookup.
    let Some(auth) = state.auth.as_ref() else {
        return axum::Router::new();
    };
    if auth.credential_resolver.is_none() {
        return axum::Router::new();
    }
    let store = auth.store.clone();
    let cfg: nagent_shortcut::ShortcutConfig = state.config.agents.shortcut.clone().into();
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .expect("shortcut api client must build");
    let api_state = ShortcutApiState {
        store,
        key: state.credential_encryption_key(),
        client: ShortcutClient::new(cfg, http),
    };
    axum::Router::new()
        .route("/api/integrations/shortcut/me", axum::routing::get(whoami))
        .route(
            "/api/integrations/shortcut/defaults",
            axum::routing::get(defaults),
        )
        .route(
            "/api/integrations/shortcut/teams",
            axum::routing::get(list_teams),
        )
        .route(
            "/api/integrations/shortcut/workflows",
            axum::routing::get(list_workflows),
        )
        .route(
            "/api/integrations/shortcut/stories",
            axum::routing::get(list_stories),
        )
        .route(
            "/api/integrations/shortcut/stories/:id",
            axum::routing::get(get_story),
        )
        .with_state(api_state)
}

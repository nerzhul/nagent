//! Webhook binding CRUD (plan 1797490828000, P1-4 consolidated §2.6
//! item 1, migration 0046).
//!
//! A binding maps one inbound delivery shape `(source, repo, event)` to
//! ONE task — the task the drain launches when a matching
//! `webhook_events` row is claimed. Same validation posture as the
//! scheduler: the task must belong to the caller, its blueprint graph
//! must be runnable headless ([`validate_headless_graph`]), and `repo`
//! must be the `*` wildcard or a repo in the caller's own
//! `github.dashboard_repos` vault field (the same attribution list the
//! receiver uses — a binding can never target a repo that cannot be
//! attributed to the caller).
//!
//! Mounted on the auth-protected subtree next to the scheduler routes,
//! only when the drain state exists (`[webhooks].drain_enabled` +
//! blueprints on). Mutating handlers re-check CSRF.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_db::{NewWebhookBinding, WebhookBindingRow};
use secrecy::ExposeSecret;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::blueprints::routes::record_audit;
use crate::credentials::read_decrypted_field;
use crate::scheduler::routes::validate_headless_graph;
use crate::webhooks::drain::DrainState;

const MAX_REPO_LEN: usize = 256;
const MAX_EVENT_LEN: usize = 64;

fn drain_state(state: &Arc<AppState>) -> Result<&DrainState, AuthError> {
    state
        .webhook_drain
        .as_ref()
        .ok_or_else(|| AuthError::Internal("webhook drain subsystem disabled".into()))
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/webhook-bindings mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn binding_to_json(b: &WebhookBindingRow, task_name: Option<&str>) -> Value {
    json!({
        "id": b.id.to_string(),
        "source": b.source,
        "repo": b.repo,
        "event": b.event,
        "task_id": b.task_id.to_string(),
        "task": task_name,
        "enabled": b.enabled,
        "created_at": b.created_at.to_rfc3339(),
        "updated_at": b.updated_at.to_rfc3339(),
    })
}

/// The caller's `github.dashboard_repos` list (the repo attribution the
/// receiver maps deliveries through). Empty when unset / undecryptable.
async fn user_dashboard_repos(
    store: &nagent_db::Db,
    key: &crate::credentials::CredentialsKey,
    user_id: Uuid,
) -> Vec<String> {
    let Some(v) = read_decrypted_field(store, key, user_id, "github", "dashboard_repos").await
    else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(v.expose_secret()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|x| x.as_str().map(|s| s.to_string()))
        .collect()
}

/// Validate the `repo` axis: `*` (any attributed repo) or a valid full
/// name present in the caller's `dashboard_repos`.
async fn validate_repo(
    store: &nagent_db::Db,
    key: &crate::credentials::CredentialsKey,
    user_id: Uuid,
    repo: &str,
) -> Result<(), AuthError> {
    let repo = repo.trim();
    if repo == "*" {
        return Ok(());
    }
    if repo.len() > MAX_REPO_LEN || nagent_github::valid_repo_full_name(repo).is_none() {
        return Err(AuthError::BadRequest(
            "`repo` must be `*` or a valid `owner/repo`".into(),
        ));
    }
    let repos = user_dashboard_repos(store, key, user_id).await;
    if !repos.iter().any(|r| r == repo) {
        return Err(AuthError::BadRequest(
            "`repo` is not in your GitHub dashboard repos (Settings → Integrations → GitHub)"
                .into(),
        ));
    }
    Ok(())
}

fn validate_event(event: &str) -> Result<(), AuthError> {
    let event = event.trim();
    if event.is_empty() || event.len() > MAX_EVENT_LEN {
        return Err(AuthError::BadRequest(format!(
            "`event` must be a non-empty token of at most {MAX_EVENT_LEN} chars (or `*`)"
        )));
    }
    Ok(())
}

/// Resolve the task by name (caller-scoped) and check its blueprint is
/// runnable headless.
async fn resolve_and_validate_task(
    store: &nagent_db::Db,
    bp: &crate::blueprints::BlueprintsState,
    user_id: Uuid,
    task_name: &str,
) -> Result<nagent_db::TaskRow, AuthError> {
    let task = store
        .for_user(user_id)
        .tasks()
        .get(task_name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let bp_row = store
        .for_user(user_id)
        .blueprints()
        .get_by_id(task.blueprint_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    validate_headless_graph(bp, &bp_row.graph)?;
    Ok(task)
}

#[derive(Debug, Deserialize)]
pub struct BindingBody {
    pub repo: String,
    pub event: String,
    pub task: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_bindings_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let _ = drain_state(&state)?;
    let store = auth_store(&state)?;
    let bindings = store
        .for_user(user.id)
        .webhook_bindings()
        .list()
        .await
        .map_err(AuthError::from)?;
    let tasks = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = bindings
        .iter()
        .map(|b| {
            let name = tasks
                .iter()
                .find(|t| t.id == b.task_id)
                .map(|t| t.name.as_str());
            binding_to_json(b, name)
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

pub async fn create_binding_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<BindingBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let drain = drain_state(&state)?.clone();
    let store = auth_store(&state)?;
    let key = state.credential_encryption_key();

    validate_repo(&store, &key, user.id, &body.repo).await?;
    validate_event(&body.event)?;
    let task = resolve_and_validate_task(&store, &drain.bp, user.id, &body.task).await?;

    let scoped = store.for_user(user.id);
    let count = scoped
        .webhook_bindings()
        .count()
        .await
        .map_err(AuthError::from)?;
    if count >= drain.cfg.max_bindings_per_user {
        return Err(AuthError::Conflict(format!(
            "binding limit reached ({} per user)",
            drain.cfg.max_bindings_per_user
        )));
    }
    let req = NewWebhookBinding {
        source: "github".to_string(),
        repo: body.repo.trim().to_string(),
        event: body.event.trim().to_string(),
        task_id: task.id,
        enabled: body.enabled.unwrap_or(true),
    };
    let row = scoped
        .webhook_bindings()
        .create(req)
        .await
        .map_err(|e| match e {
            nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
            other => AuthError::from(other),
        })?;
    record_audit(&store, user.id, "webhook_binding_create");
    Ok(Json(binding_to_json(&row, Some(&task.name))).into_response())
}

#[derive(Debug, Deserialize)]
pub struct BindingUpdateBody {
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn update_binding_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<BindingUpdateBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let drain = drain_state(&state)?.clone();
    let store = auth_store(&state)?;
    let key = state.credential_encryption_key();
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let scoped = store.for_user(user.id);
    let existing = scoped
        .webhook_bindings()
        .get_by_id(id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;

    let repo = body
        .repo
        .as_deref()
        .map(|s| s.trim())
        .unwrap_or(&existing.repo);
    let event = body
        .event
        .as_deref()
        .map(|s| s.trim())
        .unwrap_or(&existing.event);
    validate_repo(&store, &key, user.id, repo).await?;
    validate_event(event)?;
    let task = match body.task.as_deref() {
        Some(name) => Some(resolve_and_validate_task(&store, &drain.bp, user.id, name).await?),
        None => None,
    };

    let req = NewWebhookBinding {
        source: existing.source.clone(),
        repo: repo.to_string(),
        event: event.to_string(),
        task_id: task.map(|t| t.id).unwrap_or(existing.task_id),
        enabled: body.enabled.unwrap_or(existing.enabled),
    };
    let row = scoped
        .webhook_bindings()
        .update(id, req)
        .await
        .map_err(|e| match e {
            nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
            other => AuthError::from(other),
        })?
        .ok_or(AuthError::NotFound)?;
    record_audit(&store, user.id, "webhook_binding_update");
    let task_name = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .ok()
        .and_then(|ts| ts.into_iter().find(|t| t.id == row.task_id).map(|t| t.name));
    Ok(Json(binding_to_json(&row, task_name.as_deref())).into_response())
}

pub async fn delete_binding_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let _ = drain_state(&state)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let affected = store
        .for_user(user.id)
        .webhook_bindings()
        .delete(id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "webhook_binding_delete");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Binding routes, mounted next to the scheduler router on the
/// auth-protected subtree. Mounts nothing when there is no
/// `DrainState` (drain disabled or blueprints off).
pub fn build_bindings_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route(
            "/api/webhook-bindings",
            get(list_bindings_handler).post(create_binding_handler),
        )
        .route(
            "/api/webhook-bindings/:id",
            axum::routing::put(update_binding_handler).delete(delete_binding_handler),
        )
}

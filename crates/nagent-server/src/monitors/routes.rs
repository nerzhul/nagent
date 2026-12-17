//! HTTP surface of the monitors subsystem (plan 1797490828000, P1-4
//! consolidated §2.6 item 2, migration 0047):
//!
//! - `GET /api/monitors` — every monitor of the caller, joined with its
//!   task name
//! - `POST /api/monitors` — create `{name, kind, repo, interval_secs, task, enabled?}`
//! - `PUT /api/monitors/:id` — partial update
//! - `DELETE /api/monitors/:id` — remove it
//!
//! All routes sit on the auth-protected subtree (RequireAuth + CSRF);
//! mutating handlers re-check CSRF. A monitor binds to a TASK (never a
//! bare blueprint) so the stored `params` are part of the polled run,
//! with the same headless gate as the scheduler and the webhook
//! bindings.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_db::{MonitorRow, NewMonitor};
use secrecy::ExposeSecret;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::blueprints::routes::record_audit;
use crate::credentials::read_decrypted_field;
use crate::monitors::MonitorsState;
use crate::scheduler::routes::validate_headless_graph;

const MAX_NAME_LEN: usize = 64;
const MAX_REPO_LEN: usize = 256;
/// v1 monitor kinds. `github_prs` polls the open PRs of a repo; more
/// kinds are flagged follow-ups (consolidated plan §11-3).
const VALID_KINDS: [&str; 1] = ["github_prs"];

fn monitors_state(state: &Arc<AppState>) -> Result<&MonitorsState, AuthError> {
    state.monitors.as_ref().ok_or_else(|| {
        AuthError::Internal("monitors subsystem disabled (MONITORS_ENABLED=false)".into())
    })
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/monitors mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn monitor_to_json(m: &MonitorRow, task_name: Option<&str>) -> Value {
    json!({
        "id": m.id.to_string(),
        "name": m.name,
        "kind": m.kind,
        "repo": m.repo,
        "interval_secs": m.interval_secs,
        "cursor": serde_json::from_str::<Value>(&m.cursor).unwrap_or_else(|_| json!({})),
        "enabled": m.enabled,
        "task_id": m.task_id.to_string(),
        "task": task_name,
        "next_check_at": m.next_check_at.to_rfc3339(),
        "last_checked_at": m.last_checked_at.map(|t| t.to_rfc3339()),
        "last_run_id": m.last_run_id.map(|u| u.to_string()),
        "created_at": m.created_at.to_rfc3339(),
        "updated_at": m.updated_at.to_rfc3339(),
    })
}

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
pub struct MonitorBody {
    pub name: String,
    pub kind: String,
    pub repo: String,
    pub interval_secs: i64,
    pub task: String,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn list_monitors_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let _ = monitors_state(&state)?;
    let store = auth_store(&state)?;
    let monitors = store
        .for_user(user.id)
        .monitors()
        .list()
        .await
        .map_err(AuthError::from)?;
    let tasks = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = monitors
        .iter()
        .map(|m| {
            let name = tasks
                .iter()
                .find(|t| t.id == m.task_id)
                .map(|t| t.name.as_str());
            monitor_to_json(m, name)
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

pub async fn create_monitor_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<MonitorBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let ms = monitors_state(&state)?.clone();
    let store = auth_store(&state)?;
    let key = state.credential_encryption_key();

    let name = body.name.trim();
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(AuthError::BadRequest(format!(
            "`name` must be a non-empty token of at most {MAX_NAME_LEN} chars"
        )));
    }
    if !VALID_KINDS.contains(&body.kind.trim()) {
        return Err(AuthError::BadRequest(format!(
            "`kind` must be one of {}",
            VALID_KINDS.join(", ")
        )));
    }
    let repo = body.repo.trim();
    if repo.len() > MAX_REPO_LEN || nagent_github::valid_repo_full_name(repo).is_none() {
        return Err(AuthError::BadRequest(
            "`repo` must be a valid `owner/repo`".into(),
        ));
    }
    let repos = user_dashboard_repos(&store, &key, user.id).await;
    if !repos.iter().any(|r| r == repo) {
        return Err(AuthError::BadRequest(
            "`repo` is not in your GitHub dashboard repos (Settings → Integrations → GitHub)"
                .into(),
        ));
    }
    if body.interval_secs < ms.cfg.min_interval_secs {
        return Err(AuthError::BadRequest(format!(
            "`interval_secs` must be at least {}",
            ms.cfg.min_interval_secs
        )));
    }
    let task = resolve_and_validate_task(&store, &ms.bp, user.id, &body.task).await?;

    let scoped = store.for_user(user.id);
    let count = scoped.monitors().count().await.map_err(AuthError::from)?;
    if count >= ms.cfg.max_per_user {
        return Err(AuthError::Conflict(format!(
            "monitor limit reached ({} per user)",
            ms.cfg.max_per_user
        )));
    }
    let next_check_at = Utc::now() + chrono::Duration::seconds(body.interval_secs.max(1));
    let req = NewMonitor {
        name: name.to_string(),
        kind: body.kind.trim().to_string(),
        repo: repo.to_string(),
        interval_secs: body.interval_secs,
        task_id: task.id,
        enabled: body.enabled.unwrap_or(true),
        next_check_at,
    };
    let row = scoped.monitors().create(req).await.map_err(|e| match e {
        nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
        other => AuthError::from(other),
    })?;
    record_audit(&store, user.id, "monitor_create");
    Ok(Json(monitor_to_json(&row, Some(&task.name))).into_response())
}

#[derive(Debug, Deserialize)]
pub struct MonitorUpdateBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub interval_secs: Option<i64>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub async fn update_monitor_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<MonitorUpdateBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let ms = monitors_state(&state)?.clone();
    let store = auth_store(&state)?;
    let key = state.credential_encryption_key();
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let scoped = store.for_user(user.id);
    let existing = scoped
        .monitors()
        .get_by_id(id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;

    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.name);
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(AuthError::BadRequest("`name` is invalid".into()));
    }
    let kind = body
        .kind
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.kind);
    if !VALID_KINDS.contains(&kind) {
        return Err(AuthError::BadRequest(format!(
            "`kind` must be one of {}",
            VALID_KINDS.join(", ")
        )));
    }
    let repo = body
        .repo
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.repo);
    if repo.len() > MAX_REPO_LEN || nagent_github::valid_repo_full_name(repo).is_none() {
        return Err(AuthError::BadRequest("`repo` is invalid".into()));
    }
    let repos = user_dashboard_repos(&store, &key, user.id).await;
    if !repos.iter().any(|r| r == repo) {
        return Err(AuthError::BadRequest(
            "`repo` is not in your dashboard repos".into(),
        ));
    }
    let interval_secs = body.interval_secs.unwrap_or(existing.interval_secs);
    if interval_secs < ms.cfg.min_interval_secs {
        return Err(AuthError::BadRequest(format!(
            "`interval_secs` must be at least {}",
            ms.cfg.min_interval_secs
        )));
    }
    let task_id = match body.task.as_deref() {
        Some(name) => Some(
            resolve_and_validate_task(&store, &ms.bp, user.id, name)
                .await?
                .id,
        ),
        None => None,
    };

    let next_check_at = Utc::now() + chrono::Duration::seconds(interval_secs.max(1));
    let req = NewMonitor {
        name: name.to_string(),
        kind: kind.to_string(),
        repo: repo.to_string(),
        interval_secs,
        task_id: task_id.unwrap_or(existing.task_id),
        enabled: body.enabled.unwrap_or(existing.enabled),
        next_check_at,
    };
    let row = scoped
        .monitors()
        .update(id, req)
        .await
        .map_err(|e| match e {
            nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
            other => AuthError::from(other),
        })?;
    record_audit(&store, user.id, "monitor_update");
    let task_name = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .ok()
        .and_then(|ts| {
            ts.into_iter()
                .find(|t| t.id == row.as_ref().map(|r| r.task_id).unwrap_or(existing.task_id))
                .map(|t| t.name)
        });
    Ok(Json(monitor_to_json(
        row.as_ref().ok_or(AuthError::NotFound)?,
        task_name.as_deref(),
    ))
    .into_response())
}

pub async fn delete_monitor_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let _ = monitors_state(&state)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let affected = store
        .for_user(user.id)
        .monitors()
        .delete(id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "monitor_delete");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Monitor routes, mounted next to the scheduler router on the
/// auth-protected subtree. Mounts nothing when there is no
/// `MonitorsState` (kill switch or blueprints off).
pub fn build_monitors_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route(
            "/api/monitors",
            get(list_monitors_handler).post(create_monitor_handler),
        )
        .route(
            "/api/monitors/:id",
            axum::routing::put(update_monitor_handler).delete(delete_monitor_handler),
        )
}

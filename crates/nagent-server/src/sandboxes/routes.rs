//! HTTP routes for the sandboxes subsystem (plan 1796759253278):
//!
//! - `GET    /api/sandboxes`                — list the caller's sandboxes (+ size)
//! - `POST   /api/sandboxes {name}`          — create (201)
//! - `GET    /api/sandboxes/:id`             — one sandbox (+ size)
//! - `PATCH  /api/sandboxes/:id {name?}`     — rename
//! - `DELETE /api/sandboxes/:id`             — hard delete (confined)
//! - `GET    /v1/chat/session/:sid`          — `{id, sandbox_id}` of the session
//! - `PATCH  /v1/chat/session/:sid {sandbox}` — attach/detach a sandbox to the session
//!
//! All routes sit in the auth-protected subtree (mounted only inside
//! the `auth.enabled` block, like blueprints), so `RequireAuth` +
//! CSRF apply; every handler additionally re-checks CSRF on writes.
//! Every DB access is scoped by the caller's `user_id` — a foreign id
//! is 404, never distinguishable.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use axum::Extension as AxumExtension;

use super::{SandboxError, SandboxesState, create_sandbox, delete_sandbox, sandbox_size};

fn sandboxes_state(state: &Arc<AppState>) -> Result<&SandboxesState, AuthError> {
    state.sandboxes.as_ref().ok_or_else(|| {
        AuthError::Internal("sandboxes subsystem disabled (SANDBOXES_ENABLED=false)".into())
    })
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/sandboxes mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn record_audit(store: &nagent_db::Db, user_id: Uuid, kind: &str) {
    store.admin().events.record(nagent_db::NewAuthEvent {
        user_id: Some(user_id),
        kind: kind.to_string(),
        provider: "sandboxes".to_string(),
        target_service: None,
        ip: None,
        user_agent: None,
    });
}

fn to_json(state: &SandboxesState, row: &nagent_db::sandboxes::SandboxRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "root": row.root,
        "size_bytes": sandbox_size(state, &row.root),
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

fn map_err(e: SandboxError) -> AuthError {
    match e {
        SandboxError::InvalidName(m) => AuthError::BadRequest(m),
        SandboxError::NotFound | SandboxError::RootUnavailable => AuthError::NotFound,
        SandboxError::Escape => AuthError::Internal("sandbox root escaped base_dir".into()),
        SandboxError::Conflict(m) => AuthError::Conflict(m),
        SandboxError::Io(m) => AuthError::Internal(m),
        SandboxError::Db(e) => AuthError::Internal(e.to_string()),
    }
}

// ---- /api/sandboxes --------------------------------------------------------

pub async fn list_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let rows = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?
        .store
        .for_user(user.id)
        .sandboxes()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows.iter().map(|r| to_json(sb, r)).collect();
    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CreateSandboxBody {
    pub name: String,
}

pub async fn create_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Json(body): Json<CreateSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let row = create_sandbox(sb, user.id, &body.name)
        .await
        .map_err(map_err)?;
    record_audit(&store, user.id, "sandbox_create_ok");
    Ok((StatusCode::CREATED, Json(to_json(sb, &row))).into_response())
}

#[derive(Debug, Deserialize)]
pub struct IdPath {
    pub id: String,
}

fn parse_id(p: &IdPath) -> Result<Uuid, AuthError> {
    Uuid::parse_str(&p.id).map_err(|_| AuthError::BadRequest("invalid sandbox id".into()))
}

pub async fn get_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let row = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?
        .store
        .for_user(user.id)
        .sandboxes()
        .get(id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(to_json(sb, &row)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct PatchSandboxBody {
    pub name: Option<String>,
}

pub async fn rename_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
    Json(body): Json<PatchSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    let Some(name) = body.name else {
        return Err(AuthError::BadRequest("nothing to update".into()));
    };
    let row = store
        .for_user(user.id)
        .sandboxes()
        .rename(id, &name)
        .await
        .map_err(|e| match e {
            nagent_db::Error::Conflict(m) => AuthError::Conflict(m),
            other => AuthError::from(other),
        })?
        .ok_or(AuthError::NotFound)?;
    let _ = sb;
    record_audit(&store, user.id, "sandbox_update_ok");
    Ok(Json(to_json(sb, &row)).into_response())
}

pub async fn delete_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    delete_sandbox(sb, user.id, id).await.map_err(map_err)?;
    record_audit(&store, user.id, "sandbox_delete_ok");
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---- chat-session sandbox attach -------------------------------------------

#[derive(Debug, Deserialize)]
pub struct SidPath {
    pub sid: String,
}

#[derive(Debug, Serialize)]
pub struct SessionSandboxInfo {
    pub id: String,
    pub sandbox_id: Option<Uuid>,
}

/// `GET /v1/chat/session/:sid` — the session's id + attached sandbox
/// (404 when the session is not bound to the caller).
pub async fn get_session_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<SidPath>,
) -> Result<Response, AuthError> {
    let _ = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let sessions = store.for_user(user.id).chat_sessions();
    let sandbox_id = sessions
        .get_sandbox(&path.sid)
        .await
        .map_err(|_| AuthError::NotFound)?;
    Ok(Json(SessionSandboxInfo {
        id: path.sid.clone(),
        sandbox_id,
    })
    .into_response())
}

#[derive(Debug, Deserialize)]
pub struct SetSessionSandboxBody {
    /// Sandbox id to attach; `null` detaches.
    pub sandbox: Option<String>,
}

/// `PATCH /v1/chat/session/:sid {sandbox}` — attach/detach a sandbox.
/// The id is validated for ownership: a foreign/unknown id → 400.
pub async fn set_session_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<SidPath>,
    Json(body): Json<SetSessionSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let _ = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let sandbox_id = match body
        .sandbox
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let id = Uuid::parse_str(raw)
                .map_err(|_| AuthError::BadRequest("invalid sandbox id".into()))?;
            // Ownership check: resolve through the scoped repo — a
            // foreign id is invisible here.
            let owned = store
                .for_user(user.id)
                .sandboxes()
                .resolve(id)
                .await
                .map_err(AuthError::from)?;
            if owned.is_none() {
                return Err(AuthError::BadRequest(
                    "unknown sandbox id for this user".into(),
                ));
            }
            Some(id)
        }
        None => None,
    };
    store
        .for_user(user.id)
        .chat_sessions()
        .set_sandbox(&path.sid, sandbox_id)
        .await
        .map_err(|_| AuthError::NotFound)?;
    Ok(Json(json!({ "id": path.sid, "sandbox_id": sandbox_id })).into_response())
}

// ---- router ----------------------------------------------------------------

pub fn build_sandboxes_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.sandboxes.is_none() {
        return Router::new();
    }
    Router::new()
        .route("/api/sandboxes", get(list_handler).post(create_handler))
        .route(
            "/api/sandboxes/:id",
            get(get_handler)
                .patch(rename_handler)
                .delete(delete_handler),
        )
        .route(
            "/v1/chat/session/:sid",
            get(get_session_handler).patch(set_session_handler),
        )
        .with_state(state)
}

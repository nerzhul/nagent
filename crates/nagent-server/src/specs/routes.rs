//! HTTP surface of the spec-first loop (plan 1797495944528, HL6):
//!
//! - `GET /api/specs?session_id=` — the caller's specs (optionally one
//!   session's), newest activity first
//! - `GET /api/specs/:id` — one spec's lifecycle row
//! - `GET /api/specs/:id/document` — the worktree file, read
//!   server-side through the session's own worktree binding (capped;
//!   `409` when the session or worktree is gone — the row outlives it)
//! - `POST /api/specs/:id/decide` — the HUMAN gate: `{decision:
//!   "approve" | "reject"}`; CAS stage transition + audit + push
//! - `DELETE /api/specs/:id` — drop the lifecycle row (the worktree
//!   file stays — it is repo content)
//!
//! All routes sit on the auth-protected subtree (CSRF on mutations).
//! There is deliberately NO auto-approval path: a gate is decided by
//! a human session or not at all (plan §4-1).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_db::SpecRow;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::reminders::hub::ServerEvent;
use crate::sandboxes::chat_worktree;
use crate::specs::{SpecsState, gate_approve, gate_reject};

fn specs_state(state: &Arc<AppState>) -> Result<&SpecsState, AuthError> {
    state
        .specs
        .as_ref()
        .ok_or_else(|| AuthError::Internal("specs subsystem disabled (SPECS_ENABLED=false)".into()))
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/specs mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn spec_to_json(s: &SpecRow) -> Value {
    json!({
        "id": s.id.to_string(),
        "title": s.title,
        "stage": s.stage,
        "intake": s.intake,
        "session_id": s.session_id.map(|u| u.to_string()),
        "sandbox_id": s.sandbox_id.map(|u| u.to_string()),
        "spec_path": s.spec_path,
        "created_at": s.created_at.to_rfc3339(),
        "updated_at": s.updated_at.to_rfc3339(),
    })
}

async fn get_spec(store: &nagent_db::Db, user_id: Uuid, id: Uuid) -> Result<SpecRow, AuthError> {
    store
        .for_user(user_id)
        .specs()
        .get_by_id(id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)
}

pub async fn list_specs_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, AuthError> {
    let _ = specs_state(&state)?;
    let store = auth_store(&state)?;
    let scoped = store.for_user(user.id).specs();
    let rows = match params.get("session_id") {
        Some(raw) => {
            let sid = Uuid::parse_str(raw.trim())
                .map_err(|_| AuthError::BadRequest("`session_id` must be a UUID".into()))?;
            scoped
                .list_for_session(sid)
                .await
                .map_err(AuthError::from)?
        }
        None => scoped.list().await.map_err(AuthError::from)?,
    };
    let count = rows.len();
    let data: Vec<Value> = rows.iter().map(spec_to_json).collect();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

pub async fn get_spec_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    let _ = specs_state(&state)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let row = get_spec(&store, user.id, id).await?;
    Ok(Json(spec_to_json(&row)).into_response())
}

/// The document, read through the session's OWN worktree binding —
/// never a client- or model-supplied path. Capped at
/// `3 × max_body_bytes + 4 KiB` (the whole document); a longer file is
/// truncated with a marker.
pub async fn get_spec_document_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    let sp = specs_state(&state)?.clone();
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let row = get_spec(&store, user.id, id).await?;
    let session_id = row.session_id.ok_or_else(|| {
        AuthError::Conflict("spec document unavailable — the chat session was deleted".into())
    })?;
    let wt = chat_worktree::resolve_worktree(&store, &sp.sb, user.id, session_id, row.sandbox_id)
        .await
        .map_err(|_| {
            AuthError::Conflict(
                "spec document unavailable — the session worktree is gone (commit it to git \
                 before deleting the session)"
                    .to_string(),
            )
        })?;
    let dir = wt.wt.join(".nagent").join("specs");
    let dir_canon = tokio::fs::canonicalize(&dir)
        .await
        .map_err(|_| AuthError::Conflict("the specs directory is missing".to_string()))?;
    if !dir_canon.starts_with(&wt.wt) {
        return Err(AuthError::Internal(
            "the specs directory escaped the session worktree".into(),
        ));
    }
    let file = dir_canon.join(format!("{}.md", row.id));
    let content = match tokio::fs::read_to_string(&file).await {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AuthError::Conflict(
                "the document file is missing from the worktree".into(),
            ));
        }
        Err(e) => {
            return Err(AuthError::Internal(format!(
                "cannot read the document: {e}"
            )));
        }
    };
    let cap = sp.cfg.max_body_bytes.saturating_mul(3) + 4096;
    let truncated = content.len() > cap;
    let content = if truncated {
        format!(
            "{}…\n\n[truncated — the document exceeds the read cap]",
            &content[..cap]
        )
    } else {
        content
    };
    Ok(Json(json!({
        "id": row.id.to_string(),
        "stage": row.stage,
        "path": row.spec_path,
        "content": content,
        "truncated": truncated,
    }))
    .into_response())
}

#[derive(Debug, Deserialize)]
pub struct DecideBody {
    pub decision: String,
}

/// The human gate. CAS transition (`409` when the stage is not
/// `*_review` or moved concurrently), audit row, best-effort push.
pub async fn decide_spec_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DecideBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sp = specs_state(&state)?.clone();
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let row = get_spec(&store, user.id, id).await?;
    let target = match body.decision.trim() {
        "approve" => gate_approve(&row.stage),
        "reject" => gate_reject(&row.stage),
        _ => {
            return Err(AuthError::BadRequest(
                "`decision` must be \"approve\" or \"reject\"".into(),
            ));
        }
    };
    let Some(target) = target else {
        return Err(AuthError::Conflict(format!(
            "spec `{}` is not awaiting a decision (stage: {})",
            row.id, row.stage
        )));
    };
    let scoped = store.for_user(user.id);
    let moved = scoped
        .specs()
        .transition(id, &[&row.stage], target)
        .await
        .map_err(AuthError::from)?;
    if !moved {
        return Err(AuthError::Conflict(
            "the stage changed concurrently — reload the spec".into(),
        ));
    }
    store.admin().events.record(nagent_db::NewAuthEvent {
        target_service: Some("specs".to_string()),
        ..nagent_db::NewAuthEvent::auth(Some(user.id), "spec_gate_decided", "specs")
    });
    if let (Some(hub), Some(session_id)) = (&sp.hub, row.session_id) {
        hub.broadcast(
            user.id,
            &ServerEvent::SpecStage {
                spec_id: id,
                session_id,
                stage: target.to_string(),
                title: row.title.clone(),
            },
        );
    }
    Ok(Json(json!({
        "ok": true,
        "id": id.to_string(),
        "stage": target,
        "decision": body.decision.trim(),
    }))
    .into_response())
}

/// Drop the lifecycle row. The worktree document stays (it is repo
/// content — deleting the row never touches git).
pub async fn delete_spec_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let _ = specs_state(&state)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let affected = store
        .for_user(user.id)
        .specs()
        .delete(id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    store.admin().events.record(nagent_db::NewAuthEvent {
        target_service: Some("specs".to_string()),
        ..nagent_db::NewAuthEvent::auth(Some(user.id), "spec_deleted", "specs")
    });
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Spec routes, mounted next to the chat-session routes on the
/// auth-protected subtree. Mounts nothing when there is no
/// `SpecsState` (kill switch or sandboxes off).
pub fn build_specs_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route("/api/specs", get(list_specs_handler))
        .route(
            "/api/specs/:id",
            get(get_spec_handler).delete(delete_spec_handler),
        )
        .route("/api/specs/:id/document", get(get_spec_document_handler))
        .route("/api/specs/:id/decide", post(decide_spec_handler))
}

//! Unified audit center HTTP surface (X12).
//!
//! Read-only: every route is a GET on the protected subtree (so the
//! `RequireAuth` + CSRF middleware applies automatically). Every query
//! is scoped on the authenticated user's id — a foreign user's rows
//! are invisible (empty lists, never an error that would leak
//! existence). No response field carries a credential, a raw payload
//! or a signature (AGENTS.md §6).
//!
//! The only mutation in the whole audit story stays where it always
//! was: `DELETE /api/tool-permissions/{tool_name}`.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::session::AuthUser;

/// Query string shared by every audit route. `limit` is clamped to
/// `[1, 200]` server-side; the per-source filters (`kind`, `status`,
/// `since`) are optional exact matches pushed into SQL.
#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default = "default_limit")]
    pub limit: i64,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
}

fn default_limit() -> i64 {
    50
}

impl AuditQuery {
    fn limit(&self) -> i64 {
        self.limit.clamp(1, 200)
    }

    fn kind(&self) -> Option<&str> {
        self.kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn status(&self) -> Option<&str> {
        self.status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn since(&self) -> Option<&str> {
        self.since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// Pull the auth store off the state, or refuse: the audit routes are
/// only mounted inside the `auth.enabled` block, so a `None` here is
/// a wiring bug.
fn audit_store(state: &AppState) -> Result<&nagent_db::Db, AuthError> {
    state
        .auth
        .as_ref()
        .map(|a| &a.store)
        .ok_or_else(|| AuthError::Internal("/api/audit mounted without an auth backend".into()))
}

/// `GET /api/audit` — aggregated overview: the latest rows from each
/// source plus the permanent tool-grant count. Best-effort per source:
/// a failing source degrades to an empty list (logged) so one broken
/// table never takes the whole overview down.
pub async fn audit_overview_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let overview_limit = q.limit().min(5);

    let auth_events = match store
        .admin()
        .events
        .list_for_user(user.id, overview_limit, None, None)
        .await
    {
        Ok(rows) => rows
            .iter()
            .map(|e| {
                json!({
                    "id": e.id.to_string(),
                    "kind": e.kind,
                    "provider": e.provider,
                    "target_service": e.target_service,
                    "occurred_at": e.occurred_at.to_rfc3339(),
                })
            })
            .collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!(error = %e, "audit overview: auth_events source degraded");
            Vec::new()
        }
    };

    let webhook_events = match store
        .admin()
        .webhook_events
        .list_for_user(user.id, overview_limit, None)
        .await
    {
        Ok(rows) => rows
            .iter()
            .map(|e| {
                json!({
                    "id": e.id.to_string(),
                    "source": e.source,
                    "event": e.event,
                    "status": e.status,
                    "received_at": e.received_at.to_rfc3339(),
                })
            })
            .collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!(error = %e, "audit overview: webhook_events source degraded");
            Vec::new()
        }
    };

    let tool_permissions_count = match store.for_user(user.id).tool_permissions().list().await {
        Ok(rows) => rows.len() as i64,
        Err(e) => {
            tracing::warn!(error = %e, "audit overview: tool_permissions source degraded");
            0
        }
    };

    Ok(Json(json!({
        "auth_events": auth_events,
        "webhook_events": webhook_events,
        "tool_permissions_count": tool_permissions_count,
    }))
    .into_response())
}

/// `GET /api/audit/auth-events` — the detailed auth event log.
/// Optional `kind` (exact match) and `since` (RFC 3339) filters.
pub async fn auth_events_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let rows = store
        .admin()
        .events
        .list_for_user(user.id, q.limit(), q.kind(), q.since())
        .await
        .map_err(AuthError::from)?;

    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|e| {
            json!({
                "id": e.id.to_string(),
                "kind": e.kind,
                "provider": e.provider,
                "ip": e.ip,
                "user_agent": e.user_agent,
                "target_service": e.target_service,
                "occurred_at": e.occurred_at.to_rfc3339(),
            })
        })
        .collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// `GET /api/audit/webhook-events` — the inbound webhook delivery
/// log. Optional `status` filter (pending / processing / processed /
/// failed / ignored).
pub async fn webhook_events_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let rows = store
        .admin()
        .webhook_events
        .list_for_user(user.id, q.limit(), q.status())
        .await
        .map_err(AuthError::from)?;

    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|e| {
            json!({
                "id": e.id.to_string(),
                "source": e.source,
                "delivery_id": e.delivery_id,
                "event": e.event,
                "repo": e.repo,
                "status": e.status,
                "received_at": e.received_at.to_rfc3339(),
                "processed_at": e.processed_at.map(|t| t.to_rfc3339()),
                "error": e.error,
            })
        })
        .collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// `GET /api/audit/runs` — blueprint run history across all of the
/// user's blueprints (the tasks-view projection). Optional `status`
/// filter (`running` / `ok` / `failed`).
pub async fn runs_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let rows = store
        .for_user(user.id)
        .blueprints()
        .list_recent_runs_filtered(q.limit(), q.status())
        .await
        .map_err(AuthError::from)?;

    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id.to_string(),
                "blueprint": r.blueprint,
                "task": r.task,
                "source": r.source,
                "status": r.status,
                "error": r.error,
                "started_at": r.started_at.to_rfc3339(),
                "finished_at": r.finished_at.map(|t| t.to_rfc3339()),
            })
        })
        .collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// `GET /api/audit/approvals` — pending and decided headless
/// approvals. Optional `status` filter (`pending` / `approved` /
/// `denied`). The `args_summary` column is deliberately absent: the
/// audit center surfaces decisions, not call payloads.
pub async fn approvals_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let rows = store
        .for_user(user.id)
        .pending_approvals()
        .list(q.status(), q.limit())
        .await
        .map_err(AuthError::from)?;

    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id.to_string(),
                "tool_name": r.tool_name,
                "status": r.status,
                "decided_by": r.decided_by,
                "created_at": r.created_at.to_rfc3339(),
            })
        })
        .collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// Build the `/api/audit*` router. Mounted on the auth-protected
/// subtree (`RequireAuth` + CSRF middleware) by
/// [`crate::http::build_router`]. Takes no state: every handler
/// extracts `State<Arc<AppState>>` per request, and the router type
/// is pinned by the first handler's extractor.
pub fn build_audit_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/audit", get(audit_overview_handler))
        .route("/api/audit/auth-events", get(auth_events_handler))
        .route("/api/audit/webhook-events", get(webhook_events_handler))
        .route("/api/audit/runs", get(runs_handler))
        .route("/api/audit/approvals", get(approvals_handler))
}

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

/// Query parameters of `GET /api/audit/export` (S6).
#[derive(Debug, Deserialize)]
pub struct AuditExportQuery {
    /// `csv` or `json`. Default `json`.
    #[serde(default = "default_export_format")]
    pub format: String,
    /// `auth-events` | `webhook-events` | `runs` | `approvals`.
    /// Default `auth-events`.
    #[serde(default = "default_export_source")]
    pub source: String,
    /// RFC 3339 lower bound (inclusive). Optional.
    #[serde(default)]
    pub from: Option<String>,
    /// RFC 3339 upper bound (inclusive). Optional.
    #[serde(default)]
    pub to: Option<String>,
}

fn default_export_format() -> String {
    "json".into()
}

fn default_export_source() -> String {
    "auth-events".into()
}

/// Escape a CSV field: wrap in double quotes if it contains a comma,
/// quote, or newline; double any embedded quotes (RFC 4180).
fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn parse_bound(raw: Option<&str>) -> Result<Option<chrono::DateTime<chrono::Utc>>, AuthError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|t| Some(t.with_timezone(&chrono::Utc)))
        .map_err(|_| AuthError::BadRequest("from/to must be RFC 3339 timestamps".into()))
}

/// Keep a row when its timestamp falls inside `[from, to]`.
fn in_window(
    ts: chrono::DateTime<chrono::Utc>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    from.is_none_or(|f| ts >= f) && to.is_none_or(|t| ts <= t)
}

/// `GET /api/audit/export` — download the caller's audit rows as CSV
/// or JSON (S6). Whitelisted fields only: names, statuses, timestamps,
/// provider/kind — never credentials, payloads or signatures
/// (AGENTS.md §6). Per-user scoped; a foreign user's rows are
/// invisible. Capped at 10 000 rows per export to bound memory.
pub async fn audit_export_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditExportQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let format = q.format.trim().to_lowercase();
    if format != "csv" && format != "json" {
        return Err(AuthError::BadRequest("format must be csv or json".into()));
    }
    let source = q.source.trim();
    let from = parse_bound(q.from.as_deref())?;
    let to = parse_bound(q.to.as_deref())?;
    let limit: i64 = 10_000;

    // Each arm builds the whitelisted rows for one source, already
    // filtered by the `[from, to]` window.
    let rows: Vec<Vec<String>> = match source {
        "auth-events" => store
            .admin()
            .events
            .list_for_user(user.id, limit, None, None)
            .await
            .map_err(AuthError::from)?
            .iter()
            .filter(|e| in_window(e.occurred_at, from, to))
            .map(|e| {
                vec![
                    e.kind.clone(),
                    e.provider.clone(),
                    e.target_service.clone().unwrap_or_default(),
                    e.occurred_at.to_rfc3339(),
                ]
            })
            .collect(),
        "webhook-events" => store
            .admin()
            .webhook_events
            .list_for_user(user.id, limit, None)
            .await
            .map_err(AuthError::from)?
            .iter()
            .filter(|e| in_window(e.received_at, from, to))
            .map(|e| {
                vec![
                    e.source.clone(),
                    e.event.clone().unwrap_or_default(),
                    e.repo.clone().unwrap_or_default(),
                    e.status.clone(),
                    e.received_at.to_rfc3339(),
                ]
            })
            .collect(),
        "runs" => store
            .for_user(user.id)
            .blueprints()
            .list_recent_runs_filtered(limit, None)
            .await
            .map_err(AuthError::from)?
            .iter()
            .filter(|r| in_window(r.started_at, from, to))
            .map(|r| {
                vec![
                    r.blueprint.clone(),
                    r.task.clone().unwrap_or_default(),
                    r.source.clone(),
                    r.status.clone(),
                    r.started_at.to_rfc3339(),
                    r.finished_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
                ]
            })
            .collect(),
        "approvals" => store
            .for_user(user.id)
            .pending_approvals()
            .list(None, limit)
            .await
            .map_err(AuthError::from)?
            .iter()
            .filter(|r| in_window(r.created_at, from, to))
            .map(|r| {
                vec![
                    r.tool_name.clone(),
                    r.status.clone(),
                    r.decided_by.clone().unwrap_or_default(),
                    r.created_at.to_rfc3339(),
                ]
            })
            .collect(),
        other => {
            return Err(AuthError::BadRequest(format!(
                "unknown source `{other}` — expected auth-events|webhook-events|runs|approvals"
            )));
        }
    };

    let headers: Vec<&str> = match source {
        "auth-events" => vec!["kind", "provider", "target_service", "occurred_at"],
        "webhook-events" => vec!["source", "event", "repo", "status", "received_at"],
        "runs" => vec![
            "blueprint",
            "task",
            "source",
            "status",
            "started_at",
            "finished_at",
        ],
        _ => vec!["tool_name", "status", "decided_by", "created_at"],
    };

    if format == "json" {
        let data: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                let obj: serde_json::Map<String, serde_json::Value> = headers
                    .iter()
                    .zip(row.iter())
                    .map(|(h, v)| ((*h).to_string(), serde_json::Value::String(v.clone())))
                    .collect();
                serde_json::Value::Object(obj)
            })
            .collect();
        return Ok(Json(json!({ "data": data, "count": data.len() })).into_response());
    }

    let mut csv = String::new();
    csv.push_str(
        &headers
            .iter()
            .map(|h| csv_field(h))
            .collect::<Vec<_>>()
            .join(","),
    );
    csv.push('\n');
    for row in &rows {
        csv.push_str(
            &row.iter()
                .map(|v| csv_field(v))
                .collect::<Vec<_>>()
                .join(","),
        );
        csv.push('\n');
    }
    let disposition = format!("attachment; filename=\"audit-{source}.csv\"");
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                disposition.as_str(),
            ),
        ],
        csv,
    )
        .into_response())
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
        .route("/api/audit/export", get(audit_export_handler))
}

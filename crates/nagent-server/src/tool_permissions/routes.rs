//! Per-user permanent tool permissions HTTP surface (plan
//! 1796470390095).
//!
//! Two routes share the `auth.enabled` boundary:
//!
//! - `GET /api/tool-permissions` — list the authenticated user's
//!   permanently-allowed tools (tool name + grant date), newest
//!   first. Powers the Settings → Tools tab.
//! - `DELETE /api/tool-permissions/{tool_name}` — revoke one grant.
//!   `ScopedToolPermissions::revoke` is filtered on `user_id`, so a
//!   cross-user attempt returns `404` (no row exists from the
//!   caller's perspective).
//!
//! Both routes sit on the protected subtree so they inherit the
//! `RequireAuth` + CSRF middleware automatically. The router mounts
//! nothing when the operator kill-switch
//! `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false` is set.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension as AxumExtension, Json, Router};
use serde_json::json;

use std::sync::Arc;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;

/// Same validation rule as the sentinel parser
/// (`llm::permission::is_safe_tool_name`): snake_case agent names,
/// at most 64 chars. Keeps path-injected values out of the SQL.
fn is_safe_tool_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `GET /api/tool-permissions` — list the authenticated user's
/// permanent grants, newest first.
///
/// Returns 200 with `{ "data": [...], "count": N }`, each row shaped
/// `{ "id", "tool_name", "created_at" }` so the SPA can render the
/// Settings → Tools list directly.
pub async fn list_tool_permissions_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let auth = state.auth.as_ref().ok_or(AuthError::Internal(
        "/api/tool-permissions mounted without an auth backend".into(),
    ))?;
    let rows = auth
        .store
        .for_user(user.id)
        .tool_permissions()
        .list()
        .await
        .map_err(|e| AuthError::Internal(format!("tool_permissions list failed: {e}")))?;
    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id.to_string(),
                "tool_name": r.tool_name,
                "created_at": r.created_at.to_rfc3339(),
            })
        })
        .collect();
    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// `DELETE /api/tool-permissions/{tool_name}` — revoke one permanent
/// grant. Cross-user attempts return `404` (the row is invisible to
/// the caller) instead of leaking the existence of another user's
/// row.
///
/// CSRF-protected: the `RequireAuth` middleware on the protected
/// subtree enforces the `x-csrf-token` header check on every
/// non-GET verb.
pub async fn revoke_tool_permission_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(tool_name): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let tool_name = tool_name.trim();
    if !is_safe_tool_name(tool_name) {
        return Err(AuthError::BadRequest(format!(
            "`tool_name` must match [a-zA-Z0-9_]{{1,64}}; received {tool_name:?}"
        )));
    }
    let auth = state.auth.as_ref().ok_or(AuthError::Internal(
        "/api/tool-permissions/{tool_name} DELETE mounted without an auth backend".into(),
    ))?;
    let affected = auth
        .store
        .for_user(user.id)
        .tool_permissions()
        .revoke(tool_name)
        .await
        .map_err(|e| AuthError::Internal(format!("tool_permission revoke failed: {e}")))?;
    if affected == 0 {
        // Cross-user OR non-existent. Both surface as 404 — the
        // caller cannot tell which.
        return Err(AuthError::NotFound);
    }
    // Audit row carries the tool name only — never a credential
    // (AGENTS.md §6).
    let mut ev =
        nagent_db::NewAuthEvent::auth(Some(user.id), "tool_permission_revoke", "tool_permissions");
    ev.target_service = Some(tool_name.to_string());
    auth.store.admin().events.record(ev);
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Build the `/api/tool-permissions/*` router. Mounted on the
/// auth-protected subtree (`RequireAuth` + CSRF middleware) by
/// [`crate::http::build_router`]. Returns an empty router when the
/// operator kill-switch `allow_permanent_tool_permissions` is off, so
/// the endpoints 404 instead of listing stale grants.
pub fn build_tool_permissions_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if !state.config.llm.allow_permanent_tool_permissions {
        return Router::new();
    }
    Router::new()
        .route("/api/tool-permissions", get(list_tool_permissions_handler))
        .route(
            "/api/tool-permissions/{tool_name}",
            delete(revoke_tool_permission_handler),
        )
}

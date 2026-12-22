//! Notification center HTTP surface (N7).
//!
//! Routes (all on the auth-protected subtree, CSRF-checked on the
//! mutating ones):
//!
//! - `GET  /api/notifications`           — the caller's notifications
//!   (unread first, newest first) + the unread count for the badge
//! - `POST /api/notifications/{id}/read` — mark one read (`ok: false`
//!   covers unknown / foreign / already-read — indistinguishable on
//!   purpose, the `reminders` cancel contract)
//! - `POST /api/notifications/read-all`  — mark every unread read
//!   (`count` = rows flipped)
//!
//! Cross-user access is invisible: the scoped repo filters every
//! query by `user_id`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use serde_json::json;
use uuid::Uuid;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::notifications::NotificationsState;

/// Panel page size: the bell lists at most this many rows per fetch.
const PANEL_LIMIT: i64 = 100;

/// Build the notification-center router. Merged into the protected
/// subtree of [`crate::http::build_router`] when
/// `AppState.notifications` is `Some`.
pub fn build_notifications_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/notifications", get(list_notifications))
        .route("/api/notifications/read-all", post(mark_all_read))
        .route("/api/notifications/{id}/read", post(mark_read))
}

fn notification_json(row: &nagent_db::types::NotificationRow) -> serde_json::Value {
    json!({
        "id": row.id.to_string(),
        "kind": row.kind,
        "title": row.title,
        "body": row.body,
        "read": row.read,
        "created_at": nagent_db::notifications::fmt_ts(row.created_at),
    })
}

/// Parse the `:id` path parameter. A malformed uuid is a 400 (the
/// caller built the URL); a well-formed one that matches nothing is
/// handled by the repo's indistinguishable-false contract.
fn parse_id(raw: &str) -> Result<Uuid, AuthError> {
    Uuid::parse_str(raw.trim()).map_err(|_| AuthError::BadRequest("id must be a uuid".to_string()))
}

/// `GET /api/notifications` — the bell panel list + badge count.
pub async fn list_notifications(
    State(notifications): State<NotificationsState>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let scoped = notifications.store.for_user(user.id);
    let rows = scoped
        .notifications()
        .list(PANEL_LIMIT)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "notifications: list failed");
            AuthError::Database(e)
        })?;
    let unread = scoped.notifications().unread_count().await.map_err(|e| {
        tracing::error!(error = %e, "notifications: unread count failed");
        AuthError::Database(e)
    })?;
    let data: Vec<serde_json::Value> = rows.iter().map(notification_json).collect();
    Ok(Json(json!({ "data": data, "unread": unread })).into_response())
}

/// `POST /api/notifications/{id}/read` — mark one notification read.
pub async fn mark_read(
    State(notifications): State<NotificationsState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let id = parse_id(&id)?;
    let ok = notifications
        .store
        .for_user(user.id)
        .notifications()
        .mark_read(id)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "notifications: mark read failed");
            AuthError::Database(e)
        })?;
    Ok(Json(json!({ "ok": ok })).into_response())
}

/// `POST /api/notifications/read-all` — mark every unread read.
pub async fn mark_all_read(
    State(notifications): State<NotificationsState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let count = notifications
        .store
        .for_user(user.id)
        .notifications()
        .mark_all_read()
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "notifications: mark all read failed");
            AuthError::Database(e)
        })?;
    Ok(Json(json!({ "ok": true, "count": count })).into_response())
}

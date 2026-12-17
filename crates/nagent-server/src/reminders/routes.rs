//! `/api/reminders*`, `/api/timers*` and `/api/events` — the L1
//! activity-center + push surface.
//!
//! Routes (all on the auth-protected subtree, CSRF-checked on the
//! mutating ones):
//!
//! - `GET    /api/reminders`          — list the caller's reminders
//!   (pending + fired; `?include_cancelled=true` for the audit view),
//!   oldest fire time first
//! - `POST   /api/reminders/{id}/cancel` — cancel one pending reminder
//!   (200 `{"ok":true,"cancelled":bool}`; `false` covers unknown /
//!   foreign / already-fired — indistinguishable on purpose)
//! - `GET    /api/timers`             — list the caller's live
//!   in-memory timers
//! - `POST   /api/timers/{id}/cancel`  — cancel one timer (same shape)
//! - `GET    /api/events`             — the server→browser WebSocket
//!   (`ServerEvent` frames; server-push only, client frames ignored)
//!
//! Cross-user access is invisible: the repo scopes every query by
//! `user_id`, and a cancel of a foreign row is indistinguishable from
//! "not found" (the `memories` / `skills` contract).
//!
//! ## The WebSocket
//!
//! One connection per browser tab, registered in the [`EventHub`] for
//! the authenticated user. The protocol is server→browser only: the
//! hub pushes `{"type":"reminder_due"|"timer_due", …}` frames, and the
//! client's frames (if any) are drained and ignored. On connect the
//! handler pushes the catch-up set — every `fired` + undelivered row —
//! so a reminder that came due while the tab was closed surfaces on
//! the next connect instead of being lost. The `Origin` header (when
//! the browser sends it) must match the operator allow-list
//! ([`crate::http::origin_guard::upgrade_origin_allowed`]) — WS
//! upgrades carry the session cookie cross-origin and have no CORS
//! preflight, so the check is the CSWSH guard.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::http::origin_guard;
use crate::reminders::RemindersState;
use crate::reminders::hub::{EventHub, ServerEvent};

/// Build the reminders / timers / events router. Merged into the
/// protected subtree of [`crate::http::build_router`] when
/// `AppState.reminders` is `Some`.
pub fn build_reminders_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/reminders", get(list_reminders))
        .route("/api/reminders/{id}/cancel", post(cancel_reminder))
        .route("/api/timers", get(list_timers))
        .route("/api/timers/{id}/cancel", post(cancel_timer))
        .route("/api/events", get(ws_events))
}

fn reminder_json(row: &nagent_db::types::ReminderRow) -> serde_json::Value {
    json!({
        "id": row.id.to_string(),
        "message": row.message,
        "fire_at": nagent_db::reminders::fmt_ts(row.fire_at),
        "status": row.status,
        "created_at": nagent_db::reminders::fmt_ts(row.created_at),
        "fired_at": row.fired_at.map(nagent_db::reminders::fmt_ts),
    })
}

fn timer_json(entry: &crate::reminders::timer_store::TimerEntry) -> serde_json::Value {
    json!({
        "id": entry.id.to_string(),
        "message": entry.message,
        "fire_at": nagent_db::reminders::fmt_ts(entry.fire_at),
        "created_at": nagent_db::reminders::fmt_ts(entry.created_at),
    })
}

/// Parse the `:id` path parameter. A malformed uuid is a 400 (the
/// caller built the URL); a well-formed one that matches nothing is
/// handled by the repo's indistinguishable-0 contract.
fn parse_id(raw: &str) -> Result<Uuid, AuthError> {
    Uuid::parse_str(raw.trim()).map_err(|_| AuthError::BadRequest("id must be a uuid".to_string()))
}

/// `GET /api/reminders` — the activity-center list. Cancelled rows
/// stay hidden unless `?include_cancelled=true`.
pub async fn list_reminders(
    State(reminders): State<RemindersState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Response, AuthError> {
    let include_cancelled = query
        .get("include_cancelled")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    let rows = reminders
        .store
        .for_user(user.id)
        .reminders()
        .list(include_cancelled)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "reminders: list failed");
            AuthError::Database(e)
        })?;
    let data: Vec<serde_json::Value> = rows.iter().map(reminder_json).collect();
    Ok(Json(json!({ "data": data })).into_response())
}

/// `POST /api/reminders/{id}/cancel` — cancel one pending reminder.
/// `cancelled: false` covers unknown / foreign / already-fired /
/// already-cancelled (all indistinguishable, by design).
pub async fn cancel_reminder(
    State(reminders): State<RemindersState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let id = parse_id(&id)?;
    let cancelled = reminders
        .store
        .for_user(user.id)
        .reminders()
        .cancel(id)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "reminders: cancel failed");
            AuthError::Database(e)
        })?;
    Ok(Json(json!({ "ok": true, "cancelled": cancelled > 0 })).into_response())
}

/// `GET /api/timers` — the caller's live in-memory timers.
pub async fn list_timers(
    State(reminders): State<RemindersState>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let entries = reminders.timers.list_user(user.id);
    let data: Vec<serde_json::Value> = entries.iter().map(timer_json).collect();
    Ok(Json(json!({ "data": data })).into_response())
}

/// `POST /api/timers/{id}/cancel` — cancel one timer (same
/// indistinguishable-false posture as reminders).
pub async fn cancel_timer(
    State(reminders): State<RemindersState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let id = parse_id(&id)?;
    let cancelled = reminders.timers.remove(user.id, id);
    Ok(Json(json!({ "ok": true, "cancelled": cancelled })).into_response())
}

/// `GET /api/events` — the server→browser push WebSocket.
pub async fn ws_events(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    AxumExtension(user): AxumExtension<AuthUser>,
    State(reminders): State<RemindersState>,
    State(state): State<Arc<AppState>>,
) -> Response {
    // CSWSH guard: the browser always sends Origin on a WS handshake;
    // a cross-origin one is rejected before the upgrade (plain HTTP
    // 403, visible in normal logs).
    if !origin_guard::upgrade_origin_allowed(&headers, &state.config) {
        return (axum::http::StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let store = reminders.store.clone();
    let hub = reminders.hub.clone();
    let user_id = user.id;
    ws.on_upgrade(move |socket| async move {
        connection(socket, store, hub, user_id).await;
    })
}

/// One WebSocket connection task: catch-up push, then the hub → socket
/// pump. Ends when the socket closes, errors, or the hub receiver is
/// dropped (which only happens when this task ends).
async fn connection(
    mut socket: WebSocket,
    store: nagent_db::Db,
    hub: Arc<EventHub>,
    user_id: Uuid,
) {
    let mut rx = hub.subscribe(user_id);

    // Connect-time catch-up: reminders that fired while the tab was
    // closed (fired + undelivered). Pushed first so live events (which
    // queue behind them in the channel) never overtake them.
    match store.for_user(user_id).reminders().undelivered().await {
        Ok(rows) => {
            for row in rows {
                let event = ServerEvent::ReminderDue {
                    id: row.id,
                    message: row.message.clone(),
                    fire_at: nagent_db::reminders::fmt_ts(row.fire_at),
                };
                if send_event(&mut socket, &event).await.is_err() {
                    return;
                }
                // Stamp the delivery so the next connect does not
                // re-push it. Best-effort: a failure here only causes
                // a duplicate on the next connect, never a loss.
                let _ = store
                    .for_user(user_id)
                    .reminders()
                    .mark_delivered(row.id, Utc::now())
                    .await;
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "reminders: catch-up query failed");
        }
    }

    loop {
        tokio::select! {
            msg = socket.recv() => {
                match msg {
                    // Server-push only: client frames (if a buggy or
                    // malicious client sends any) are drained and
                    // ignored; a Close frame or a transport error ends
                    // the connection.
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            event = rx.recv() => {
                match event {
                    Some(event) => {
                        if send_event(&mut socket, &event).await.is_err() {
                            break;
                        }
                    }
                    // The hub dropped this receiver — only possible if
                    // the task is ending anyway.
                    None => break,
                }
            }
        }
    }
}

/// Serialize + send one event frame. A send failure (socket gone) is
/// surfaced to the caller, which ends the connection task.
async fn send_event(socket: &mut WebSocket, event: &ServerEvent) -> Result<(), axum::Error> {
    let text = serde_json::to_string(event).map_err(axum::Error::new)?;
    // axum 0.8 (via tokio-tungstenite 0.29) made `Message::Text` carry
    // `Utf8Bytes` instead of `String`; `From<String>` converts losslessly.
    socket.send(Message::Text(text.into())).await
}

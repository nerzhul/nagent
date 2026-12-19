//! Outbound webhook target management routes (X13).
//!
//! CRUD over the user's own `outbound_webhooks` rows — the targets the
//! dispatcher fans run events out to. Mounted on the auth-protected
//! subtree only when `[outbound_webhooks].enabled = true` (the master
//! switch); mutating handlers re-check CSRF.
//!
//! Fail-closed validation at creation time:
//!
//! - the operator allowlist must be non-empty AND the URL host must
//!   match it — the same policy the dispatcher enforces at delivery
//!   time, so a target can never be created that would silently never
//!   fire;
//! - the URL must pass the egress SSRF pre-flight (`validate`: scheme
//!   allowlist, hostname resolution, IP policy);
//! - the name is 1-64 chars of `[A-Za-z0-9_-]`;
//! - the per-user cap (`max_targets_per_user`) is enforced.
//!
//! The `hmac_secret` is sealed with the vault key before it reaches
//! the DB column and is NEVER returned by any route — the response
//! carries `has_hmac_secret` only (AGENTS.md §6). Audit rows carry the
//! target name, never the URL or the secret.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use nagent_db::NewOutboundWebhook;
use nagent_support::egress::{EgressClient, EgressConfig};

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::blueprints::routes::record_audit;
use crate::webhooks::outbound::seal_hmac_secret;

const MAX_NAME_LEN: usize = 64;
const MAX_EVENT_LEN: usize = 64;
const MAX_EVENTS_PER_TARGET: usize = 16;
const DEFAULT_EVENTS: &[&str] = &["run.finished"];

/// The egress client used for the creation-time SSRF pre-flight.
/// Built per request (creations are rare, user-initiated operations);
/// the policy mirrors the dispatcher's: public IPs blocked unless the
/// hostname is allowlisted.
fn validation_client(cfg: &crate::config::OutboundWebhooksConfig) -> EgressClient {
    EgressClient::new(EgressConfig::new(
        cfg.timeout_secs.saturating_mul(1000).max(1000),
        false,
        cfg.allowlist.clone(),
        cfg.max_response_bytes,
        "nagent-outbound-webhook/1.0".to_string(),
    ))
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/outbound-webhooks mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn validate_name(name: &str) -> Result<String, AuthError> {
    let name = name.trim();
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(AuthError::BadRequest(format!(
            "`name` must be 1-{MAX_NAME_LEN} chars"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AuthError::BadRequest(
            "`name` must be alphanumeric with `-` / `_` only".into(),
        ));
    }
    Ok(name.to_string())
}

fn validate_events(events: Option<&[String]>) -> Result<String, AuthError> {
    let events = match events {
        Some(e) if !e.is_empty() => e,
        _ => return Ok(serde_json::to_string(DEFAULT_EVENTS).expect("static events serialize")),
    };
    if events.len() > MAX_EVENTS_PER_TARGET {
        return Err(AuthError::BadRequest(format!(
            "at most {MAX_EVENTS_PER_TARGET} events per target"
        )));
    }
    for e in events {
        let e = e.trim();
        if e.is_empty() || e.len() > MAX_EVENT_LEN {
            return Err(AuthError::BadRequest(format!(
                "each event must be a non-empty token of at most {MAX_EVENT_LEN} chars (or `*`)"
            )));
        }
    }
    serde_json::to_string(events).map_err(|e| AuthError::Internal(format!("events encode: {e}")))
}

#[derive(Debug, Deserialize)]
pub struct CreateTargetRequest {
    pub name: String,
    pub url: String,
    /// Optional HMAC signing secret — sealed with the vault key before
    /// storage, never returned (AGENTS.md §6).
    pub hmac_secret: Option<String>,
    /// Subscribed event names; defaults to `["run.finished"]`.
    pub events: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct TargetResponse {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub events: Vec<String>,
    /// `true` when a signing secret is configured — the secret itself
    /// is never serialized (AGENTS.md §6).
    pub has_hmac_secret: bool,
    pub created_at: String,
}

/// Row → wire projection. The sealed secret is reduced to the
/// `has_hmac_secret` flag; the plaintext (and even the sealed column
/// value) never leaves the process (AGENTS.md §6).
pub(crate) fn target_to_response(row: &nagent_db::OutboundWebhookRow) -> TargetResponse {
    TargetResponse {
        id: row.id.to_string(),
        name: row.name.clone(),
        url: row.url.clone(),
        enabled: row.enabled,
        events: serde_json::from_str(&row.events)
            .unwrap_or_else(|_| vec!["run.finished".to_string()]),
        has_hmac_secret: row.hmac_secret.is_some(),
        created_at: row.created_at.to_rfc3339(),
    }
}

pub async fn list_targets_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let targets = store
        .for_user(user.id)
        .outbound_webhooks()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<TargetResponse> = targets.iter().map(target_to_response).collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

pub async fn create_target_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<CreateTargetRequest>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let cfg = state.config.outbound_webhooks.clone();

    // Fail-closed: with no operator allowlist the dispatcher would
    // never deliver, so refuse the target up front instead of letting
    // the user configure something that silently never fires.
    if cfg.allowlist.is_empty() {
        return Err(AuthError::BadRequest(
            "outbound webhooks are not configured: the operator allowlist is empty".into(),
        ));
    }

    let name = validate_name(&body.name)?;
    let events = validate_events(body.events.as_deref())?;

    // SSRF pre-flight + allowlist membership (the egress client
    // rejects non-allowlisted hosts and private/unresolvable targets).
    validation_client(&cfg)
        .validate(body.url.trim())
        .await
        .map_err(|e| AuthError::BadRequest(format!("`url` rejected: {e}")))?;

    let scoped = store.for_user(user.id).outbound_webhooks();
    let count = scoped.count().await.map_err(AuthError::from)?;
    if count >= cfg.max_targets_per_user {
        return Err(AuthError::Conflict(format!(
            "target limit reached ({} per user)",
            cfg.max_targets_per_user
        )));
    }

    // Seal the HMAC secret with the vault key; the plaintext never
    // reaches the DB (AGENTS.md §6).
    let hmac_secret = match body.hmac_secret.as_deref() {
        Some(secret) if !secret.trim().is_empty() => {
            let key = state.credential_encryption_key();
            Some(
                seal_hmac_secret(&key, secret.trim())
                    .map_err(|_| AuthError::Internal("cannot seal hmac secret".into()))?,
            )
        }
        _ => None,
    };

    let row = scoped
        .insert(NewOutboundWebhook {
            name: name.clone(),
            url: body.url.trim().to_string(),
            enabled: true,
            hmac_secret,
            events,
        })
        .await
        .map_err(|e| match e {
            nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
            other => AuthError::from(other),
        })?;
    record_audit(&store, user.id, "outbound_webhook_create");
    Ok(Json(target_to_response(&row)).into_response())
}

pub async fn delete_target_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let affected = store
        .for_user(user.id)
        .outbound_webhooks()
        .delete(id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "outbound_webhook_delete");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

#[derive(Debug, Deserialize)]
pub struct EnabledBody {
    pub enabled: bool,
}

pub async fn set_enabled_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<EnabledBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let id = Uuid::parse_str(id.trim()).map_err(|_| AuthError::NotFound)?;
    let affected = store
        .for_user(user.id)
        .outbound_webhooks()
        .set_enabled(id, body.enabled)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "outbound_webhook_enabled");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Outbound webhook target routes, mounted next to the webhook-binding
/// router on the auth-protected subtree. Mounts nothing when
/// `[outbound_webhooks].enabled = false` (the caller checks first).
pub fn build_outbound_webhooks_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route(
            "/api/outbound-webhooks",
            get(list_targets_handler).post(create_target_handler),
        )
        .route(
            "/api/outbound-webhooks/{id}",
            axum::routing::delete(delete_target_handler),
        )
        .route(
            "/api/outbound-webhooks/{id}/enabled",
            axum::routing::patch(set_enabled_handler),
        )
}

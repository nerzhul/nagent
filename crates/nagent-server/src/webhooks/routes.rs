//! Routes for the inbound webhook receiver (plan 1796658886857 Axis 3
//! §3.4 item 1, migration 0024): `POST /api/webhooks/:source`.
//!
//! Mounted in the **public** subtree (the HMAC signature is the
//! credential, not a nagent session) with two layers of its own:
//! `DefaultBodyLimit::max([webhooks].max_body_bytes)` and the per-IP
//! rate-limit middleware. Handler flow, all fail-closed:
//!
//! 1. unknown source → 404;
//! 2. no secret configured for the source → 503;
//! 3. missing / invalid `X-Hub-Signature-256` → 401 (audit
//!    `webhook_bad_signature`; the signature value itself is never
//!    audited or logged);
//! 4. missing `X-GitHub-Delivery` → 400; unparseable JSON → 400;
//! 5. dedupe on `(source, delivery_id)` — replay → 202 `duplicate`;
//! 6. repo → owner via the per-user `github.dashboard_repos` vault
//!    field — unknown repo → 404 `webhook_no_owner`;
//! 7. persist the `pending` `webhook_events` row (payload hash only,
//!    never the raw payload — AGENTS.md §6) + audit
//!    `webhook_received` → 202 `accepted`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Extension, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use nagent_db::types::NewAuthEvent;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::credentials::{CredentialsKey, read_decrypted_field};
use crate::rate_limit::{RateLimitError, resolve_client_ip};
use crate::state::AppState;
use crate::webhooks::WebhooksState;
use crate::webhooks::{excerpt, verify::verify_github_signature};

/// Resolved client IP, inserted into the request extensions by the
/// rate-limit middleware so the handler can audit it.
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

pub fn build_webhooks_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let cap = state
        .webhooks
        .as_ref()
        .map(|w| w.cfg.max_body_bytes)
        .unwrap_or(1024 * 1024);
    Router::new()
        .route("/api/webhooks/:source", post(webhook_handler))
        // Inner layer first: the body cap must wrap the handler. The
        // rate-limit middleware is applied last so it runs first and
        // rejects cheaply before the body is read.
        .layer(DefaultBodyLimit::max(cap))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            webhook_rate_limit_middleware,
        ))
}

/// Per-IP limiter for webhook deliveries. Resolves the client IP the
/// same way the LLM envelope does (`X-Forwarded-For` only from trusted
/// proxies) and inserts it as [`ClientIp`] for the handler's audit row.
/// Without `ConnectInfo` (in-process test harness) the peer falls back
/// to loopback, which the limiter bypasses.
pub async fn webhook_rate_limit_middleware(
    State(state): State<Arc<AppState>>,
    mut req: axum::extract::Request,
    next: Next,
) -> Response {
    let Some(wh) = state.webhooks.clone() else {
        return next.run(req).await;
    };
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.ip());
    let ip = peer
        .map(|p| resolve_client_ip(req.headers(), p, &state.config.trusted_proxies))
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    req.extensions_mut().insert(ClientIp(ip));
    match wh.limiter.check(ip) {
        Ok(()) => next.run(req).await,
        Err(RateLimitError::Limited { retry_after_ms, .. }) => {
            let retry_secs = retry_after_ms.div_ceil(1000).max(1);
            let mut resp = (StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response();
            resp.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&retry_secs.to_string())
                    .unwrap_or(HeaderValue::from_static("1")),
            );
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
            resp
        }
    }
}

fn json(status: StatusCode, v: serde_json::Value) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    let body = serde_json::to_vec(&v).unwrap_or_else(|_| b"{}".to_vec());
    (status, headers, body).into_response()
}

/// Audit row: kind / ip / user-agent / resolved user only — never the
/// signature, the secret, or the payload (AGENTS.md §6).
fn audit(
    store: &nagent_db::Db,
    user_id: Option<Uuid>,
    kind: &str,
    source: &str,
    headers: &HeaderMap,
    ip: IpAddr,
) {
    let mut ev = NewAuthEvent::auth(user_id, kind, "webhooks");
    ev.target_service = Some(source.to_string());
    ev.ip = Some(ip.to_string());
    ev.user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(256).collect::<String>());
    store.admin().events.record(ev);
}

/// Map every `owner/repo` configured in any user's
/// `github.dashboard_repos` vault field to that user. The field is
/// not a secret, but it is stored encrypted at rest, so read it
/// through the silent resolver helper (no per-lookup audit row).
async fn repo_owner_map(store: &nagent_db::Db, key: &CredentialsKey) -> HashMap<String, Uuid> {
    let mut map = HashMap::new();
    let Ok(users) = store.admin().users.list(None).await else {
        return map;
    };
    for u in users {
        let Some(v) = read_decrypted_field(store, key, u.id, "github", "dashboard_repos").await
        else {
            continue;
        };
        let Ok(serde_json::Value::Array(arr)) =
            serde_json::from_str::<serde_json::Value>(v.expose_secret())
        else {
            continue;
        };
        for item in arr {
            if let Some(s) = item.as_str()
                && nagent_github::valid_repo_full_name(s).is_some()
            {
                map.insert(s.to_string(), u.id);
            }
        }
    }
    map
}

async fn webhook_handler(
    State(wh): State<WebhooksState>,
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path(source): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if source != "github" {
        return json(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error": "unknown webhook source"}),
        );
    }
    let Some(secret) = wh.cfg.github_secret.clone() else {
        audit(
            &wh.store,
            None,
            "webhook_unconfigured",
            &source,
            &headers,
            ip,
        );
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error": "webhook source has no secret configured"}),
        );
    };
    let sig = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    let Some(sig) = sig else {
        audit(
            &wh.store,
            None,
            "webhook_bad_signature",
            &source,
            &headers,
            ip,
        );
        return json(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "missing signature"}),
        );
    };
    if !verify_github_signature(&secret, &body, sig) {
        audit(
            &wh.store,
            None,
            "webhook_bad_signature",
            &source,
            &headers,
            ip,
        );
        return json(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "invalid signature"}),
        );
    }
    let delivery = headers
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(128).collect::<String>());
    let Some(delivery) = delivery.filter(|d| !d.is_empty()) else {
        return json(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "missing delivery id"}),
        );
    };
    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| "ping".to_string());
    let payload: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return json(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error": "invalid json payload"}),
            );
        }
    };
    let payload_sha256 = hex::encode(Sha256::digest(&body));
    // Bounded, whitelisted excerpt of the structured event facts (plan
    // 1797490828000, P1-4). Computed AFTER signature verification and
    // dedupe, so unverified data never reaches the DB; the raw payload
    // itself is still never stored (AGENTS.md §6).
    let event_summary = excerpt::extract_excerpt(&event, &payload);
    let admin = wh.store.admin();
    let inserted = admin
        .webhook_events
        .insert_if_absent(nagent_db::types::NewWebhookEvent {
            id: Uuid::new_v4(),
            source: source.clone(),
            delivery_id: delivery.clone(),
            payload_sha256,
            event_summary,
        })
        .await;
    match inserted {
        Err(_) => json(
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "failed to record delivery"}),
        ),
        Ok(false) => {
            audit(&wh.store, None, "webhook_duplicate", &source, &headers, ip);
            json(
                StatusCode::ACCEPTED,
                serde_json::json!({"status": "duplicate", "delivery": delivery}),
            )
        }
        Ok(true) => {
            let repo = payload
                .get("repository")
                .and_then(|r| r.get("full_name"))
                .and_then(|v| v.as_str());
            let Some(repo) = repo else {
                // e.g. user/org-level events carry no repository —
                // accepted and parked, nothing to attribute.
                audit(&wh.store, None, "webhook_ignored", &source, &headers, ip);
                return json(
                    StatusCode::ACCEPTED,
                    serde_json::json!({"status": "ignored", "delivery": delivery}),
                );
            };
            if nagent_github::valid_repo_full_name(repo).is_none() {
                return json(
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({"error": "invalid repository full name"}),
                );
            }
            let key = state.credential_encryption_key();
            let map = repo_owner_map(&wh.store, &key).await;
            match map.get(repo) {
                None => {
                    audit(&wh.store, None, "webhook_no_owner", &source, &headers, ip);
                    json(
                        StatusCode::NOT_FOUND,
                        serde_json::json!({"error": "unknown repository"}),
                    )
                }
                Some(&user_id) => {
                    // Best-effort attach; the pending row exists either way.
                    let _ = admin
                        .webhook_events
                        .attach(&source, &delivery, Some(&event), Some(repo), user_id)
                        .await;
                    audit(
                        &wh.store,
                        Some(user_id),
                        "webhook_received",
                        &source,
                        &headers,
                        ip,
                    );
                    json(
                        StatusCode::ACCEPTED,
                        serde_json::json!({"status": "accepted", "delivery": delivery}),
                    )
                }
            }
        }
    }
}

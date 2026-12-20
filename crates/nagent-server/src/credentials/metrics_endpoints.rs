//! `GET/POST/DELETE /api/integrations/metrics/endpoints` — the
//! dedicated CRUD endpoints for the per-user **named metrics
//! endpoints** (HL13).
//!
//! The `metrics.endpoints` vault blob holds mTLS PEM material, so it
//! is managed **only** through these endpoints — never through the
//! generic `PUT /api/integrations/metrics/credentials` round-trip
//! and never echoed back (the `ServiceDef` marks the field
//! `managed` + `echo_on_edit = false`; AGENTS.md §6).
//!
//! - `GET …/endpoints` — list endpoints (name, base_url,
//!   host_allowlist, per-cert presence booleans) + the saved
//!   `default_endpoint`. No PEM material, ever.
//! - `POST …/endpoints` — body `{name, base_url, host_allowlist?,
//!   client_cert?, client_key?, ca_cert?}`; the name charset is
//!   `[a-z0-9][a-z0-9-_]{0,31}` (`"default"` reserved — the default
//!   endpoint is the `metrics.base_url` field); the entry is upserted
//!   into `metrics.endpoints` (duplicate name = update; cap
//!   `[agents.metrics].max_endpoints`). On update, an omitted cert
//!   field PRESERVES the saved value; an explicit empty string
//!   clears it. Audit kind `metrics_endpoint_{add,update,delete}_<outcome>`.
//! - `DELETE …/endpoints/{name}` — remove one entry. Refuses the
//!   current `default_endpoint` (repoint first).
//!
//! ## Hardening
//!
//! - POST / DELETE are CSRF-protected (`check_csrf`); GET is
//!   read-only and sits behind `RequireAuth` like every
//!   `/api/integrations*` route.
//! - PEM material from the request body is only ever placed in the
//!   AES-256-GCM-encrypted vault blob; error bodies, list responses
//!   and audit rows carry endpoint **names** and booleans only
//!   (AGENTS.md §6).
//! - No probe at save time: the egress allowlist posture is
//!   enforced at query time by the `query_metrics` agent
//!   (fail-closed, MCP-style), not here.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use nagent_agents::metrics_endpoints::{
    DEFAULT_ENDPOINT_NAME, EndpointDef, endpoint_meta, parse_endpoints, serialize_endpoints,
    valid_endpoint_name,
};
use nagent_db::NewAuthEvent;

use crate::auth::AuthUser;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::credentials::crypto::{decrypt_row, encrypt};
use crate::credentials::key::CredentialsKey;
use crate::probe::ProbeOutcome;

/// Per-route state: vault store + key and the operator endpoint cap
/// (`[agents.metrics].max_endpoints`). No wire client: this module
/// never calls an endpoint (the agent does, at query time).
#[derive(Clone)]
pub struct MetricsEndpointsState {
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub max_endpoints: usize,
}

impl std::fmt::Debug for MetricsEndpointsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricsEndpointsState")
            .field("store", &self.store)
            .field("key", &"<redacted>")
            .field("max_endpoints", &self.max_endpoints)
            .finish()
    }
}

/// Body of `POST …/endpoints`.
#[derive(Debug, Deserialize)]
pub struct UpsertEndpointBody {
    /// Endpoint name — charset `[a-z0-9][a-z0-9-_]{0,31}`,
    /// `"default"` reserved. Never logged.
    pub name: String,
    /// Base URL of the endpoint (http/https).
    pub base_url: String,
    /// Per-endpoint host allowlist, unioned with the operator
    /// `[agents.metrics].allowlist` at query time.
    #[serde(default)]
    pub host_allowlist: Vec<String>,
    /// PEM client certificate. Omitted on update = keep the saved
    /// value; explicit empty string = clear it. Never logged.
    #[serde(default)]
    pub client_cert: Option<String>,
    /// PEM client private key — the actual secret. Same omit/empty
    /// semantics as `client_cert`. Never logged, never echoed.
    #[serde(default)]
    pub client_key: Option<String>,
    /// PEM custom CA certificate. Same omit/empty semantics.
    #[serde(default)]
    pub ca_cert: Option<String>,
}

/// `GET …/endpoints` response. Rows carry presence booleans only —
/// never the PEM material (AGENTS.md §6).
#[derive(Debug, Serialize)]
pub struct EndpointsResponse {
    pub endpoints: Vec<Value>,
    pub default_endpoint: String,
}

/// `POST …/endpoints` success response.
#[derive(Debug, Serialize)]
pub struct UpsertEndpointResponse {
    pub ok: bool,
    pub endpoint: Value,
    /// `true` when an existing entry with the same name was
    /// replaced, `false` when a new one was added.
    pub updated: bool,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

fn error_response(status: StatusCode, message: String) -> Response {
    (status, Json(ErrorBody { error: message })).into_response()
}

/// One `auth_events` row per endpoints-endpoint call. Kind prefix
/// `metrics_endpoint_{add,update,delete,list}`. Carries endpoint
/// NAMES only — never PEM material (AGENTS.md §6).
fn write_endpoints_audit(
    store: &nagent_db::Db,
    user_id: Uuid,
    action: &str,
    outcome: ProbeOutcome,
) {
    store.admin().events.record(NewAuthEvent {
        user_id: Some(user_id),
        kind: format!("metrics_endpoint_{action}_{}", outcome.as_str()),
        provider: "metrics".to_string(),
        target_service: Some("metrics".to_string()),
        ip: None,
        user_agent: None,
    });
}

/// Read + decrypt one raw `metrics` vault field.
// `Response` is axum's error carrier and is large by design; boxing
// would ripple through every handler's `Ok(resp)` arm for no runtime
// gain on a cold error path (same rule as `vault_field` in
// github_accounts.rs).
#[allow(clippy::result_large_err)]
async fn vault_field(
    state: &MetricsEndpointsState,
    user_id: Uuid,
    field: &str,
) -> Result<Option<SecretString>, Response> {
    let Ok(row) = state
        .store
        .for_user(user_id)
        .credentials()
        .fetch("metrics", field)
        .await
    else {
        return Ok(None);
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let plaintext = decrypt_row(&state.key, &row).map_err(|e| {
        tracing::warn!(user = %user_id, field, error = %e, "metrics endpoints: vault decrypt failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to decrypt the metrics credentials (the credentials key may have been \
             rotated); re-save the endpoints in Settings → Integrations"
                .into(),
        )
    })?;
    Ok(Some(plaintext))
}

/// Parse the `metrics.endpoints` blob (missing/empty → empty list).
#[allow(clippy::result_large_err)]
async fn vault_endpoint_defs(
    state: &MetricsEndpointsState,
    user_id: Uuid,
) -> Result<Vec<EndpointDef>, Response> {
    match vault_field(state, user_id, "endpoints").await? {
        None => Ok(Vec::new()),
        Some(blob) => parse_endpoints(blob.expose_secret(), state.max_endpoints)
            .map_err(|e| error_response(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

/// The saved `default_endpoint` name (`"default"` when unset).
async fn vault_default_endpoint(state: &MetricsEndpointsState, user_id: Uuid) -> String {
    match vault_field(state, user_id, "default_endpoint").await {
        Ok(Some(v)) => {
            let s = v.expose_secret().trim().to_string();
            if s.is_empty() {
                DEFAULT_ENDPOINT_NAME.to_string()
            } else {
                s
            }
        }
        _ => DEFAULT_ENDPOINT_NAME.to_string(),
    }
}

/// Persist the `endpoints` blob, carrying every other `metrics`
/// field's ciphertext over verbatim (the DB upsert replaces all rows
/// of the service — same rule as the generic PUT and the GitHub
/// accounts blob).
#[allow(clippy::result_large_err)]
async fn write_endpoints_blob(
    state: &MetricsEndpointsState,
    user_id: Uuid,
    blob: &str,
) -> Result<(), Response> {
    let creds = state.store.for_user(user_id).credentials();
    let keys = creds.list_field_keys("metrics").await.map_err(|e| {
        tracing::warn!(user = %user_id, error = %e, "metrics endpoints: list_field_keys failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read the metrics credentials from the vault".into(),
        )
    })?;
    let mut rows: Vec<(String, Vec<u8>, Vec<u8>)> = Vec::with_capacity(keys.len());
    for key in keys {
        if key == "endpoints" {
            continue;
        }
        if let Ok(Some(row)) = creds.fetch("metrics", &key).await {
            rows.push((key, row.nonce, row.ciphertext));
        }
    }
    let sealed = encrypt(&state.key, blob).map_err(|e| {
        tracing::warn!(user = %user_id, error = %e, "metrics endpoints: encrypt failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to encrypt the endpoints blob".into(),
        )
    })?;
    rows.push(("endpoints".to_string(), sealed.nonce, sealed.ciphertext));
    creds.upsert("metrics", &rows).await.map_err(|e| {
        tracing::warn!(user = %user_id, error = %e, "metrics endpoints: upsert failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to persist the metrics endpoints".into(),
        )
    })?;
    Ok(())
}

/// Merge one request body into the existing parsed defs. Returns the
/// updated list and whether the entry replaced an existing one.
/// Omitted cert fields PRESERVE the saved value; an explicit empty
/// string clears the field (same update semantics as the GitHub
/// accounts POST, extended to the PEM trio).
fn upsert_def(
    defs: &[EndpointDef],
    name: &str,
    base_url: &str,
    host_allowlist: &[String],
    client_cert: Option<&str>,
    client_key: Option<&str>,
    ca_cert: Option<&str>,
) -> (Vec<EndpointDef>, bool) {
    let existing = defs.iter().find(|d| d.name == name).cloned();
    let updated = existing.is_some();
    let pick = |new: Option<&str>, old: Option<&SecretString>| -> Option<SecretString> {
        match new {
            None => old.cloned(),
            Some(v) => {
                let trimmed = v.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(SecretString::from(trimmed.to_string()))
                }
            }
        }
    };
    let base = existing.unwrap_or(EndpointDef {
        name: String::new(),
        base_url: String::new(),
        host_allowlist: Vec::new(),
        client_cert: None,
        client_key: None,
        ca_cert: None,
    });
    let entry = EndpointDef {
        name: name.to_string(),
        base_url: base_url.to_string(),
        host_allowlist: host_allowlist
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .map(str::to_string)
            .collect(),
        client_cert: pick(client_cert, base.client_cert.as_ref()),
        client_key: pick(client_key, base.client_key.as_ref()),
        ca_cert: pick(ca_cert, base.ca_cert.as_ref()),
    };
    let mut out = defs.to_vec();
    out.retain(|d| d.name != name);
    out.push(entry);
    (out, updated)
}

/// `GET /api/integrations/metrics/endpoints` — material-free endpoint
/// list + the saved default endpoint name.
pub async fn list_endpoints(
    State(state): State<MetricsEndpointsState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let default_name = vault_default_endpoint(&state, user.id).await;
    let endpoints: Vec<Value> = match vault_endpoint_defs(&state, user.id).await {
        Ok(defs) => defs.iter().map(endpoint_meta).collect(),
        Err(resp) => {
            let _ = resp;
            return Err(AuthError::BadRequest(
                "the saved metrics.endpoints blob is invalid; re-add the endpoints".into(),
            ));
        }
    };
    write_endpoints_audit(&state.store, user.id, "list", ProbeOutcome::Ok);
    Ok(Json(EndpointsResponse {
        endpoints,
        default_endpoint: default_name,
    })
    .into_response())
}

/// `POST /api/integrations/metrics/endpoints` — add or update one
/// named endpoint. CSRF-protected.
pub async fn upsert_endpoint(
    State(state): State<MetricsEndpointsState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<UpsertEndpointBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = body.name.trim().to_string();
    if !valid_endpoint_name(&name) {
        write_endpoints_audit(&state.store, user.id, "add", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid endpoint name `{name}` (charset [a-z0-9][a-z0-9-_]{{0,31}}; \
                 `\"default\"` is reserved — the default endpoint is the base URL field)"
            ),
        ));
    }
    let base_url = body.base_url.trim().to_string();
    match url::Url::parse(&base_url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => {}
        _ => {
            write_endpoints_audit(&state.store, user.id, "add", ProbeOutcome::BadRequest);
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                "`base_url` must be an absolute http(s) URL".into(),
            ));
        }
    }
    let defs = match vault_endpoint_defs(&state, user.id).await {
        Ok(defs) => defs,
        Err(resp) => return Ok(resp),
    };
    let updated = defs.iter().any(|d| d.name == name);
    if !updated && defs.len() >= state.max_endpoints {
        write_endpoints_audit(&state.store, user.id, "add", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!(
                "max_endpoints ({}) reached; remove an endpoint before adding another",
                state.max_endpoints
            ),
        ));
    }
    let (defs, updated) = upsert_def(
        &defs,
        &name,
        &base_url,
        &body.host_allowlist,
        body.client_cert.as_deref(),
        body.client_key.as_deref(),
        body.ca_cert.as_deref(),
    );
    let blob = serialize_endpoints(&defs);
    if let Err(resp) = write_endpoints_blob(&state, user.id, &blob).await {
        let action = if updated { "update" } else { "add" };
        write_endpoints_audit(&state.store, user.id, action, ProbeOutcome::UpstreamError);
        return Ok(resp);
    }
    let action = if updated { "update" } else { "add" };
    write_endpoints_audit(&state.store, user.id, action, ProbeOutcome::Ok);
    let row = defs
        .iter()
        .find(|d| d.name == name)
        .map(endpoint_meta)
        .unwrap_or(Value::Null);
    Ok((
        StatusCode::OK,
        Json(UpsertEndpointResponse {
            ok: true,
            endpoint: row,
            updated,
        }),
    )
        .into_response())
}

/// `DELETE /api/integrations/metrics/endpoints/{name}` — remove one
/// named endpoint. CSRF-protected. Refuses the current
/// `default_endpoint` (repoint first).
pub async fn delete_endpoint(
    State(state): State<MetricsEndpointsState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(name): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = name.trim().to_string();
    if name == DEFAULT_ENDPOINT_NAME {
        write_endpoints_audit(&state.store, user.id, "delete", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            "the default endpoint is the `base_url` field of the main form and cannot be \
             deleted here"
                .into(),
        ));
    }
    let default_name = vault_default_endpoint(&state, user.id).await;
    if name == default_name {
        write_endpoints_audit(&state.store, user.id, "delete", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!(
                "`{name}` is the current default endpoint; pick another default endpoint \
                 before deleting it"
            ),
        ));
    }
    let mut defs = match vault_endpoint_defs(&state, user.id).await {
        Ok(defs) => defs,
        Err(resp) => return Ok(resp),
    };
    let before = defs.len();
    defs.retain(|d| d.name != name);
    if defs.len() == before {
        write_endpoints_audit(&state.store, user.id, "delete", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::NOT_FOUND,
            format!("unknown metrics endpoint `{name}`"),
        ));
    }
    let blob = serialize_endpoints(&defs);
    if let Err(resp) = write_endpoints_blob(&state, user.id, &blob).await {
        write_endpoints_audit(&state.store, user.id, "delete", ProbeOutcome::UpstreamError);
        return Ok(resp);
    }
    write_endpoints_audit(&state.store, user.id, "delete", ProbeOutcome::Ok);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Build the endpoints router subtree. Feature-gated on
/// `metrics-agent` at the call site, mounted inside the
/// auth-protected subtree next to the other integration routes.
pub fn build_metrics_endpoints_router(
    state: Arc<crate::AppState>,
) -> axum::Router<Arc<crate::AppState>> {
    // Same graceful guard as the other integration routers: without
    // auth / a credential resolver there is no vault to read.
    let Some(auth) = state.auth.as_ref() else {
        return axum::Router::new();
    };
    if auth.credential_resolver.is_none() {
        return axum::Router::new();
    }
    let endpoints_state = MetricsEndpointsState {
        store: auth.store.clone(),
        key: state.credential_encryption_key(),
        max_endpoints: state.config.agents.metrics.max_endpoints,
    };
    axum::Router::new()
        .route(
            "/api/integrations/metrics/endpoints",
            axum::routing::get(list_endpoints).post(upsert_endpoint),
        )
        .route(
            "/api/integrations/metrics/endpoints/{name}",
            axum::routing::delete(delete_endpoint),
        )
        .with_state(endpoints_state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_body_shape_has_no_material_field() {
        // AGENTS.md §6: the error JSON has a single `error`
        // string; nothing else may be added without review.
        let body = ErrorBody {
            error: "invalid endpoint name".into(),
        };
        let s = serde_json::to_string(&body).unwrap();
        assert!(s.contains("error"));
        assert!(!s.contains("client_key"));
    }

    #[test]
    fn endpoint_row_serializes_without_pem_material() {
        let def = EndpointDef {
            name: "prod".into(),
            base_url: "https://vm.example.com".into(),
            host_allowlist: vec!["vm.example.com".into()],
            client_cert: Some(SecretString::from("PEM-CERT".to_string())),
            client_key: Some(SecretString::from("PEM-KEY".to_string())),
            ca_cert: None,
        };
        let s = serde_json::to_string(&endpoint_meta(&def)).unwrap();
        assert!(s.contains("prod") && s.contains("has_client_key\":true"));
        assert!(
            !s.contains("PEM-CERT") && !s.contains("PEM-KEY"),
            "no PEM material may appear in the row; got {s}"
        );
    }

    #[test]
    fn upsert_preserves_omitted_cert_and_clears_explicit_empty() {
        let existing = EndpointDef {
            name: "prod".into(),
            base_url: "https://old.example.com".into(),
            host_allowlist: vec![],
            client_cert: Some(SecretString::from("CERT".to_string())),
            client_key: Some(SecretString::from("KEY".to_string())),
            ca_cert: Some(SecretString::from("CA".to_string())),
        };
        let defs = vec![existing];
        // Omitted (None) cert fields preserve the saved values.
        let (out, updated) = upsert_def(
            &defs,
            "prod",
            "https://new.example.com",
            &[],
            None,
            None,
            None,
        );
        assert!(updated);
        assert_eq!(out[0].base_url, "https://new.example.com");
        assert!(out[0].client_key.is_some());
        assert!(out[0].client_cert.is_some());
        assert!(out[0].ca_cert.is_some());
        // Explicit empty string clears the field.
        let (out, _) = upsert_def(
            &defs,
            "prod",
            "https://new.example.com",
            &[],
            Some(""),
            None,
            None,
        );
        assert!(out[0].client_cert.is_none());
        assert!(out[0].client_key.is_some());
    }
}

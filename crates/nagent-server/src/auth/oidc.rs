//! OIDC backend — functional authorization-code + PKCE flow.
//!
//! `GET /api/auth/login/oidc/start` kicks off the flow (redirects to
//! the IdP's authorization endpoint with a fresh PKCE challenge);
//! `GET /api/auth/login/oidc/callback` exchanges the authorization
//! code, verifies the ID token (signature against the IdP's JWKS,
//! `iss` / `aud` / `exp` / `nonce`), resolves or auto-provisions the
//! local user, mints a session cookie and redirects to `/`.
//!
//! Supports Dex, Keycloak, Authentik, Zitadel and any OIDC-compliant
//! IdP: discovery happens once at boot
//! (`<issuer>/.well-known/openid-configuration` + its JWKS), so no
//! IdP-specific code paths exist. The in-flight PKCE verifier / nonce
//! / CSRF token live in a short-lived, in-memory store keyed by the
//! `state` parameter (single instance; a restart or a second instance
//! behind a load balancer without sticky sessions simply restarts the
//! login — the failure mode is a re-auth, never a wrong identity).
//!
//! AGENTS.md §6: no ID token, access token or session token is ever
//! logged or echoed — the audit rows and log lines carry only user
//! ids, emails and outcome labels.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Query, State};
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Redirect, Response};
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::error::{AuthError, require_admin_store_from_auth, require_oidc_state_from_auth};
use crate::auth::session::{self, AuthUser};
use nagent_db::NewAuthEvent;

/// Mirrors `crate::config::AuthOidcConfig` so the OIDC handlers
/// can run unit tests without depending on the live config. Tests
/// construct an `OidcState` directly; production wires it via
/// [`build_state`] in `app::build_app`.
#[derive(Clone, Debug)]
pub struct OidcConfig {
    pub auto_provision: bool,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
    pub required_groups: Vec<String>,
    pub role_claim: String,
    pub redirect_url: String,
}

impl OidcConfig {
    pub fn is_valid(&self) -> bool {
        !self.issuer.is_empty() && !self.client_id.is_empty() && !self.redirect_url.is_empty()
    }
}

/// How long an in-flight authorization (PKCE verifier + nonce + CSRF
/// token) stays valid. A user who dawdles on the IdP's login page
/// past the TTL restarts at `/start` — the IdP may have expired the
/// code anyway.
const PENDING_TTL: Duration = Duration::from_secs(600);

/// One in-flight authorization attempt.
#[derive(Debug)]
struct PendingOidcAuth {
    pkce_verifier: PkceCodeVerifier,
    nonce: Nonce,
    created_at: Instant,
}

/// Short-lived, in-memory store of in-flight OIDC authorizations,
/// keyed by the CSRF token (the `state` parameter the IdP echoes
/// back on the callback). `take` removes the entry — a callback can
/// never be replayed against the same state.
pub struct PendingOidcStates {
    inner: Mutex<HashMap<String, PendingOidcAuth>>,
    ttl: Duration,
}

impl Default for PendingOidcStates {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl: PENDING_TTL,
        }
    }
}

impl PendingOidcStates {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test-only constructor with a custom TTL (the expiry tests
    /// cannot wait out the production 10 minutes).
    #[cfg(test)]
    fn with_ttl(ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Store an in-flight authorization, pruning expired entries as
    /// it goes (abandoned `/start` calls must not accumulate).
    fn insert(&self, state: String, pkce_verifier: PkceCodeVerifier, nonce: Nonce) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        guard.retain(|_, v| now.duration_since(v.created_at) < self.ttl);
        guard.insert(
            state,
            PendingOidcAuth {
                pkce_verifier,
                nonce,
                created_at: now,
            },
        );
    }

    /// Consume the entry for `state`. Returns `None` when unknown or
    /// expired.
    fn take(&self, state: &str) -> Option<PendingOidcAuth> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.remove(state)?;
        if Instant::now().duration_since(entry.created_at) >= self.ttl {
            None
        } else {
            Some(entry)
        }
    }

    /// Number of in-flight entries (Debug + tests).
    fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }
}

impl std::fmt::Debug for PendingOidcStates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the PKCE verifier / nonce — they are
        // credential-adjacent (AGENTS.md §6).
        f.debug_struct("PendingOidcStates")
            .field("entries", &self.len())
            .finish()
    }
}

/// Pre-resolved OIDC client + endpoints + the in-flight state store.
/// The application router stores this in `AppState.auth.oidc` and
/// passes it through to the handlers via `State<AuthState>`.
///
/// The `client` marker parameters are the ones
/// `CoreClient::from_provider_metadata` produces: the authorization
/// endpoint is set (discovery found it), the token + userinfo
/// endpoints are "maybe set" (discovery found them; the type system
/// only guarantees it after `from_provider_metadata`).
#[derive(Clone, Debug)]
pub struct OidcState {
    pub cfg: Arc<OidcConfig>,
    pub client: CoreClient<
        EndpointSet,
        EndpointNotSet,
        EndpointNotSet,
        EndpointNotSet,
        EndpointMaybeSet,
        EndpointMaybeSet,
    >,
    pub provider_metadata: CoreProviderMetadata,
    /// Discovery + token-exchange HTTP client. Redirects are disabled
    /// (the openidconnect SSRF guidance) — the IdP endpoints are
    /// operator-configured and answer directly.
    pub http: reqwest::Client,
    pub pending: Arc<PendingOidcStates>,
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    /// Authorization code. Absent on the IdP's error redirect.
    pub code: Option<String>,
    /// The CSRF token echoed back by the IdP.
    pub state: String,
    /// IdP-side error (`access_denied`, …) on the error redirect.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OidcLoginResponse {
    pub user: AuthUser,
    pub session_id: Uuid,
}

/// `GET /api/auth/login/oidc/start` — kick off the authorization-code
/// and PKCE flow: store the verifier / nonce under a fresh CSRF token,
/// then redirect the browser to the IdP.
pub async fn start_handler(State(state): State<crate::AuthState>) -> Result<Response, AuthError> {
    let oidc = require_oidc_state_from_auth(&state)?;
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let (auth_url, csrf_token, nonce) = oidc
        .client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scopes(
            oidc.cfg
                .scopes
                .iter()
                // The client adds `openid` automatically; echoing it
                // back would duplicate the scope parameter.
                .filter(|s| s.as_str() != "openid")
                .map(|s| Scope::new(s.clone())),
        )
        .set_pkce_challenge(pkce_challenge)
        .url();
    oidc.pending
        .insert(csrf_token.into_secret(), pkce_verifier, nonce);
    Ok(Redirect::temporary(auth_url.as_str()).into_response())
}

/// `GET /api/auth/login/oidc/callback` — verify, exchange, provision,
/// mint the session, redirect to `/`.
pub async fn callback_handler(
    State(state): State<crate::AuthState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    Query(q): Query<CallbackQuery>,
) -> Result<Response, AuthError> {
    let oidc = require_oidc_state_from_auth(&state)?;
    let ip = addr.ip();
    let admin = require_admin_store_from_auth(&state)?;

    // The IdP redirects back with `?error=…&state=…` when the user
    // denied consent or the request was malformed on their side.
    if let Some(error) = q.error.as_deref() {
        let detail = q.error_description.as_deref().unwrap_or(error);
        tracing::warn!(
            event = "auth.oidc.callback",
            outcome = "idp_error",
            error,
            ip = %ip,
            "OIDC IdP returned an error"
        );
        admin
            .events
            .record(NewAuthEvent::auth(None, "login_fail", "oidc"));
        return Err(AuthError::BadRequest(format!(
            "the identity provider rejected the login: {detail}"
        )));
    }
    let code = q
        .code
        .as_deref()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| AuthError::BadRequest("missing authorization code".into()))?;

    // Consume the pending authorization (single-use: `take` removes
    // it, so a captured callback URL cannot be replayed).
    let pending = oidc.pending.take(&q.state).ok_or_else(|| {
        AuthError::BadRequest("unknown or expired OIDC state — restart the login flow".into())
    })?;

    // Exchange the code for tokens (PKCE verifier proves this server
    // started the flow). The `MaybeSet` client returns the builder
    // behind a `Result` — the token endpoint was resolved at discovery
    // time, so the error branch is a wiring bug, not an IdP condition.
    let token_request = oidc
        .client
        .exchange_code(AuthorizationCode::new(code.to_string()));
    let token_request = token_request
        .map_err(|e| AuthError::Internal(format!("oidc token endpoint not configured: {e}")))?;
    let token_response = token_request
        .set_pkce_verifier(pending.pkce_verifier)
        .request_async(&oidc.http)
        .await
        .map_err(|e| {
            tracing::warn!(
                event = "auth.oidc.callback",
                outcome = "token_exchange_failed",
                error = %e,
                ip = %ip,
                "OIDC token exchange failed"
            );
            AuthError::BadGateway("token exchange with the identity provider failed".into())
        })?;

    let id_token = token_response.id_token().ok_or_else(|| {
        AuthError::BadGateway("the identity provider returned no id_token".into())
    })?;

    // Signature (JWKS), `iss`, `aud`, `exp` and the nonce are verified
    // here; the nonce comparison binds the ID token to THIS start.
    let claims = id_token
        .claims(&oidc.client.id_token_verifier(), &pending.nonce)
        .map_err(|e| {
            tracing::warn!(
                event = "auth.oidc.callback",
                outcome = "id_token_invalid",
                error = %e,
                ip = %ip,
                "OIDC id_token verification failed"
            );
            AuthError::BadGateway("id_token verification failed".into())
        })?;

    let email = claims
        .email()
        .map(|e| e.as_str().to_string())
        .filter(|e| !e.is_empty())
        .ok_or_else(|| {
            AuthError::BadGateway("the identity provider returned no email claim".into())
        })?;

    // Custom claims (`groups` via `role_claim`) and the display name
    // are not part of the typed OIDC claim set — read them from the
    // raw payload segment. Safe: the signature was verified above, so
    // the payload is the IdP's attestation.
    let raw = id_token.to_string();
    let display_name = raw_payload_field(&raw, "name")
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| email.clone());
    let groups = extract_claim_strings(&raw, &oidc.cfg.role_claim);

    // Group allow-list: the user must hold at least one of the
    // required groups (README: "group allow-list").
    if !oidc.cfg.required_groups.is_empty()
        && !groups
            .iter()
            .any(|g| oidc.cfg.required_groups.iter().any(|r| r == g))
    {
        tracing::warn!(
            event = "auth.oidc.callback",
            outcome = "groups_denied",
            email = %email,
            ip = %ip,
            "OIDC user failed the required-groups check"
        );
        admin
            .events
            .record(NewAuthEvent::auth(None, "login_fail", "oidc"));
        return Err(AuthError::Forbidden);
    }

    // Resolve or auto-provision the local user. The `provider` column
    // is a label, not a unique constraint: an existing local user may
    // log in via OIDC (and vice versa) without the row being touched.
    let user = match admin.users.get_by_email(&email).await? {
        Some(u) => u,
        None => {
            if !oidc.cfg.auto_provision {
                tracing::warn!(
                    event = "auth.oidc.callback",
                    outcome = "unknown_user",
                    email = %email,
                    ip = %ip,
                    "OIDC login refused: auto-provisioning is off"
                );
                admin
                    .events
                    .record(NewAuthEvent::auth(None, "login_fail", "oidc"));
                return Err(AuthError::Forbidden);
            }
            let provider = format!("oidc:{}", oidc.cfg.issuer);
            let id = admin
                .users
                .create(&email, &display_name, &provider, None)
                .await?;
            admin
                .users
                .get_by_id(id)
                .await?
                .ok_or_else(|| AuthError::Internal("user vanished after provisioning".into()))?
        }
    };

    // Mint the session exactly like the password backend does.
    let ttl = Duration::from_secs((state.cfg.session_ttl_days as u64) * 24 * 60 * 60);
    let mut session = admin
        .sessions
        .create(user.id, ttl, Some(&ip.to_string()), None)
        .await?;
    let session_token = session
        .take_plaintext_token()
        .ok_or_else(|| AuthError::Internal("create_session did not mint a token".into()))?;

    tracing::info!(
        event = "auth.oidc.callback",
        outcome = "ok",
        email = %user.email,
        user_id = %user.id,
        ip = %ip,
        "OIDC login ok"
    );
    admin
        .events
        .record(NewAuthEvent::auth(Some(user.id), "login_ok", "oidc"));

    let cookie = session::build_set_cookie(
        state.cfg.cookie_name(),
        &session_token,
        state.cfg.cookie_secure(),
        ttl.as_secs() as i64,
    );
    let mut response = Redirect::temporary("/").into_response();
    response.headers_mut().insert(
        SET_COOKIE,
        cookie
            .parse()
            .map_err(|e: axum::http::header::InvalidHeaderValue| {
                AuthError::Internal(format!("set-cookie parse: {e}"))
            })?,
    );
    Ok(response)
}

/// Decode the payload segment of a (already signature-verified) JWT
/// and look up `field`. Returns `None` on any parse failure — the
/// caller treats a missing field as "not provided".
fn raw_payload_field(token_string: &str, field: &str) -> Option<serde_json::Value> {
    let payload = token_string.split('.').nth(1)?;
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value.get(field).cloned()
}

/// Extract a claim that is either a JSON array of strings or a
/// space-separated string (Keycloak's default `groups` formatter
/// emits the latter) into a `Vec<String>`.
fn extract_claim_strings(token_string: &str, claim: &str) -> Vec<String> {
    match raw_payload_field(token_string, claim) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

/// Build an `OidcState` from the runtime config: fetch the discovery
/// document + JWKS from the issuer, then assemble the client. Returns
/// `Err` when OIDC is not enabled or discovery fails — `app::build_app`
/// degrades to "routes not mounted" on the error (the server still
/// boots; the other backends are unaffected).
pub async fn build_state(
    store: nagent_db::Db,
    cfg: Arc<crate::config::Config>,
) -> Result<OidcState, AuthError> {
    // User lookup / auto-provisioning happens in the callback handler
    // through `AuthState.store`; the state itself needs no DB handle.
    let _ = store;
    let auth = &cfg.auth.oidc;
    if !cfg.auth.enabled
        || !cfg
            .auth
            .backends
            .contains(&crate::config::AuthBackendKind::Oidc)
        || auth.issuer.is_empty()
    {
        return Err(AuthError::Internal(
            "OIDC backend is not enabled (auth.backends must contain `oidc` \
             and [auth.oidc].issuer must be set)"
                .into(),
        ));
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        // Never follow redirects on the discovery / token path
        // (openidconnect SSRF guidance).
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AuthError::Internal(format!("oidc http client: {e}")))?;
    let issuer = IssuerUrl::new(auth.issuer.clone()).map_err(|e| {
        AuthError::Internal(format!(
            "oidc issuer `{}` is not a valid URL: {e}",
            auth.issuer
        ))
    })?;
    let provider_metadata = CoreProviderMetadata::discover_async(issuer, &http)
        .await
        .map_err(|e| {
            tracing::warn!(
                issuer = %auth.issuer,
                error = %e,
                "OIDC discovery failed; the backend stays disabled"
            );
            AuthError::Internal(format!("oidc discovery: {e}"))
        })?;
    let client = CoreClient::from_provider_metadata(
        provider_metadata.clone(),
        ClientId::new(auth.client_id.clone()),
        auth.client_secret.clone().map(ClientSecret::new),
    )
    .set_redirect_uri(
        RedirectUrl::new(format!(
            "{}/api/auth/login/oidc/callback",
            cfg.auth.public_url.trim_end_matches('/')
        ))
        .map_err(|e| AuthError::Internal(format!("oidc redirect url: {e}")))?,
    );
    Ok(OidcState {
        cfg: Arc::new(OidcConfig {
            auto_provision: auth.auto_provision,
            issuer: auth.issuer.clone(),
            client_id: auth.client_id.clone(),
            client_secret: auth.client_secret.clone(),
            scopes: auth.scopes.clone(),
            required_groups: auth.required_groups.clone(),
            role_claim: auth.role_claim.clone(),
            redirect_url: format!(
                "{}/api/auth/login/oidc/callback",
                cfg.auth.public_url.trim_end_matches('/')
            ),
        }),
        client,
        provider_metadata,
        http,
        pending: Arc::new(PendingOidcStates::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ----------------------------------------------------------------
    // Pending-state store
    // ----------------------------------------------------------------

    #[test]
    fn pending_store_insert_take_is_single_use() {
        let store = PendingOidcStates::new();
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let _ = challenge;
        store.insert("csrf-1".to_string(), verifier, Nonce::new_random());
        assert_eq!(store.len(), 1);
        // First take succeeds...
        assert!(store.take("csrf-1").is_some());
        // ...the entry is gone: a replayed callback finds nothing.
        assert!(store.take("csrf-1").is_none());
        assert!(store.take("never-issued").is_none());
    }

    #[test]
    fn pending_store_expires_entries() {
        let store = PendingOidcStates::with_ttl(Duration::from_millis(60));
        store.insert(
            "csrf-1".to_string(),
            PkceCodeVerifier::new("v".repeat(43)),
            Nonce::new_random(),
        );
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            store.take("csrf-1").is_none(),
            "expired entry must not resolve"
        );
    }

    #[test]
    fn pending_store_prunes_expired_on_insert() {
        let store = PendingOidcStates::with_ttl(Duration::from_millis(40));
        store.insert(
            "old".to_string(),
            PkceCodeVerifier::new("v".repeat(43)),
            Nonce::new_random(),
        );
        std::thread::sleep(Duration::from_millis(60));
        store.insert(
            "new".to_string(),
            PkceCodeVerifier::new("v".repeat(43)),
            Nonce::new_random(),
        );
        assert_eq!(store.len(), 1, "the expired entry must be pruned");
        assert!(store.take("new").is_some());
    }

    #[test]
    fn pkce_challenge_is_random_and_verifier_distinct() {
        let (c1, v1) = PkceCodeChallenge::new_random_sha256();
        let (c2, _v2) = PkceCodeChallenge::new_random_sha256();
        assert_ne!(c1.as_str(), c2.as_str(), "challenges must be random");
        assert_ne!(
            v1.into_secret(),
            c1.as_str().to_string(),
            "the verifier is the secret counterpart of the challenge"
        );
    }

    // ----------------------------------------------------------------
    // Raw-payload claim extraction
    // ----------------------------------------------------------------

    /// Build a fake (unsigned, structurally valid) JWT with the given
    /// payload — enough to exercise the payload-segment decoding.
    fn fake_jwt(payload: serde_json::Value) -> String {
        use base64::Engine as _;
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{header}.{body}.signature")
    }

    #[test]
    fn extract_groups_accepts_array_form() {
        let jwt = fake_jwt(serde_json::json!({ "groups": ["admins", "devs"] }));
        assert_eq!(
            extract_claim_strings(&jwt, "groups"),
            vec!["admins", "devs"]
        );
    }

    #[test]
    fn extract_groups_accepts_space_separated_form() {
        // Keycloak's default `groups` formatter emits one space-
        // separated string.
        let jwt = fake_jwt(serde_json::json!({ "groups": "/admins /devs" }));
        assert_eq!(
            extract_claim_strings(&jwt, "groups"),
            vec!["/admins", "/devs"]
        );
    }

    #[test]
    fn extract_groups_missing_or_malformed_is_empty() {
        let jwt = fake_jwt(serde_json::json!({ "sub": "123" }));
        assert!(extract_claim_strings(&jwt, "groups").is_empty());
        assert!(extract_claim_strings("not-a-jwt", "groups").is_empty());
        assert!(extract_claim_strings("", "groups").is_empty());
        let wrong_type = fake_jwt(serde_json::json!({ "groups": 42 }));
        assert!(extract_claim_strings(&wrong_type, "groups").is_empty());
    }

    #[test]
    fn raw_payload_field_reads_strings() {
        let jwt = fake_jwt(serde_json::json!({ "name": "Ada Lovelace" }));
        assert_eq!(
            raw_payload_field(&jwt, "name").and_then(|v| v.as_str().map(str::to_string)),
            Some("Ada Lovelace".to_string())
        );
        assert!(raw_payload_field(&jwt, "missing").is_none());
    }

    // ----------------------------------------------------------------
    // Group allow-list decision
    // ----------------------------------------------------------------

    /// The required-groups check is "hold at least one of the
    /// required groups"; an empty allow-list restricts nobody.
    fn groups_allowed(user_groups: &[String], required: &[String]) -> bool {
        required.is_empty() || user_groups.iter().any(|g| required.iter().any(|r| r == g))
    }

    #[test]
    fn required_groups_semantics() {
        assert!(
            groups_allowed(&[], &[]),
            "empty allow-list = no restriction"
        );
        assert!(groups_allowed(
            &["admins".to_string()],
            &["admins".to_string(), "devs".to_string()]
        ));
        assert!(!groups_allowed(
            &["users".to_string()],
            &["admins".to_string(), "devs".to_string()]
        ));
        assert!(!groups_allowed(&[], &["admins".to_string()]));
    }

    // ----------------------------------------------------------------
    // build_state gating
    // ----------------------------------------------------------------

    /// In-memory sqlite store + config with auth enabled but OIDC
    /// absent from the backend list — `build_state` must refuse
    /// before any discovery round-trip. (The "issuer is empty" branch
    /// is unreachable from a valid `Config`: `AuthConfig` rejects an
    /// enabled-OIDC-without-issuer at parse time.)
    async fn oidc_disabled_store_and_config() -> (nagent_db::Db, Arc<crate::config::Config>) {
        let toml: crate::config_file::TomlConfig = toml::from_str(
            r#"
                [auth]
                enabled = true
                backends = ["local"]

                [auth.db]
                backend = "sqlite"
                url = "sqlite://file:placeholder?mode=memory&cache=shared"
            "#,
        )
        .expect("TOML must parse");
        let mut cfg =
            crate::config::Config::from_env_with_toml(Some(&toml)).expect("default config");
        cfg.auth.db.backend = "sqlite".into();
        cfg.auth.db.url = format!(
            "sqlite://file:test_oidc_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        cfg.auth.db.max_connections = 1;
        let cfg = Arc::new(cfg);
        let opts: nagent_db::DbOptions = (&cfg.auth).into();
        let store = nagent_db::Db::connect(&opts)
            .await
            .expect("store must connect");
        (store, cfg)
    }

    #[tokio::test]
    async fn build_state_refuses_when_oidc_not_enabled() {
        let (store, cfg) = oidc_disabled_store_and_config().await;
        let err = build_state(store, cfg).await.unwrap_err();
        assert!(matches!(err, AuthError::Internal(_)), "{err:?}");
    }

    // ----------------------------------------------------------------
    // Mock IdP + full login round-trip
    // ----------------------------------------------------------------
    //
    // The mock speaks the smallest OIDC surface that exercises the
    // real code paths: discovery document + JWKS + token endpoint.
    // ID tokens are signed HS256 with a symmetric key exposed in the
    // JWKS (`kty: "oct"`) — openidconnect verifies exactly that shape,
    // and it avoids RSA keygen in tests. The flow under test is the
    // production one: `build_state` (real discovery HTTP round-trip),
    // `start_handler` (real PKCE + state storage), `callback_handler`
    // (real code exchange + ID-token verification + auto-provision +
    // session cookie).

    /// The HS256 secret shared by the mock IdP's JWKS and its token
    /// signer (32 bytes — the HMAC key).
    const MOCK_IDP_SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";
    const MOCK_CLIENT_ID: &str = "nagent-test-client";
    const MOCK_USER_EMAIL: &str = "ada@example.com";

    /// Outcome of one `/start` → `/callback` round-trip against the
    /// mock IdP. The router is returned so tests can issue additional
    /// requests (e.g. the state-replay check) against the same
    /// in-memory pending store.
    struct RoundTrip {
        store: nagent_db::Db,
        issuer: String,
        start_status: axum::http::StatusCode,
        /// Query parameters of the IdP authorization redirect.
        auth_query: std::collections::HashMap<String, String>,
        callback_status: axum::http::StatusCode,
        callback_location: Option<String>,
        set_cookie: Option<String>,
        router: axum::Router,
    }

    /// Run the full round-trip. `required_groups` / `auto_provision`
    /// parameterise the policy under test.
    async fn run_oidc_round_trip(required_groups: Vec<String>, auto_provision: bool) -> RoundTrip {
        // --- mock IdP ------------------------------------------------
        let nonce_holder: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let issuer = format!("http://{addr}");

        let discovery = {
            let issuer = issuer.clone();
            move || {
                let issuer = issuer.clone();
                async move {
                    axum::Json(serde_json::json!({
                        "issuer": issuer,
                        "authorization_endpoint": format!("{issuer}/authorize"),
                        "token_endpoint": format!("{issuer}/token"),
                        "jwks_uri": format!("{issuer}/jwks"),
                        "response_types_supported": ["code"],
                        "subject_types_supported": ["public"],
                        "id_token_signing_alg_values_supported": ["HS256"],
                        "scopes_supported": ["openid", "email", "profile"],
                        "grant_types_supported": ["authorization_code"],
                        "token_endpoint_auth_methods_supported": [
                            "client_secret_post", "client_secret_basic",
                        ],
                        "claims_supported": ["sub", "email", "name", "groups"],
                    }))
                }
            }
        };
        let jwks = move || {
            use base64::Engine as _;
            let k = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(MOCK_IDP_SECRET);
            async move {
                axum::Json(serde_json::json!({
                    "keys": [{ "kty": "oct", "k": k, "alg": "HS256", "use": "sig" }]
                }))
            }
        };
        let token = {
            let issuer = issuer.clone();
            let nonce_holder = nonce_holder.clone();
            move || {
                let issuer = issuer.clone();
                let nonce_holder = nonce_holder.clone();
                async move {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs() as i64;
                    let claims = serde_json::json!({
                        "iss": issuer,
                        "aud": MOCK_CLIENT_ID,
                        "sub": "mock-subject-1",
                        "exp": now + 300,
                        "iat": now,
                        "nonce": nonce_holder.lock().unwrap().clone().unwrap_or_default(),
                        "email": MOCK_USER_EMAIL,
                        "email_verified": true,
                        "name": "Ada Lovelace",
                        "groups": ["admins", "devs"],
                    });
                    // Per the OIDC spec, HS* id_tokens are keyed by
                    // the client secret (the verifier's symmetric-key
                    // path), not by a JWKS oct key.
                    let id_token = jsonwebtoken::encode(
                        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
                        &claims,
                        &jsonwebtoken::EncodingKey::from_secret(b"mock-client-secret"),
                    )
                    .expect("mock IdP must sign");
                    axum::Json(serde_json::json!({
                        "access_token": "mock-access-token",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "id_token": id_token,
                        "scope": "openid email profile",
                    }))
                }
            }
        };
        let idp = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(discovery),
            )
            .route("/jwks", axum::routing::get(jwks))
            .route("/token", axum::routing::post(token));
        tokio::spawn(async move {
            axum::serve(listener, idp)
                .await
                .expect("mock IdP must serve");
        });

        // --- server config: OIDC backend, per-test policy ------------
        let toml_text = format!(
            r#"
                [auth]
                enabled = true
                backends = ["oidc"]
                public_url = "{issuer}"

                [auth.db]
                backend = "sqlite"
                url = "sqlite://file:placeholder?mode=memory&cache=shared"

                [auth.oidc]
                issuer = "{issuer}"
                client_id = "{MOCK_CLIENT_ID}"
                client_secret = "mock-client-secret"
                auto_provision = {auto_provision}
                scopes = ["openid", "email", "profile"]
                role_claim = "groups"
                required_groups = [{required}]
            "#,
            required = required_groups
                .iter()
                .map(|g| format!("\"{g}\""))
                .collect::<Vec<_>>()
                .join(", "),
        );
        let toml: crate::config_file::TomlConfig =
            toml::from_str(&toml_text).expect("TOML must parse");
        let mut cfg =
            crate::config::Config::from_env_with_toml(Some(&toml)).expect("default config");
        cfg.auth.db.backend = "sqlite".into();
        cfg.auth.db.url = format!(
            "sqlite://file:test_oidc_rt_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        cfg.auth.db.max_connections = 1;
        let cfg = Arc::new(cfg);
        let opts: nagent_db::DbOptions = (&cfg.auth).into();
        let store = nagent_db::Db::connect(&opts)
            .await
            .expect("store must connect");
        store.migrate().await.expect("migrations must apply");

        // --- discovery (real HTTP round-trip against the mock) -------
        let oidc_state = build_state(store.clone(), cfg.clone())
            .await
            .expect("discovery must succeed against the mock IdP");
        let mut auth_state = crate::AuthState::new(store.clone(), cfg.clone());
        auth_state.oidc = Some(oidc_state);

        let router = axum::Router::new()
            .route(
                "/api/auth/login/oidc/start",
                axum::routing::get(start_handler),
            )
            .route(
                "/api/auth/login/oidc/callback",
                axum::routing::get(callback_handler),
            )
            .with_state(auth_state);

        // --- /start ---------------------------------------------------
        use tower::ServiceExt as _;
        let start = router
            .clone()
            .oneshot(
                axum::http::Request::get("/api/auth/login/oidc/start")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let start_status = start.status();
        let location = start
            .headers()
            .get(axum::http::header::LOCATION)
            .expect("start must redirect to the IdP")
            .to_str()
            .expect("location header is ASCII")
            .to_string();
        let auth_url = url::Url::parse(&location).expect("location is a valid URL");
        let auth_query: std::collections::HashMap<String, String> = auth_url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        // The mock token endpoint embeds the nonce the flow started
        // with — feed it from the authorization URL.
        *nonce_holder.lock().unwrap() = Some(auth_query.get("nonce").cloned().unwrap_or_default());

        // --- /callback --------------------------------------------------
        let state_param = auth_query
            .get("state")
            .cloned()
            .expect("authorization URL carries the CSRF state");
        let mut callback_req = axum::http::Request::get(format!(
            "/api/auth/login/oidc/callback?code=mock-code&state={state_param}"
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        callback_req
            .extensions_mut()
            .insert(axum::extract::connect_info::MockConnectInfo::<
                std::net::SocketAddr,
            >(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                4321,
            ))));
        let callback = router.clone().oneshot(callback_req).await.unwrap();
        let callback_status = callback.status();
        let callback_location = callback
            .headers()
            .get(axum::http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let set_cookie = callback
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        RoundTrip {
            store,
            issuer,
            start_status,
            auth_query,
            callback_status,
            callback_location,
            set_cookie,
            router,
        }
    }

    #[tokio::test]
    async fn oidc_full_round_trip_auto_provisions_user() {
        let rt = run_oidc_round_trip(vec![], true).await;
        assert_eq!(rt.start_status, axum::http::StatusCode::TEMPORARY_REDIRECT);
        // The authorization URL carries the PKCE + OIDC parameters.
        assert_eq!(
            rt.auth_query.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            rt.auth_query.get("client_id").map(String::as_str),
            Some(MOCK_CLIENT_ID)
        );
        assert_eq!(
            rt.auth_query
                .get("code_challenge_method")
                .map(String::as_str),
            Some("S256")
        );
        assert!(rt.auth_query.contains_key("code_challenge"));
        assert!(rt.auth_query.contains_key("state"));
        assert!(rt.auth_query.contains_key("nonce"));
        assert!(
            rt.auth_query
                .get("redirect_uri")
                .is_some_and(|u| u.ends_with("/api/auth/login/oidc/callback")),
            "{:?}",
            rt.auth_query
        );

        assert_eq!(
            rt.callback_status,
            axum::http::StatusCode::TEMPORARY_REDIRECT
        );
        assert_eq!(rt.callback_location.as_deref(), Some("/"));
        let cookie = rt.set_cookie.expect("callback must set the session cookie");
        assert!(cookie.contains("nagent_session="), "{cookie}");

        // The user was auto-provisioned under the `oidc:<issuer>` label.
        let user = rt
            .store
            .admin()
            .users
            .get_by_email(MOCK_USER_EMAIL)
            .await
            .expect("user lookup")
            .expect("user auto-provisioned");
        assert_eq!(user.provider, format!("oidc:{}", rt.issuer));
        assert_eq!(user.display_name, "Ada Lovelace");
    }

    #[tokio::test]
    async fn oidc_callback_denies_when_required_groups_missing() {
        // The mock IdP issues `admins`/`devs`; requiring `secret-team`
        // must refuse the login without provisioning anything.
        let rt = run_oidc_round_trip(vec!["secret-team".to_string()], true).await;
        assert_eq!(rt.callback_status, axum::http::StatusCode::FORBIDDEN);
        assert!(rt.set_cookie.is_none());
        assert!(
            rt.store
                .admin()
                .users
                .get_by_email(MOCK_USER_EMAIL)
                .await
                .unwrap()
                .is_none(),
            "a refused login must not provision a user"
        );
    }

    #[tokio::test]
    async fn oidc_callback_replays_of_state_are_refused() {
        // A second callback with the same state must fail: the pending
        // entry is consumed (single-use `take`) on the first callback,
        // so a captured callback URL cannot be replayed.
        let rt = run_oidc_round_trip(vec![], true).await;
        assert_eq!(
            rt.callback_status,
            axum::http::StatusCode::TEMPORARY_REDIRECT
        );

        let state_param = rt.auth_query.get("state").cloned().unwrap();
        use tower::ServiceExt as _;
        let mut replay_req = axum::http::Request::get(format!(
            "/api/auth/login/oidc/callback?code=mock-code&state={state_param}"
        ))
        .body(axum::body::Body::empty())
        .unwrap();
        replay_req
            .extensions_mut()
            .insert(axum::extract::connect_info::MockConnectInfo::<
                std::net::SocketAddr,
            >(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                4322,
            ))));
        let replay = rt.router.oneshot(replay_req).await.unwrap();
        assert_eq!(
            replay.status(),
            axum::http::StatusCode::BAD_REQUEST,
            "the replayed state must be refused"
        );
    }
}

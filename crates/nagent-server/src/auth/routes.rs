//! HTTP routes for the auth subsystem.
//!
//! - `GET  /api/me` — returns the [`AuthUser`] resolved by the
//!   `RequireAuth` middleware. The browser SPA reads this on boot
//!   to decide whether to render the login panel or the chat view.
//! - `GET  /api/me/preferences` — per-user UI preferences (location /
//!   timezone sharing toggles + reply-language picker, formerly held in
//!   `localStorage`).
//! - `PUT  /api/me/preferences` — same shape, CSRF-protected.
//! - `POST /api/me/settings/export` — password-gated settings export
//!   (plan C7): preferences (incl. the privacy toggles), every saved
//!   integration field decrypted from the vault, and the saved
//!   prompts. Used to migrate settings to another instance.
//! - `POST /api/auth/logout` — deletes the current session and
//!   clears the cookie. Requires both the session cookie AND the
//!   matching CSRF token (constant-time compared).
//!
//! The `/api/auth/login/*` and `/api/auth/password/register`
//! routes live in [`crate::auth::password`], [`crate::auth::oidc`]
//! and [`crate::auth::passkey`]; the router wires them all up.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::json;

use crate::auth::AuthUser;
use crate::auth::error::{AuthError, require_admin_store_from_auth, require_auth_store_from_auth};
use crate::auth::login_rate_limit::LoginRateLimitDecision;
use crate::auth::middleware::check_csrf;
use crate::auth::password::verify_password_bounded;
use crate::auth::session;

/// `GET /api/me` — returns the [`AuthUser`] resolved by the
/// `RequireAuth` middleware.
pub async fn me_handler(axum::Extension(user): axum::Extension<AuthUser>) -> Json<AuthUser> {
    Json(user)
}

/// `GET /api/me/preferences` — returns the per-user UI
/// preferences. The shape mirrors the localStorage flags the
/// frontend used to manage client-side, so the migration is a
/// drop-in replacement for `loadLocationEnabled` /
/// `loadTimezoneEnabled`. `reply_language` is serialised as JSON
/// `null` when unset (the "Auto" / match-the-user-input default) so
/// the browser can use a single ternary to distinguish "explicit
/// choice" from "fall back to input language". `additional_instructions`
/// and `temperature` follow the same `null` convention: `null` means
/// "no user-supplied value" / "fall back to the proxy default".
///
/// `memory_enabled` is the opt-in flag for the LLM-driven
/// long-term memory subsystem. Defaults
/// to `false`; flipping it on in Settings → Memory reveals the
/// "Stored memories" list and tells the LLM it may call
/// `memory_store` proactively.
pub async fn get_preferences_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = require_auth_store_from_auth(&state)?;
    let prefs = store.for_user(user.id).preferences().get().await?;
    Ok(Json(json!({
        "share_location_enabled": prefs.share_location_enabled,
        "share_timezone_enabled": prefs.share_timezone_enabled,
        "reply_language": prefs.reply_language,
        "additional_instructions": prefs.additional_instructions,
        "temperature": prefs.temperature,
        "memory_enabled": prefs.memory_enabled,
        "sandbox_write": prefs.sandbox_write,
        "sandbox_exec": prefs.sandbox_exec,
        "subtask_model": prefs.subtask_model,
        "updated_at": prefs.updated_at.to_rfc3339(),
    }))
    .into_response())
}

/// Body shape for `PUT /api/me/preferences`. All six fields are
/// required so a PUT always represents the full desired state —
/// a UI that wants to flip just `share_location_enabled` reads the
/// current value, flips the bit, and writes all six back. This
/// avoids the partial-update ambiguity the original localStorage
/// flags had (one write per flag, no atomicity, possible drift
/// between two browser tabs).
///
/// `reply_language` is `Option<String>` because the "Auto" entry
/// on the picker serialises to JSON `null` by design; the handler
/// treats `null`, missing, and `""` all as "no explicit
/// preference" (the Auto / match-the-user-input default). The
/// booleans stay strict — `null` is rejected with 400 — so the
/// opt-in toggles don't drift the way they did in the original
/// implementation. `additional_instructions` and `temperature`
/// follow the same `Option<...>` convention as `reply_language`:
/// `null` means "no user-supplied value", which the LLM proxy
/// translates into "fall back to the default system prompt / the
/// upstream model default sampling".
#[derive(Debug, Deserialize)]
pub struct PutPreferencesBody {
    #[serde(default)]
    pub share_location_enabled: Option<bool>,
    #[serde(default)]
    pub share_timezone_enabled: Option<bool>,
    #[serde(default)]
    pub reply_language: Option<String>,
    #[serde(default)]
    pub additional_instructions: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub memory_enabled: Option<bool>,
    /// per-user dev-sandbox capability knobs.
    /// `null`/missing stores NULL = "no opinion" (the operator's
    /// `[sandboxes].write_enabled` / `exec_enabled` lock, or the
    /// `true` default, decides).
    #[serde(default)]
    pub sandbox_write: Option<bool>,
    #[serde(default)]
    pub sandbox_exec: Option<bool>,
    /// Default model for `task_spawn` subtasks. `null`/missing/`""`
    /// stores NULL = "no preference" (the ladder falls through to the
    /// operator default, then the parent turn's model). Stored as-is:
    /// this endpoint holds no LLM state, so validation happens at
    /// spawn time (instance allowlist + resolvable upstream).
    #[serde(default)]
    pub subtask_model: Option<String>,
}

/// `PUT /api/me/preferences` — atomic replace of the per-user
/// preferences. CSRF-protected (the middleware enforces it for
/// every non-GET route on the protected subtree). Returns the
/// updated row so the client can sync without a second GET.
pub async fn put_preferences_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<PutPreferencesBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let Some(loc) = body.share_location_enabled else {
        return Err(AuthError::BadRequest(
            "share_location_enabled is required".into(),
        ));
    };
    let Some(tz) = body.share_timezone_enabled else {
        return Err(AuthError::BadRequest(
            "share_timezone_enabled is required".into(),
        ));
    };
    let Some(memory_enabled) = body.memory_enabled else {
        return Err(AuthError::BadRequest("memory_enabled is required".into()));
    };
    // Treat `null`, a missing key, and `""` (the All flag for
    // the Auto entry on the picker) all as "no explicit
    // preference". The booleans stay strict (their `null` is
    // rejected with 400 above) because the wire shape for them
    // is unambiguous; for the three `Option<...>` fields the
    // picker's `<option value="">` (or a cleared Settings tab
    // textarea) makes `""`/`null` the legitimate "unset"
    // signal. The trailing JSON `null` therefore collapses to
    // SQL `NULL`, which the LLM proxy interprets as "fall back
    // to the default".
    let reply_language = body.reply_language.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let additional_instructions = body.additional_instructions.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    // Out-of-range temperatures (e.g. negative, > 2.0) are NOT
    // re-validated server-side: the `<input type="number" min="0"
    // max="2" step="0.1">` already enforces the contract
    // client-side, and the LLM proxy treats the value as a
    // pass-through hint anyway (see `docs/ui_features.md` §4.4a
    // "Risks & mitigations"). Clamping here would silently
    // rewrite user input; surfacing it via the proxy's response
    // (out of scope) is the right fix.
    let temperature = body.temperature;
    let subtask_model = body.subtask_model.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let store = require_auth_store_from_auth(&state)?;
    let prefs = store
        .for_user(user.id)
        .preferences()
        .upsert(nagent_db::types::UserPreferencesUpdate {
            share_location_enabled: loc,
            share_timezone_enabled: tz,
            reply_language,
            additional_instructions,
            temperature,
            memory_enabled,
            sandbox_write: body.sandbox_write,
            sandbox_exec: body.sandbox_exec,
            subtask_model,
        })
        .await?;
    Ok(Json(json!({
        "share_location_enabled": prefs.share_location_enabled,
        "share_timezone_enabled": prefs.share_timezone_enabled,
        "reply_language": prefs.reply_language,
        "additional_instructions": prefs.additional_instructions,
        "temperature": prefs.temperature,
        "memory_enabled": prefs.memory_enabled,
        "sandbox_write": prefs.sandbox_write,
        "sandbox_exec": prefs.sandbox_exec,
        "subtask_model": prefs.subtask_model,
        "updated_at": prefs.updated_at.to_rfc3339(),
    }))
    .into_response())
}

/// Body for `POST /api/me/settings/export`.
#[derive(Debug, Deserialize)]
pub struct ExportSettingsBody {
    /// The caller's account password, re-verified before anything is
    /// released. Never logged, never echoed in an error body
    /// (AGENTS.md §6).
    pub password: String,
}

/// `POST /api/me/settings/export` — password-gated settings export
/// (plan C7).
///
/// The export exists so an operator can migrate their settings to
/// another instance. It therefore contains, next to the preferences
/// (including the privacy toggles) and the saved prompts, every
/// integration field **decrypted from the vault** — the target
/// instance has a different credentials key, so vault ciphertext
/// cannot be migrated as-is. AGENTS.md §6 analysis: the plaintext
/// secrets appear ONLY in this success response, to the already
/// authenticated owner who just re-entered their account password —
/// the explicit "download my data" path. They are never written to
/// a log, never returned by the `GET /api/integrations*` routes,
/// and never placed in an error body. The submitted password itself
/// is never logged either.
///
/// The password re-check is argon2 work, so it goes through the same
/// rate limiter as login (brute-force posture) and the bounded
/// blocking pool (plan R1a). A wrong password answers a generic 401
/// — the response must not distinguish "wrong password" from any
/// other auth failure.
pub async fn export_settings_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ExportSettingsBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    if body.password.len() > 1024 {
        return Err(AuthError::BadRequest("password too long".into()));
    }
    let admin = require_admin_store_from_auth(&state)?;
    let store = require_auth_store_from_auth(&state)?;
    let ip = addr.ip();
    if let LoginRateLimitDecision::Deny {
        retry_after_secs, ..
    } = state.login_rate_limiter.check(&user.email, ip)
    {
        tracing::warn!(
            event = "auth.settings_export",
            outcome = "rate_limited",
            user_id = %user.id,
            retry_after_secs,
            "settings export rate-limited"
        );
        return Err(AuthError::RateLimited { retry_after_secs });
    }
    let record = admin
        .users
        .get_by_id(user.id)
        .await?
        .ok_or(AuthError::Unauthenticated)?;
    let Some(hash) = record.password_hash else {
        return Err(AuthError::BadRequest(
            "this account has no local password (OIDC/passkey login); export is unavailable".into(),
        ));
    };
    let ok = verify_password_bounded(state.password_semaphore.clone(), &body.password, &hash)
        .await
        .map_err(|e| AuthError::Internal(format!("argon2 verify failed: {e}")))?;
    if !ok {
        admin.events.record(nagent_db::NewAuthEvent::auth(
            Some(user.id),
            "settings_export_denied",
            user.provider.clone(),
        ));
        return Err(AuthError::Unauthenticated);
    }

    // Preferences, including the privacy toggles (location / timezone
    // sharing, memory opt-in).
    let prefs = store.for_user(user.id).preferences().get().await?;

    // Integrations: decrypt every saved field of every registered
    // service (including out-of-band managed fields such as OAuth
    // tokens — they live in the same per-service vault rows). A
    // single undecryptable row is skipped, never surfaced — same
    // rule as the GET routes.
    let mut integrations = serde_json::Map::new();
    if let Some(key) = state.credentials_key.as_ref() {
        let creds = store.for_user(user.id).credentials();
        for svc in state.services.list() {
            let keys = creds.list_field_keys(svc.id).await?;
            if keys.is_empty() {
                continue;
            }
            let mut fields = serde_json::Map::new();
            for field_key in keys {
                if let Some(row) = creds.fetch(svc.id, &field_key).await? {
                    let sealed = crate::credentials::EncryptedSecret::from(&row);
                    match crate::credentials::decrypt(key, &sealed) {
                        Ok(secret) => {
                            fields.insert(field_key, json!(secret.expose_secret()));
                        }
                        Err(_) => {
                            tracing::warn!(
                                service = svc.id,
                                "settings export: undecryptable field skipped"
                            );
                        }
                    }
                }
            }
            if !fields.is_empty() {
                integrations.insert(svc.id.to_string(), serde_json::Value::Object(fields));
            }
        }
    }

    // Blueprints + tasks.
    let bp_rows = store.for_user(user.id).blueprints().list().await?;
    let blueprints: Vec<serde_json::Value> = bp_rows
        .iter()
        .map(|b| {
            json!({
                "name": b.name,
                "description": b.description,
                "graph": serde_json::from_str::<serde_json::Value>(&b.graph)
                    .unwrap_or_else(|_| json!({})),
            })
        })
        .collect();
    let task_rows = store.for_user(user.id).tasks().list().await?;
    let task_name = |id: uuid::Uuid| {
        task_rows
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.name.clone())
    };
    let tasks: Vec<serde_json::Value> = task_rows
        .iter()
        .map(|t| {
            let bp_name = bp_rows
                .iter()
                .find(|b| b.id == t.blueprint_id)
                .map(|b| b.name.clone());
            json!({
                "name": t.name,
                "blueprint": bp_name,
                // The task's stored params are part of every scheduled /
                // monitored / bound run (`resolve_task_run` merges them),
                // so exporting them is what makes a migrated automation
                // run as configured instead of with default node config.
                "params": t.params,
                "require_green_ci": t.require_green_ci,
            })
        })
        .collect();

    // Autonomy objects: schedules, webhook
    // bindings and monitors reference tasks by name. They carry no
    // secrets — policy fields and identifiers only — so they ride the
    // same password-gated export as everything else. `sandbox_id` is
    // intentionally NOT exported (instance-specific path); the target
    // instance must re-attach sandboxes.
    let schedules: Vec<serde_json::Value> = store
        .for_user(user.id)
        .schedules()
        .list()
        .await?
        .iter()
        .map(|s| {
            json!({
                "task": task_name(s.task_id),
                "cron": s.cron,
                "enabled": s.enabled,
                "autonomy": s.autonomy,
                "report": s.report,
            })
        })
        .collect();
    let webhook_bindings: Vec<serde_json::Value> = store
        .for_user(user.id)
        .webhook_bindings()
        .list()
        .await?
        .iter()
        .map(|b| {
            json!({
                "repo": b.repo,
                "event": b.event,
                "task": task_name(b.task_id),
            })
        })
        .collect();
    let monitors: Vec<serde_json::Value> = store
        .for_user(user.id)
        .monitors()
        .list()
        .await?
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "kind": m.kind,
                "repo": m.repo,
                "interval_secs": m.interval_secs,
                "task": task_name(m.task_id),
            })
        })
        .collect();

    admin.events.record(nagent_db::NewAuthEvent::auth(
        Some(user.id),
        "settings_export",
        user.provider.clone(),
    ));
    Ok(Json(json!({
        "app": "nagent",
        "preferences": {
            "share_location_enabled": prefs.share_location_enabled,
            "share_timezone_enabled": prefs.share_timezone_enabled,
            "reply_language": prefs.reply_language,
            "additional_instructions": prefs.additional_instructions,
            "temperature": prefs.temperature,
            "memory_enabled": prefs.memory_enabled,
            "sandbox_write": prefs.sandbox_write,
            "sandbox_exec": prefs.sandbox_exec,
            "subtask_model": prefs.subtask_model,
            "updated_at": prefs.updated_at.to_rfc3339(),
        },
        "integrations": integrations,
        "blueprints": blueprints,
        "tasks": tasks,
        "schedules": schedules,
        "webhook_bindings": webhook_bindings,
        "monitors": monitors,
    }))
    .into_response())
}

/// `POST /api/auth/logout`
pub async fn logout_handler(
    State(state): State<crate::AuthState>,
    headers: axum::http::HeaderMap,
) -> Result<Response, AuthError> {
    // The middleware would normally have rejected anonymous
    // requests before we get here, but the handler is also called
    // from the per-route test helpers — be defensive.
    let user = crate::auth::middleware::extract_auth_user(&headers, &state)
        .await?
        .ok_or(AuthError::Unauthenticated)?;
    check_csrf(&headers, &user)?;
    // Security plans #1 + #7: `delete_session` expects the
    // SHA-256 of the opaque session token (the
    // `sessions.token_hash` primary key), NOT the user id.
    require_admin_store_from_auth(&state)?
        .sessions
        .delete(&user.session_token_hash)
        .await?;
    let cookie = session::build_clear_cookie(state.cfg.cookie_name(), state.cfg.cookie_secure());
    tracing::info!(
        event = "auth.logout",
        outcome = "ok",
        email = %user.email,
        user_id = %user.id,
        provider = %user.provider,
        "auth logout ok"
    );
    require_admin_store_from_auth(&state)?
        .events
        .record(nagent_db::NewAuthEvent::auth(
            Some(user.id),
            "logout",
            user.provider.clone(),
        ));
    let mut response = (StatusCode::NO_CONTENT, "").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie
            .parse()
            .map_err(|e: axum::http::header::InvalidHeaderValue| {
                AuthError::Internal(format!("set-cookie parse: {e}"))
            })?,
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    //! Regression tests. The pre-fix bug: `logout_handler` called
    //! `delete_session(user.id)` instead of
    //! `delete_session(user.session_token_hash)`, so the SQL `DELETE FROM
    //! sessions WHERE id = ?` matched zero rows and the stolen
    //! session stayed valid until expiry.
    //!
    //! The test exercises the full path:
    //! 1. `extract_auth_user` populates `AuthUser.session_id`
    //!    from the same row it authenticates against.
    //! 2. `delete_session(user.session_token_hash)` removes exactly that
    //!    row.
    //! 3. Reusing the same cookie on `/api/me` returns `401`.
    //! 4. Reusing the same bearer on `/api/me` returns `401`.
    //!
    //! The tests exercise `extract_auth_user` + `delete_session`
    //! directly (mirroring what `logout_handler` does) rather than
    //! calling the handler itself, so there is nothing from the
    //! outer module to import.
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request as HttpRequest, StatusCode};
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tower::ServiceExt;

    async fn temp_store() -> (nagent_db::Db, std::sync::Arc<crate::config::Config>) {
        let toml_text = r#""#;
        let toml: crate::config_file::TomlConfig =
            toml::from_str(toml_text).expect("TOML must parse");
        let mut cfg =
            crate::config::Config::from_env_with_toml(Some(&toml)).expect("default config");
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![crate::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db.backend = "sqlite".into();
        cfg.auth.db.url = format!(
            "sqlite://file:test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        cfg.auth.db.max_connections = 1;
        let cfg = std::sync::Arc::new(cfg);
        let opts: nagent_db::DbOptions = (&cfg.auth).into();
        let store = nagent_db::Db::connect(&opts)
            .await
            .expect("store must connect");
        store.migrate().await.expect("migrations must apply");
        (store, cfg)
    }

    /// `GET /api/me` shaped like the real router — extracts the
    /// `AuthUser` extension and returns the email. Mirrors
    /// [`crate::auth::routes::me_handler`].
    async fn me_handler(
        axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    ) -> axum::Json<serde_json::Value> {
        axum::Json(serde_json::json!({ "email": user.email }))
    }

    fn whoami_router(state: crate::auth::AuthState) -> Router {
        Router::new()
            .route("/api/me", get(me_handler))
            .layer(from_fn_with_state(
                state.clone(),
                crate::auth::middleware::require_auth_middleware,
            ))
            .with_state(state)
    }

    #[tokio::test]
    async fn logout_revokes_session_so_cookie_returns_401() {
        let (store, cfg) = temp_store().await;
        let user_id = store
            .admin()
            .users
            .create("alice@example.com", "Alice", "local", Some(b"hash"))
            .await
            .unwrap();
        let session = store
            .admin()
            .sessions
            .create(
                user_id,
                std::time::Duration::from_secs(60),
                Some("127.0.0.1"),
                None,
            )
            .await
            .unwrap();
        let session_token = session
            .plaintext_token
            .clone()
            .expect("create_session must mint a plaintext token");
        let state = crate::auth::AuthState::new(store.clone(), cfg.clone());
        let app = whoami_router(state.clone());
        let cookie = format!("{}={}", cfg.auth.cookie_name(), session_token);

        let resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/me")
                    .header(axum::http::header::COOKIE, cookie.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "cookie must auth before logout"
        );

        let headers = {
            let mut h = axum::http::HeaderMap::new();
            h.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
            h
        };
        let user = crate::auth::middleware::extract_auth_user(&headers, &state)
            .await
            .unwrap()
            .expect("user must be present");
        assert_eq!(
            user.session_token_hash, session.token_hash,
            "extract_auth_user must populate user.session_token_hash from the row"
        );
        let deleted = store
            .admin()
            .sessions
            .delete(&user.session_token_hash)
            .await
            .unwrap();
        assert_eq!(
            deleted, 1,
            "delete_session(user.session_token_hash) must remove exactly 1 row (the bug pre-fix deleted 0 because user.id was passed)"
        );

        let resp = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/me")
                    .header(axum::http::header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "logout must revoke the cookie"
        );
    }

    #[tokio::test]
    async fn logout_revokes_session_so_bearer_returns_401() {
        let (store, cfg) = temp_store().await;
        let user_id = store
            .admin()
            .users
            .create("bob@example.com", "Bob", "local", Some(b"hash"))
            .await
            .unwrap();
        let session = store
            .admin()
            .sessions
            .create(user_id, std::time::Duration::from_secs(60), None, None)
            .await
            .unwrap();
        let session_token = session
            .plaintext_token
            .clone()
            .expect("create_session must mint a plaintext token");
        let state = crate::auth::AuthState::new(store.clone(), cfg.clone());
        let app = whoami_router(state.clone());

        let resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/me")
                    .header(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {}", session_token),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "bearer must auth before logout"
        );

        let deleted = store
            .admin()
            .sessions
            .delete(&session.token_hash)
            .await
            .unwrap();
        assert_eq!(deleted, 1);

        let resp = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/me")
                    .header(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {}", session_token),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "logout must revoke the bearer too"
        );
    }

    #[tokio::test]
    async fn logout_does_not_revoke_other_sessions_for_the_same_user() {
        // The pre-fix `delete_session(user.id)` was wrong; even if
        // it had been rewritten to filter by `user_id`, it would
        // have nuked every active session for that user — bad UX
        // and a data-loss vector if `user_id` had been a magic
        // value. The fix calls `delete_session(session_token)` so
        // only the current session is revoked. This test pins that
        // contract.
        let (store, _cfg) = temp_store().await;
        let user_id = store
            .admin()
            .users
            .create("carol@example.com", "Carol", "local", Some(b"hash"))
            .await
            .unwrap();
        let s1 = store
            .admin()
            .sessions
            .create(user_id, std::time::Duration::from_secs(60), None, None)
            .await
            .unwrap();
        let s1_token = s1
            .plaintext_token
            .clone()
            .expect("create_session must mint a plaintext token");
        let s2 = store
            .admin()
            .sessions
            .create(user_id, std::time::Duration::from_secs(60), None, None)
            .await
            .unwrap();
        let s2_token = s2
            .plaintext_token
            .clone()
            .expect("create_session must mint a plaintext token");
        assert_ne!(s1_token, s2_token);

        let deleted = store.admin().sessions.delete(&s1.token_hash).await.unwrap();
        assert_eq!(deleted, 1, "only the targeted session is removed");

        // s2 must still resolve (i.e. it was NOT deleted by s1's
        // logout).
        let s2_lookup = store
            .admin()
            .sessions
            .lookup_by_token_hash(&s2.token_hash)
            .await
            .unwrap();
        assert!(
            s2_lookup.is_some(),
            "the other session must survive — confirms delete_session targets the session id, not the user id"
        );
    }

    // The HTTP handlers for `/api/me/preferences` are thin wrappers
    // over `AuthStore::get_user_preferences` /
    // `upsert_user_preferences` — they unwrap the auth store off
    // `Arc<AppState>` (via `require_auth_store`), validate the CSRF
    // token (via `check_csrf`), and serialise the row as JSON. The
    // full round-trip (insert + read + atomicity + isolation)
    // is covered by the SQLite-level tests in
    // `db_sqlite::tests::preferences_*`. The CSRF middleware is
    // covered by the wider `middleware::tests` suite. Building a
    // full `Arc<AppState>` in this file would require every
    // optional subsystem to be wired (the Whisper backend, the
    // worker pool, the LLM proxy, …) which the route handler does
    // not need; the integration cost would dominate the test
    // value.
}

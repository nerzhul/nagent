//! HTTP handlers for TOTP enrollment and second-factor login.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::auth::error::{AuthError, require_admin_store_from_auth};
use crate::auth::login_rate_limit::LoginRateLimitDecision;
use crate::auth::middleware::check_csrf;
use crate::auth::password::{create_login_response, verify_password_bounded};
use crate::auth::totp::{
    CHALLENGE_TTL, TotpSecret, generate_recovery_codes, open_secret, recovery_code_hash,
    unix_time_now, verify_totp,
};

fn encryption_key(
    state: &crate::AuthState,
) -> Result<&crate::credentials::CredentialsKey, AuthError> {
    state.credentials_key.as_deref().ok_or_else(|| {
        AuthError::Internal("TOTP requires auth.credentials.key to be configured".into())
    })
}

fn record_event(state: &crate::AuthState, user_id: Uuid, kind: &str) -> Result<(), AuthError> {
    require_admin_store_from_auth(state)?
        .events
        .record(nagent_db::NewAuthEvent::auth(Some(user_id), kind, "local"));
    Ok(())
}

#[derive(Deserialize)]
pub struct ChallengeRequest {
    pub challenge_token: String,
    pub code: String,
}

impl std::fmt::Debug for ChallengeRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChallengeRequest")
            .field("challenge_token", &"<redacted>")
            .field("code", &"<redacted>")
            .finish()
    }
}

#[derive(Deserialize)]
pub struct DisableRequest {
    pub password: String,
    pub code: String,
}

impl std::fmt::Debug for DisableRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DisableRequest")
            .field("password", &"<redacted>")
            .field("code", &"<redacted>")
            .finish()
    }
}

pub async fn status_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
) -> Result<Response, AuthError> {
    let record = require_admin_store_from_auth(&state)?
        .totp
        .get(user.id)
        .await?;
    Ok(Json(json!({ "enabled": record.is_some_and(|record| record.enabled) })).into_response())
}

pub async fn enroll_start_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = require_admin_store_from_auth(&state)?;
    if store
        .totp
        .get(user.id)
        .await?
        .is_some_and(|record| record.enabled)
    {
        return Err(AuthError::Conflict("TOTP is already enabled".into()));
    }

    let secret = TotpSecret::generate();
    let sealed = secret.seal(encryption_key(&state)?)?;
    store
        .totp
        .start_enrollment(nagent_db::NewTotpEnrollment {
            user_id: user.id,
            secret_nonce: sealed.nonce,
            secret_ciphertext: sealed.ciphertext,
        })
        .await?;
    let challenge_token = state
        .totp_challenges
        .create_enrollment(user.id, secret.clone());
    Ok(Json(json!({
        "challenge_token": challenge_token,
        "expires_in": CHALLENGE_TTL.as_secs(),
        "secret": secret.as_str(),
        "provisioning_uri": secret.provisioning_uri(&user.email),
        "issuer": "nagent",
        "account_name": user.email,
    }))
    .into_response())
}

pub async fn enroll_confirm_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    Json(body): Json<ChallengeRequest>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let pending = state
        .totp_challenges
        .take_enrollment(&body.challenge_token, user.id)
        .ok_or(AuthError::InvalidCredentials)?;
    let verified = verify_totp(&pending.secret, &body.code, unix_time_now()?, None)?
        .ok_or(AuthError::InvalidCredentials)?;
    let (recovery_codes, recovery_hashes) = generate_recovery_codes(user.id);
    let activated = require_admin_store_from_auth(&state)?
        .totp
        .activate(user.id, verified.counter, recovery_hashes)
        .await?;
    if !activated {
        return Err(AuthError::Conflict(
            "TOTP enrollment is no longer pending".into(),
        ));
    }
    record_event(&state, user.id, "totp_enroll_ok")?;
    Ok(Json(json!({ "enabled": true, "recovery_codes": recovery_codes })).into_response())
}

pub async fn login_handler(
    State(state): State<crate::AuthState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Json(body): Json<ChallengeRequest>,
) -> Result<Response, AuthError> {
    let ip = address.ip();
    let challenge = state
        .totp_challenges
        .take_login(&body.challenge_token, ip)?;
    let user_id = challenge.user_id;
    if let LoginRateLimitDecision::Deny {
        retry_after_secs,
        kind: _,
    } = state.login_rate_limiter.check(&challenge.email, ip)
    {
        let _ = state
            .totp_challenges
            .retry_login(&body.challenge_token, challenge, ip);
        record_event(&state, user_id, "totp_login_rate_limited")?;
        return Err(AuthError::RateLimited { retry_after_secs });
    }
    let verified = match verify_second_factor(&state, user_id, &body.code).await {
        Ok(verified) => verified,
        Err(error) => {
            let _ = state
                .totp_challenges
                .retry_login(&body.challenge_token, challenge, ip);
            record_event(&state, user_id, "totp_login_fail")?;
            return Err(error);
        }
    };
    if !verified {
        let _ = state
            .totp_challenges
            .retry_login(&body.challenge_token, challenge, ip);
        record_event(&state, user_id, "totp_login_fail")?;
        return Err(AuthError::InvalidCredentials);
    }
    let user = require_admin_store_from_auth(&state)?
        .users
        .get_by_id(user_id)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;
    record_event(&state, user_id, "totp_login_ok")?;
    create_login_response(&state, user, &challenge.email, ip, "login_ok").await
}

async fn verify_second_factor(
    state: &crate::AuthState,
    user_id: Uuid,
    code: &str,
) -> Result<bool, AuthError> {
    let store = require_admin_store_from_auth(state)?;
    let record = store
        .totp
        .get(user_id)
        .await?
        .filter(|record| record.enabled)
        .ok_or(AuthError::InvalidCredentials)?;
    let secret = open_secret(
        encryption_key(state)?,
        record.secret_nonce.clone(),
        record.secret_ciphertext.clone(),
    )?;
    match verify_totp(&secret, code, unix_time_now()?, record.last_counter) {
        Ok(Some(verified)) => {
            return Ok(matches!(
                store
                    .totp
                    .advance_counter(user_id, record.last_counter, verified.counter)
                    .await?,
                nagent_db::CounterAdvance::Advanced
            ));
        }
        Ok(None) => {}
        Err(AuthError::InvalidCredentials) => {}
        Err(error) => return Err(error),
    }
    let hash = recovery_code_hash(user_id, code);
    Ok(store.totp.consume_recovery_code(user_id, &hash).await?)
}

pub async fn disable_handler(
    State(state): State<crate::AuthState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    Json(body): Json<DisableRequest>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = require_admin_store_from_auth(&state)?;
    let record = store
        .users
        .get_by_id(user.id)
        .await?
        .ok_or(AuthError::Unauthenticated)?;
    let password_hash = record
        .password_hash
        .as_deref()
        .ok_or(AuthError::InvalidCredentials)?;
    if !verify_password_bounded(
        state.password_semaphore.clone(),
        &body.password,
        password_hash,
    )
    .await?
    {
        return Err(AuthError::InvalidCredentials);
    }
    if !verify_second_factor(&state, user.id, &body.code).await? {
        record_event(&state, user.id, "totp_disable_fail")?;
        return Err(AuthError::InvalidCredentials);
    }
    store.totp.disable(user.id).await?;
    record_event(&state, user.id, "totp_disable_ok")?;
    Ok(Json(json!({ "enabled": false })).into_response())
}

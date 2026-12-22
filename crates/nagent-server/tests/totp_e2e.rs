use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use nagent_server::config::{AuthBackendKind, AuthConfig, AuthDbConfig};
use nagent_server::credentials::CredentialsKey;
use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const EMAIL: &str = "alice@example.com";
const PASSWORD: &str = "correct horse battery staple";
const IP: [u8; 4] = [192, 0, 2, 10];

struct Harness {
    app: axum::Router,
    store: nagent_db::Db,
    user_id: Uuid,
}

struct TestResponse {
    status: StatusCode,
    set_cookie: Option<String>,
    body: Value,
}

async fn harness() -> Harness {
    let config = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:totp_e2e_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let options: nagent_db::DbOptions = (&config).into();
    let store = nagent_db::Db::connect(&options).await.expect("connect db");
    store.migrate().await.expect("apply migrations");
    let password_hash = nagent_server::auth::password::hash_password_bounded(
        Arc::new(tokio::sync::Semaphore::new(1)),
        PASSWORD,
        19_456,
        2,
        1,
    )
    .await
    .expect("hash password");
    let user_id = store
        .admin()
        .users
        .create(EMAIL, "Alice", "local", Some(&password_hash))
        .await
        .expect("create user");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = config;
    builder.credentials_key = Some(Arc::new(CredentialsKey::from_bytes([7; 32])));
    let state = builder.with_auth(store.clone()).build();
    Harness {
        app: build_router(state),
        store,
        user_id,
    }
}

async fn request(
    harness: &Harness,
    method: &str,
    uri: &str,
    body: Option<Value>,
    bearer: Option<&str>,
    csrf: Option<&str>,
    ip: [u8; 4],
) -> TestResponse {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body
        .map(|body| Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap_or_else(Body::empty);
    let mut request = builder.body(body).expect("build request");
    request
        .extensions_mut()
        .insert(MockConnectInfo(SocketAddr::from((ip, 4321))));
    if let Some(token) = bearer {
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
    }
    if let Some(token) = csrf {
        request
            .headers_mut()
            .insert("x-csrf-token", token.parse().unwrap());
    }
    let response = harness
        .app
        .clone()
        .oneshot(request)
        .await
        .expect("router response");
    read_response(response).await
}

async fn read_response(response: Response) -> TestResponse {
    let status = response.status();
    let set_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .map(|value| value.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read response body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    TestResponse {
        status,
        set_cookie,
        body,
    }
}

async fn password_login(harness: &Harness, ip: [u8; 4]) -> TestResponse {
    request(
        harness,
        "POST",
        "/api/auth/login/password",
        Some(json!({ "email": EMAIL, "password": PASSWORD })),
        None,
        None,
        ip,
    )
    .await
}

async fn second_factor(
    harness: &Harness,
    challenge_token: &str,
    code: &str,
    ip: [u8; 4],
) -> TestResponse {
    request(
        harness,
        "POST",
        "/api/auth/login/totp",
        Some(json!({ "challenge_token": challenge_token, "code": code })),
        None,
        None,
        ip,
    )
    .await
}

fn challenge(response: &TestResponse) -> &str {
    response.body["challenge_token"]
        .as_str()
        .expect("challenge token")
}

fn login_token(response: &TestResponse) -> &str {
    response.body["session_token"]
        .as_str()
        .expect("session token")
}

fn current_code(secret: &str) -> String {
    let secret = nagent_server::auth::totp::TotpSecret::from_base32(secret).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    secret.code_at(now).unwrap()
}

fn code_for_counter(secret: &str, counter: u64) -> String {
    let secret = nagent_server::auth::totp::TotpSecret::from_base32(secret).unwrap();
    secret.code_at(counter * 30).unwrap()
}

async fn session_count(harness: &Harness) -> i64 {
    harness
        .store
        .raw_query_scalar_i64("SELECT COUNT(*) FROM sessions")
        .await
        .unwrap()
}

#[tokio::test]
async fn totp_enrollment_login_replay_recovery_and_disable_flow() {
    let harness = harness().await;

    let plain_login = password_login(&harness, IP).await;
    assert_eq!(plain_login.status, StatusCode::OK, "{}", plain_login.body);
    assert!(plain_login.set_cookie.is_some());
    assert_eq!(session_count(&harness).await, 1);
    let bearer = login_token(&plain_login).to_string();
    let csrf = plain_login.body["user"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();

    let status = request(
        &harness,
        "GET",
        "/api/auth/totp/status",
        None,
        Some(&bearer),
        None,
        IP,
    )
    .await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.body, json!({ "enabled": false }));

    let start = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/start",
        Some(json!({})),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.body);
    assert!(start.body["secret"].as_str().is_some());
    assert!(
        start.body["provisioning_uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/nagent:")
    );
    let enrollment_token = challenge(&start).to_string();

    let wrong_confirmation = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/confirm",
        Some(json!({ "challenge_token": enrollment_token, "code": "000000" })),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(wrong_confirmation.status, StatusCode::UNAUTHORIZED);
    assert!(
        !harness
            .store
            .admin()
            .totp
            .get(harness.user_id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );

    let start = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/start",
        Some(json!({})),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.body);
    let old_token = challenge(&start).to_string();
    let rotated = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/start",
        Some(json!({})),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.body);
    let secret = rotated.body["secret"].as_str().unwrap();
    let enrollment_token = challenge(&rotated).to_string();
    let stale = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/confirm",
        Some(json!({ "challenge_token": old_token, "code": current_code(secret) })),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(stale.status, StatusCode::UNAUTHORIZED);

    let enrollment_code = current_code(secret);
    let confirmation = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/confirm",
        Some(json!({ "challenge_token": enrollment_token, "code": &enrollment_code })),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(confirmation.status, StatusCode::OK, "{}", confirmation.body);
    let recovery_codes = confirmation.body["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|code| code.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(recovery_codes.len(), 10);

    let duplicate_start = request(
        &harness,
        "POST",
        "/api/auth/totp/enroll/start",
        Some(json!({})),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(duplicate_start.status, StatusCode::CONFLICT);

    let before = session_count(&harness).await;
    let required = password_login(&harness, IP).await;
    assert_eq!(
        required.status,
        StatusCode::PRECONDITION_REQUIRED,
        "{}",
        required.body
    );
    assert!(required.set_cookie.is_none());
    assert!(required.body["session_token"].is_null());
    assert_eq!(session_count(&harness).await, before);
    let login_token = challenge(&required).to_string();

    let wrong_ip = second_factor(
        &harness,
        &login_token,
        &current_code(secret),
        [192, 0, 2, 11],
    )
    .await;
    assert_eq!(wrong_ip.status, StatusCode::UNAUTHORIZED);
    let wrong_code = second_factor(&harness, &login_token, "000000", IP).await;
    assert_eq!(wrong_code.status, StatusCode::UNAUTHORIZED);

    let last_counter = harness
        .store
        .admin()
        .totp
        .get(harness.user_id)
        .await
        .unwrap()
        .unwrap()
        .last_counter
        .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 30;
    let login_counter = if last_counter < now { now } else { now + 1 };
    assert!(login_counter > last_counter);
    let login_code = code_for_counter(secret, login_counter);
    let required = password_login(&harness, IP).await;
    let login_token = challenge(&required).to_string();
    let success = second_factor(&harness, &login_token, &login_code, IP).await;
    assert_eq!(success.status, StatusCode::OK, "{}", success.body);
    assert!(success.set_cookie.is_some());
    assert_eq!(session_count(&harness).await, before + 1);
    let replay = second_factor(&harness, &login_token, &login_code, IP).await;
    assert_eq!(replay.status, StatusCode::UNAUTHORIZED);

    let required = password_login(&harness, IP).await;
    let login_token = challenge(&required).to_string();
    let counter_replay = second_factor(&harness, &login_token, &login_code, IP).await;
    assert_eq!(counter_replay.status, StatusCode::UNAUTHORIZED);

    let required = password_login(&harness, IP).await;
    let login_token = challenge(&required).to_string();
    let recovery = second_factor(&harness, &login_token, &recovery_codes[0], IP).await;
    assert_eq!(recovery.status, StatusCode::OK, "{}", recovery.body);
    let required = password_login(&harness, IP).await;
    let login_token = challenge(&required).to_string();
    let recovery_replay = second_factor(&harness, &login_token, &recovery_codes[0], IP).await;
    assert_eq!(recovery_replay.status, StatusCode::UNAUTHORIZED);

    let wrong_disable = request(
        &harness,
        "POST",
        "/api/auth/totp/disable",
        Some(json!({ "password": "wrong", "code": current_code(secret) })),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(wrong_disable.status, StatusCode::UNAUTHORIZED);
    assert!(
        harness
            .store
            .admin()
            .totp
            .get(harness.user_id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );

    let disabled = request(
        &harness,
        "POST",
        "/api/auth/totp/disable",
        Some(json!({ "password": PASSWORD, "code": recovery_codes[1] })),
        Some(&bearer),
        Some(&csrf),
        IP,
    )
    .await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.body);
    assert_eq!(disabled.body, json!({ "enabled": false }));
    assert!(
        harness
            .store
            .admin()
            .totp
            .get(harness.user_id)
            .await
            .unwrap()
            .is_none()
    );

    let plain_login = password_login(&harness, IP).await;
    assert_eq!(plain_login.status, StatusCode::OK, "{}", plain_login.body);
}

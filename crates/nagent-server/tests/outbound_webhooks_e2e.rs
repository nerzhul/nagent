//! End-to-end tests for the outbound webhook target routes (X13):
//! `GET/POST /api/outbound-webhooks`,
//! `DELETE /api/outbound-webhooks/{id}`,
//! `PATCH /api/outbound-webhooks/{id}/enabled`.
//!
//! Covered: auth gating, CSRF enforcement on the mutating verbs, the
//! CRUD cycle, the response shape (the sealed `hmac_secret` is reduced
//! to `has_hmac_secret` — the secret itself never leaves the process,
//! AGENTS.md §6), duplicate-name 409, name / event validation 400s,
//! the per-user cap, the fail-closed empty-allowlist posture, URL
//! rejection for non-allowlisted hosts, and cross-user isolation
//! (404, never a leak).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use nagent_server::credentials::{CredentialResolver, CredentialsKey};
use tower::ServiceExt;
use uuid::Uuid;

async fn temp_store(tag: &str) -> nagent_db::Db {
    let cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![nagent_server::config::AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:{tag}_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..Default::default()
    };
    let opts: nagent_db::DbOptions = (&cfg).into();
    let store = nagent_db::Db::connect(&opts).await.expect("store connects");
    store.migrate().await.expect("migrate");
    store
}

struct Harness {
    app: axum::Router,
    bearer: String,
    cookie: String,
    csrf: String,
}

/// Boot the outbound-webhooks router with the auth layer. `allowlist`
/// is the operator egress guard the create route enforces; an empty
/// list exercises the fail-closed posture.
async fn boot(tag: &str, allowlist: Vec<String>) -> (Harness, nagent_db::Db, Uuid, String) {
    let store = temp_store(tag).await;
    let user_a = store
        .admin()
        .users
        .create(&format!("a-{tag}@example.com"), "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create(&format!("b-{tag}@example.com"), "B", "local", Some(b"hash"))
        .await
        .expect("create user B");
    let session_a = store
        .admin()
        .sessions
        .create(user_a, Duration::from_secs(3600), None, None)
        .await
        .expect("session A");
    let session_b = store
        .admin()
        .sessions
        .create(user_b, Duration::from_secs(3600), None, None)
        .await
        .expect("session B");
    let bearer_a = format!(
        "Bearer {}",
        session_a.plaintext_token.clone().expect("token A")
    );
    let bearer_b = format!(
        "Bearer {}",
        session_b.plaintext_token.clone().expect("token B")
    );
    let cookie_a = format!(
        "nagent_session={}",
        session_a.plaintext_token.clone().expect("token A")
    );

    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).outbound_webhooks.enabled = true;
    Arc::make_mut(&mut builder.config)
        .outbound_webhooks
        .allowlist = allowlist;
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app =
        nagent_server::webhooks::outbound_routes::build_outbound_webhooks_router(state.clone())
            .layer(auth_layer)
            .with_state(state);

    (
        Harness {
            app,
            bearer: bearer_a,
            cookie: cookie_a,
            csrf: session_a.csrf_token.clone(),
        },
        store,
        user_a,
        bearer_b,
    )
}

/// The default test allowlist: the loopback literal resolves without
/// DNS in any sandbox and matches the egress allowlist check, so a
/// created target passes the creation-time SSRF pre-flight.
fn test_allowlist() -> Vec<String> {
    vec!["127.0.0.1".into()]
}

fn target_url() -> String {
    "http://127.0.0.1:9/hook".to_string()
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    call_auth(h, method, uri, bearer, None, None, body).await
}

#[allow(clippy::too_many_arguments)]
async fn call_auth(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    if let Some(c) = cookie {
        builder = builder.header(axum::http::header::COOKIE, c);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    let payload = match body {
        Some(v) => {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    (status, json)
}

fn create_body(name: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "url": target_url(),
    })
}

#[tokio::test]
async fn auth_required_then_full_crud() {
    let (h, _store, user_a, bearer_b) = boot("obw_crud", test_allowlist()).await;

    // Unauthenticated: nothing leaks.
    let (status, _) = call(&h, "GET", "/api/outbound-webhooks", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        None,
        Some(create_body("x")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Create.
    let (status, body) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(create_body("slack")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "slack");
    assert_eq!(body["url"], target_url());
    assert_eq!(body["enabled"], true);
    assert_eq!(body["events"], serde_json::json!(["run.finished"]));
    assert_eq!(body["has_hmac_secret"], false);
    assert!(body["id"].as_str().unwrap().parse::<Uuid>().is_ok());
    assert!(body["created_at"].as_str().is_some());
    // The sealed secret column must never appear in the response.
    assert!(body.get("hmac_secret").is_none());
    let target_id = body["id"].as_str().unwrap().to_string();

    // List reflects the row.
    let (status, body) = call(&h, "GET", "/api/outbound-webhooks", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["name"], "slack");

    // Duplicate name → 409.
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(create_body("slack")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Toggle enabled → the list reflects it.
    let (status, _) = call_auth(
        &h,
        "PATCH",
        &format!("/api/outbound-webhooks/{target_id}/enabled"),
        Some(&h.bearer),
        None,
        None,
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&h, "GET", "/api/outbound-webhooks", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["enabled"], false);

    // Delete → 204, then the list is empty; a second delete is a 404.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/outbound-webhooks/{target_id}"),
        Some(&h.bearer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&h, "GET", "/api/outbound-webhooks", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/outbound-webhooks/{target_id}"),
        Some(&h.bearer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The audit trail carries the target operations (kind only —
    // never the URL or the secret, AGENTS.md §6). The audit rows are
    // written by fire-and-forget tasks; give them a moment to land.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let kinds: Vec<String> = _store
        .raw_query_text_vec(
            "SELECT kind FROM auth_events WHERE kind LIKE 'outbound_webhook_%' ORDER BY occurred_at",
        )
        .await
        .unwrap();
    assert!(kinds.contains(&"outbound_webhook_create".to_string()));
    assert!(kinds.contains(&"outbound_webhook_enabled".to_string()));
    assert!(kinds.contains(&"outbound_webhook_delete".to_string()));
    let _ = user_a;
    let _ = bearer_b;
}

#[tokio::test]
async fn cross_user_isolation_is_a_404_never_a_leak() {
    let (h, _store, user_a, bearer_b) = boot("obw_iso", test_allowlist()).await;

    let (status, body) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(create_body("alice-target")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let target_id = body["id"].as_str().unwrap().to_string();

    // User B sees an empty list — alice's target is invisible.
    let (status, body) = call(&h, "GET", "/api/outbound-webhooks", Some(&bearer_b), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    // B cannot delete or toggle A's target: indistinguishable 404.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/outbound-webhooks/{target_id}"),
        Some(&bearer_b),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_auth(
        &h,
        "PATCH",
        &format!("/api/outbound-webhooks/{target_id}/enabled"),
        Some(&bearer_b),
        None,
        None,
        Some(serde_json::json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // And A's row survived untouched.
    let (status, body) = call(&h, "GET", "/api/outbound-webhooks", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["enabled"], true);
    let _ = user_a;
}

#[tokio::test]
async fn hmac_secret_is_sealed_and_never_returned() {
    let (h, store, _user_a, _bearer_b) = boot("obw_secret", test_allowlist()).await;

    let mut body = create_body("signed");
    body["hmac_secret"] = serde_json::Value::String("whsec_top_secret".to_string());
    let (status, resp) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp["has_hmac_secret"], true);
    // The wire response carries the flag only — never the plaintext,
    // never the sealed column value (AGENTS.md §6).
    assert!(resp.get("hmac_secret").is_none());
    let text = resp.to_string();
    assert!(!text.contains("whsec_top_secret"));

    // The DB column holds the sealed JSON (hex nonce + ciphertext),
    // not the plaintext.
    let sealed: String = store
        .raw_query_text_vec("SELECT hmac_secret FROM outbound_webhooks")
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("one target row");
    assert!(!sealed.contains("whsec_top_secret"));
    let parsed: serde_json::Value = serde_json::from_str(&sealed).unwrap();
    assert_eq!(parsed["nonce"].as_str().unwrap().len(), 24); // 12 bytes hex
    assert!(parsed["ciphertext"].as_str().is_some());
}

#[tokio::test]
async fn name_event_and_cap_validation() {
    let (h, _store, _user_a, _bearer_b) = boot("obw_validation", test_allowlist()).await;

    // Name: empty / too long / bad chars → 400.
    let mut body = create_body("");
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body.clone()),
    )
    .await;
    body["name"] = serde_json::Value::String("x".repeat(65));
    let (status2, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body.clone()),
    )
    .await;
    body["name"] = serde_json::Value::String("bad name!".to_string());
    let (status3, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(status2, StatusCode::BAD_REQUEST);
    assert_eq!(status3, StatusCode::BAD_REQUEST);

    // Events: a bad token → 400; a valid custom list round-trips.
    let mut body = create_body("events-bad");
    body["events"] = serde_json::json!([""]);
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut body = create_body("events-ok");
    body["events"] = serde_json::json!(["run.finished", "*"]);
    let (status, resp) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp["events"], serde_json::json!(["run.finished", "*"]));

    // Per-user cap: the default is 10 targets — create 10, the 11th
    // is a 409.
    for i in 0..9 {
        let (status, _) = call(
            &h,
            "POST",
            "/api/outbound-webhooks",
            Some(&h.bearer),
            Some(create_body(&format!("cap-{i}"))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "target {i} must create");
    }
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(create_body("cap-over")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn url_rejected_when_host_not_allowlisted_or_unparsable() {
    let (h, _store, _user_a, _bearer_b) = boot("obw_url", test_allowlist()).await;

    // Host outside the operator allowlist → 400 (fail-closed; the
    // allowlist check runs before any DNS lookup).
    let mut body = create_body("evil");
    body["url"] = serde_json::Value::String("http://evil.example/hook".to_string());
    let (status, resp) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(resp.to_string().contains("allowlist") || resp.to_string().contains("url"));

    // Non-HTTP scheme → 400.
    let mut body = create_body("ftp");
    body["url"] = serde_json::Value::String("ftp://127.0.0.1/hook".to_string());
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Garbage URL → 400.
    let mut body = create_body("garbage");
    body["url"] = serde_json::Value::String("not a url".to_string());
    let (status, _) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn empty_allowlist_is_fail_closed() {
    // No operator allowlist → the dispatcher would never deliver, so
    // the create route refuses every target up front.
    let (h, _store, _user_a, _bearer_b) = boot("obw_empty", vec![]).await;
    let (status, resp) = call(
        &h,
        "POST",
        "/api/outbound-webhooks",
        Some(&h.bearer),
        Some(create_body("never-fires")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(resp.to_string().contains("allowlist"));
}

#[tokio::test]
async fn cookie_mutations_require_csrf() {
    let (h, _store, _user_a, _bearer_b) = boot("obw_csrf", test_allowlist()).await;

    // Cookie auth without the CSRF header → 403 on the mutating verb.
    let (status, _) = call_auth(
        &h,
        "POST",
        "/api/outbound-webhooks",
        None,
        Some(&h.cookie),
        None,
        Some(create_body("csrf-probe")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // With the token → the create goes through.
    let (status, _) = call_auth(
        &h,
        "POST",
        "/api/outbound-webhooks",
        None,
        Some(&h.cookie),
        Some(&h.csrf),
        Some(create_body("csrf-ok")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = _bearer_b;
}

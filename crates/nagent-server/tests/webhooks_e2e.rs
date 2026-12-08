//! End-to-end tests for the inbound webhook receiver (plan
//! 1796658886857 Axis 3 §3.4 item 1, migration 0024):
//! `POST /api/webhooks/:source`.
//!
//! Covered: HMAC-SHA256 verification (`X-Hub-Signature-256`), delivery
//! dedupe (`X-GitHub-Delivery` → `UNIQUE(source, delivery_id)`), body
//! cap, per-IP rate limit (via a trusted proxy + `X-Forwarded-For`),
//! repo → owner mapping through the `github.dashboard_repos` vault
//! field, and the audit rows. The secret, the signature and the raw
//! payload never appear in any persisted row (AGENTS.md §6).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use nagent_server::credentials::{CredentialResolver, CredentialsKey, encrypt};
use nagent_server::http::build_router;
use nagent_server::webhooks::verify::hmac_sha256_hex;
use tower::ServiceExt;
use uuid::Uuid;

const SECRET: &str = "whsec-test-secret";
const REPO: &str = "octo/hello";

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
    store: nagent_db::Db,
    user_id: Uuid,
}

/// Boot the full router with auth + vault wired and the webhook secret
/// set; seed the caller's `github.dashboard_repos` with `octo/hello`.
async fn boot(tag: &str) -> Harness {
    let store = temp_store(tag).await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);
    let user_id = store
        .admin()
        .users
        .create(&format!("{tag}@example.com"), "Web", "local", Some(b"hash"))
        .await
        .expect("create user");
    let repos = encrypt(&key, &format!("[\"{REPO}\"]")).expect("seal repos");
    store
        .admin()
        .credentials
        .upsert(
            user_id,
            "github",
            &[("dashboard_repos".to_string(), repos.nonce, repos.ciphertext)],
        )
        .await
        .expect("upsert dashboard_repos");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).webhooks.github_secret = Some(SECRET.to_string());
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = build_router(state);
    Harness {
        app,
        store,
        user_id,
    }
}

fn signed_body(body: &str) -> (String, String) {
    let sig = format!(
        "sha256={}",
        hmac_sha256_hex(SECRET.as_bytes(), body.as_bytes())
    );
    (sig, body.to_string())
}

fn delivery_request(
    source: &str,
    body: &str,
    sig: &str,
    delivery: &str,
    event: &str,
) -> HttpRequest<Body> {
    HttpRequest::builder()
        .method("POST")
        .uri(format!("/api/webhooks/{source}"))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header("x-hub-signature-256", sig)
        .header("x-github-delivery", delivery)
        .header("x-github-event", event)
        .body(Body::from(body.to_string()))
        .expect("request builds")
}

fn push_payload(repo: &str) -> String {
    serde_json::json!({
        "action": "opened",
        "repository": { "full_name": repo },
        "pull_request": { "number": 7 }
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn valid_delivery_is_accepted_deduped_and_attributed() {
    let h = boot("wh_ok").await;
    let body = push_payload(REPO);
    let (sig, body) = signed_body(&body);

    let resp = h
        .app
        .clone()
        .oneshot(delivery_request(
            "github",
            &body,
            &sig,
            "d-1",
            "pull_request",
        ))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["status"], "accepted");
    assert_eq!(v["delivery"], "d-1");

    // Row persisted as pending, attributed to the user, hash only.
    let row = h
        .store
        .admin()
        .webhook_events
        .get("github", "d-1")
        .await
        .expect("get")
        .expect("row exists");
    assert_eq!(row.user_id, Some(h.user_id));
    assert_eq!(row.repo.as_deref(), Some(REPO));
    assert_eq!(row.event.as_deref(), Some("pull_request"));
    assert_eq!(row.status, "pending");
    assert_eq!(
        row.payload_sha256,
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(body.as_bytes()))
    );

    // Replay of the same delivery id → 202 duplicate, no second row.
    let resp = h
        .app
        .clone()
        .oneshot(delivery_request(
            "github",
            &body,
            &sig,
            "d-1",
            "pull_request",
        ))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["status"], "duplicate");
    let pending = h
        .store
        .admin()
        .webhook_events
        .pending(10)
        .await
        .expect("pending");
    assert_eq!(
        pending.len(),
        1,
        "replayed delivery must not insert a second row"
    );

    // Audit rows carry the kind + user, never the payload/signature.
    let kinds: i64 = h
        .store
        .raw_query_scalar_i64(
            "SELECT COUNT(*) FROM auth_events WHERE kind IN ('webhook_received','webhook_duplicate') AND provider = 'webhooks'",
        )
        .await
        .expect("audit count");
    assert_eq!(kinds, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_or_missing_signature_is_401_and_not_recorded() {
    let h = boot("wh_sig").await;
    let body = push_payload(REPO);
    let (good_sig, body) = signed_body(&body);
    let bad_sig = format!(
        "sha256={}",
        hmac_sha256_hex(b"wrong-secret", body.as_bytes())
    );

    let resp = h
        .app
        .clone()
        .oneshot(delivery_request("github", &body, &bad_sig, "d-bad", "push"))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let no_sig = HttpRequest::builder()
        .method("POST")
        .uri("/api/webhooks/github")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header("x-github-delivery", "d-nosig")
        .body(Body::from(body.clone()))
        .expect("request builds");
    let resp = h.app.clone().oneshot(no_sig).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // A valid signature for a DIFFERENT body must also fail (the HMAC
    // covers the raw bytes, so a swapped payload is rejected).
    let other = push_payload("octo/other");
    let resp = h
        .app
        .clone()
        .oneshot(delivery_request(
            "github", &other, &good_sig, "d-swap", "push",
        ))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let pending = h
        .store
        .admin()
        .webhook_events
        .pending(10)
        .await
        .expect("pending");
    assert!(
        pending.is_empty(),
        "rejected deliveries must not be persisted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_source_and_unknown_repo_are_rejected() {
    let h = boot("wh_404").await;
    let body = push_payload(REPO);
    let (sig, body) = signed_body(&body);

    let resp = h
        .app
        .clone()
        .oneshot(delivery_request("gitlab", &body, &sig, "d-g", "push"))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let other = push_payload("octo/not-configured");
    let (sig2, other) = signed_body(&other);
    let resp = h
        .app
        .clone()
        .oneshot(delivery_request("github", &other, &sig2, "d-u", "push"))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // The row is parked but unattributed (no user_id).
    let row = h
        .store
        .admin()
        .webhook_events
        .get("github", "d-u")
        .await
        .expect("get")
        .expect("row exists");
    assert_eq!(row.user_id, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_delivery_id_or_invalid_json_are_400() {
    let h = boot("wh_400").await;
    let body = push_payload(REPO);
    let (sig, body) = signed_body(&body);

    let no_delivery = HttpRequest::builder()
        .method("POST")
        .uri("/api/webhooks/github")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header("x-hub-signature-256", &sig)
        .body(Body::from(body.clone()))
        .expect("request builds");
    let resp = h.app.clone().oneshot(no_delivery).await.expect("oneshot");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let not_json = "this is not json";
    let (sig2, not_json) = signed_body(not_json);
    let resp = h
        .app
        .clone()
        .oneshot(delivery_request(
            "github", &not_json, &sig2, "d-json", "push",
        ))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn body_over_cap_is_413_before_the_handler() {
    let store = temp_store("wh_413").await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);
    store
        .admin()
        .users
        .create("big@example.com", "Big", "local", Some(b"hash"))
        .await
        .expect("create user");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).webhooks.github_secret = Some(SECRET.to_string());
    Arc::make_mut(&mut builder.config).webhooks.max_body_bytes = 64;
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = build_router(state);

    let body = push_payload(REPO);
    let (sig, body) = signed_body(&body);
    assert!(body.len() > 64);
    let resp = app
        .oneshot(delivery_request("github", &body, &sig, "d-big", "push"))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_secret_fails_closed_with_503() {
    let store = temp_store("wh_503").await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);
    store
        .admin()
        .users
        .create("nosec@example.com", "NoSec", "local", Some(b"hash"))
        .await
        .expect("create user");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    // github_secret stays None.
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = build_router(state);

    let body = push_payload(REPO);
    let (sig, body) = signed_body(&body);
    let resp = app
        .oneshot(delivery_request("github", &body, &sig, "d-nosec", "push"))
        .await
        .expect("oneshot");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_ip_rate_limit_returns_429_with_retry_after() {
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    let store = temp_store("wh_429").await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);
    let user_id = store
        .admin()
        .users
        .create("rl@example.com", "Rl", "local", Some(b"hash"))
        .await
        .expect("create user");
    let repos = encrypt(&key, &format!("[\"{REPO}\"]")).expect("seal repos");
    store
        .admin()
        .credentials
        .upsert(
            user_id,
            "github",
            &[("dashboard_repos".to_string(), repos.nonce, repos.ciphertext)],
        )
        .await
        .expect("upsert");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).webhooks.github_secret = Some(SECRET.to_string());
    Arc::make_mut(&mut builder.config)
        .rate_limit
        .webhooks_per_min = 2;
    // Trust loopback as a reverse proxy so X-Forwarded-For is honoured
    // and the bucket keys on the forwarded (remote) client IP.
    Arc::make_mut(&mut builder.config).trusted_proxies =
        nagent_server::config::TrustedProxiesConfig {
            cidrs: vec!["127.0.0.0/8".parse().expect("cidr")],
            loopback_bypass: true,
        };
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = rx.await;
        })
        .await;
    });
    std::mem::forget(tx);
    let url = format!("http://{addr}");
    let client = reqwest::Client::new();

    let mut statuses = Vec::new();
    for i in 0..3 {
        let body = push_payload(REPO);
        let (sig, body) = signed_body(&body);
        let resp = client
            .post(format!("{url}/api/webhooks/github"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("x-hub-signature-256", sig)
            .header("x-github-delivery", format!("d-rl-{i}"))
            .header("x-github-event", "push")
            .header("x-forwarded-for", "203.0.113.9")
            .body(body)
            .send()
            .await
            .expect("send");
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(
                resp.headers().contains_key(axum::http::header::RETRY_AFTER),
                "429 must carry Retry-After"
            );
        }
        statuses.push(resp.status());
        let _ = resp.bytes().await;
    }
    assert_eq!(
        statuses,
        vec![
            StatusCode::ACCEPTED,
            StatusCode::ACCEPTED,
            StatusCode::TOO_MANY_REQUESTS
        ],
        "the 3rd request from the same forwarded IP must be throttled (budget = 2/min)"
    );
}

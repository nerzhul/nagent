//! End-to-end tests for the per-user metrics endpoints (HL13):
//! the dedicated `GET/POST/DELETE /api/integrations/metrics/endpoints`
//! routes, the per-user isolation, and the AGENTS.md §6 guarantee
//! that the mTLS PEM material of the `metrics.endpoints` blob never
//! appears in any HTTP response body (list, upsert, delete, error).
//!
//! No wire fixture is needed: the endpoints are never probed at save
//! time — the egress posture is enforced at query time by the
//! `query_metrics` agent.

#![cfg(feature = "metrics-agent")]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

const FAKE_KEY_PEM: &str =
    "-----BEGIN PRIVATE KEY-----\nZmFrZUtleU1hdGVyaWFs\n-----END PRIVATE KEY-----";
const FAKE_CERT_PEM: &str =
    "-----BEGIN CERTIFICATE-----\nZmFrZUNlcnRNYXRlcmlhbA==\n-----END CERTIFICATE-----";
/// Everything that must never appear in a response body: the full
/// PEM blocks plus their inner base64 payloads.
const ALL_MATERIAL: &[&str] = &[
    FAKE_KEY_PEM,
    FAKE_CERT_PEM,
    "ZmFrZUtleU1hdGVyaWFs",
    "ZmFrZUNlcnRNYXRlcmlhbA==",
];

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
                "sqlite://file:metrics_endpoints_e2e_{tag}_{}?mode=memory&cache=shared",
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
    auth_store: nagent_db::Db,
}

async fn boot(tag: &str, max_endpoints: usize) -> Harness {
    use nagent_agents::ServiceRegistry;
    use nagent_agents::metrics_service::METRICS_SERVICE;
    use nagent_server::credentials::{CredentialResolver, CredentialsKey};

    let auth_store = temp_store(tag).await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(auth_store.clone(), key.clone(), None, None);

    let user_id = auth_store
        .admin()
        .users
        .create("metrics@example.com", "Metrics", "local", Some(b"hash"))
        .await
        .expect("create user");
    let bearer = bearer_for(&auth_store, user_id).await;

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:metrics_endpoints_e2e_app_{tag}_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    Arc::make_mut(&mut builder.config)
        .agents
        .metrics
        .max_endpoints = max_endpoints;
    let services = Arc::new(ServiceRegistry::new(&[METRICS_SERVICE]));
    let state = builder
        .with_auth(auth_store.clone())
        .with_credential_resolver(Arc::new(resolver), key.clone())
        .with_services(services)
        .build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let cred_routes =
        nagent_server::credentials::routes::build_protected_credentials_router(state.clone());
    let endpoints_routes =
        nagent_server::credentials::metrics_endpoints::build_metrics_endpoints_router(
            state.clone(),
        );
    let app = cred_routes
        .merge(endpoints_routes)
        .layer(auth_layer)
        .with_state(state.clone());

    Harness {
        app,
        bearer,
        auth_store,
    }
}

async fn bearer_for(store: &nagent_db::Db, user_id: Uuid) -> String {
    let session = store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create session");
    format!(
        "Bearer {}",
        session.plaintext_token.clone().expect("plaintext token")
    )
}

/// A second user on the SAME app — proves the vault isolation is
/// per-user, not per-process.
async fn second_user(h: &Harness) -> (Uuid, String) {
    let user_id = h
        .auth_store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"hash"))
        .await
        .expect("create second user");
    let bearer = bearer_for(&h.auth_store, user_id).await;
    (user_id, bearer)
}

struct Seen {
    bodies: Vec<String>,
}

impl Seen {
    fn new() -> Self {
        Self { bodies: Vec::new() }
    }

    fn assert_no_material(&self) {
        for body in &self.bodies {
            for material in ALL_MATERIAL {
                assert!(
                    !body.contains(material),
                    "AGENTS.md §6 violation: response body leaks PEM material {material}: {body}"
                );
            }
        }
    }
}

async fn get_with(
    h: &Harness,
    seen: &mut Seen,
    bearer: &str,
    uri: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("GET")
                .uri(uri)
                .header(axum::http::header::AUTHORIZATION, bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    seen.bodies.push(text.clone());
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn send_with(
    h: &Harness,
    seen: &mut Seen,
    bearer: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder()
        .method(method)
        .uri(uri)
        .header(axum::http::header::AUTHORIZATION, bearer);
    let body = match body {
        Some(v) => {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    seen.bodies.push(text.clone());
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json)
}

async fn get(h: &Harness, seen: &mut Seen, uri: &str) -> (StatusCode, serde_json::Value) {
    get_with(h, seen, &h.bearer, uri).await
}

async fn send(
    h: &Harness,
    seen: &mut Seen,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    send_with(h, seen, &h.bearer, method, uri, body).await
}

const LIST_URI: &str = "/api/integrations/metrics/endpoints";

#[tokio::test]
async fn endpoints_crud_and_never_echo() {
    let h = boot("crud", 8).await;
    let mut seen = Seen::new();

    let (status, body) = get(&h, &mut seen, LIST_URI).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["default_endpoint"], "default");
    assert_eq!(body["endpoints"].as_array().unwrap().len(), 0);

    let (status, body) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({
            "name": "prod",
            "base_url": "https://vm.example.com:8428",
            "host_allowlist": ["vm.example.com"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "add endpoint: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["updated"], false);
    assert_eq!(body["endpoint"]["name"], "prod");
    assert_eq!(body["endpoint"]["has_client_key"], false);

    let (status, body) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({
            "name": "mtls",
            "base_url": "https://vm-internal.example.com:8428",
            "client_cert": FAKE_CERT_PEM,
            "client_key": FAKE_KEY_PEM,
            "ca_cert": FAKE_CERT_PEM
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "add mtls endpoint: {body}");
    assert_eq!(body["endpoint"]["has_client_key"], true);
    assert_eq!(body["endpoint"]["has_client_cert"], true);
    assert_eq!(body["endpoint"]["has_ca_cert"], true);

    let (status, body) = get(&h, &mut seen, LIST_URI).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = body["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["prod", "mtls"]);

    // Update without the PEM fields preserves the saved material.
    let (status, body) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({
            "name": "mtls",
            "base_url": "https://vm-internal-2.example.com:8428"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["updated"], true);
    assert_eq!(
        body["endpoint"]["base_url"],
        "https://vm-internal-2.example.com:8428"
    );
    assert_eq!(
        body["endpoint"]["has_client_key"], true,
        "omitted key field preserves"
    );

    // Refusals: bad name, reserved name, bad URL.
    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "Bad Name", "base_url": "https://x.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "default", "base_url": "https://x.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "\"default\" is reserved");
    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "bad-url", "base_url": "ftp://x.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The default endpoint repoints through the generic credentials
    // PUT, and the current default cannot be deleted.
    let (status, _) = send(
        &h,
        &mut seen,
        "PUT",
        "/api/integrations/metrics/credentials",
        Some(serde_json::json!({"fields": {"default_endpoint": "mtls"}})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = get(&h, &mut seen, LIST_URI).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["default_endpoint"], "mtls");
    let (status, _) = send(
        &h,
        &mut seen,
        "DELETE",
        "/api/integrations/metrics/endpoints/mtls",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cannot delete the default endpoint"
    );

    let (status, _) = send(
        &h,
        &mut seen,
        "PUT",
        "/api/integrations/metrics/credentials",
        Some(serde_json::json!({"fields": {"default_endpoint": ""}})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(
        &h,
        &mut seen,
        "DELETE",
        "/api/integrations/metrics/endpoints/mtls",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = get(&h, &mut seen, LIST_URI).await;
    assert_eq!(body["endpoints"].as_array().unwrap().len(), 1);

    let (status, _) = send(
        &h,
        &mut seen,
        "DELETE",
        "/api/integrations/metrics/endpoints/ghost",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    seen.assert_no_material();
}

#[tokio::test]
async fn endpoints_cap_is_enforced() {
    let h = boot("cap", 1).await;
    let mut seen = Seen::new();
    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "one", "base_url": "https://one.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "two", "base_url": "https://two.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "max_endpoints=1 reached");
    // Updating the existing entry still works at the cap.
    let (status, body) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "one", "base_url": "https://one-b.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["updated"], true);
    seen.assert_no_material();
}

#[tokio::test]
async fn two_users_never_see_each_others_endpoints() {
    let h = boot("isolation", 8).await;
    let mut seen = Seen::new();
    let (other_id, other_bearer) = second_user(&h).await;

    let (status, _) = send(
        &h,
        &mut seen,
        "POST",
        LIST_URI,
        Some(serde_json::json!({
            "name": "a-private",
            "base_url": "https://a.example.com",
            "client_key": FAKE_KEY_PEM
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // B's list is empty; B cannot delete A's endpoint; B cannot even
    // see A's name.
    let (status, body) = get_with(&h, &mut seen, &other_bearer, LIST_URI).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["endpoints"].as_array().unwrap().len(), 0);
    let (status, _) = send_with(
        &h,
        &mut seen,
        &other_bearer,
        "DELETE",
        "/api/integrations/metrics/endpoints/a-private",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // B adds its own; both lists stay separate.
    let (status, _) = send_with(
        &h,
        &mut seen,
        &other_bearer,
        "POST",
        LIST_URI,
        Some(serde_json::json!({"name": "b-private", "base_url": "https://b.example.com"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = get_with(&h, &mut seen, &other_bearer, LIST_URI).await;
    let names: Vec<&str> = body["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["b-private"]);
    let (_, body) = get(&h, &mut seen, LIST_URI).await;
    let names: Vec<&str> = body["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a-private"]);

    seen.assert_no_material();
    let _ = other_id;
}

//! `memories_e2e` — the X5 personal memory browser HTTP contract
//! (plan 1797586592010 §5.4).
//!
//! Covers the metadata-only list/search contract, the explicit
//! detail reveal, the credential-scan refusal, the optimistic
//! revision edit (409 on stale), CSRF on mutations, cross-user
//! isolation, and the key-less 503 degradation.
//!
//! Mirrors the in-memory sqlite harness used by `auth_gating.rs`:
//! the state is built through `testing::app_state()` with an auth
//! store + a credentials key, and requests authenticate via the
//! bearer session token (CSRF-exempt) or the session cookie (CSRF
//! enforced).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use nagent_server::config::{AuthBackendKind, AuthConfig, AuthDbConfig};
use nagent_server::credentials::key::CredentialsKey;
use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use tower::ServiceExt;
use uuid::Uuid;

fn test_key() -> Arc<CredentialsKey> {
    Arc::new(CredentialsKey::from_hex(&"cd".repeat(32)).expect("64-hex test key"))
}

struct Harness {
    app: axum::Router,
    bearer: String,
    cookie: String,
    user: Uuid,
    other: Uuid,
    store: nagent_db::Db,
    key: Arc<CredentialsKey>,
}

async fn boot(with_key: bool) -> Harness {
    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:mem_e2e_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let opts: nagent_db::DbOptions = (&auth_cfg).into();
    let store = nagent_db::Db::connect(&opts).await.expect("store connects");
    store.migrate().await.expect("migrations run");

    let key = test_key();
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg;
    builder = builder.with_auth(store.clone());
    if with_key {
        builder.credentials_key = Some(key.clone());
    }
    let state = builder.build();

    let user = store
        .admin()
        .users
        .create(
            &format!("mb-{}@example.com", Uuid::new_v4()),
            "Mb",
            "local",
            Some(b"hash"),
        )
        .await
        .expect("create user");
    let other = store
        .admin()
        .users
        .create(
            &format!("mb2-{}@example.com", Uuid::new_v4()),
            "Mb2",
            "local",
            Some(b"hash"),
        )
        .await
        .expect("create other");
    let session = store
        .admin()
        .sessions
        .create(user, std::time::Duration::from_secs(60), None, None)
        .await
        .expect("create session");
    let token = session.plaintext_token.clone().expect("token");
    let cookie_name = state.config.auth.cookie_name();
    let app = build_router(state);

    Harness {
        app,
        bearer: format!("Bearer {token}"),
        cookie: format!("{cookie_name}={token}"),
        user,
        other,
        store,
        key,
    }
}

/// Seed one encrypted personal memory through the repository (the
/// same shape the `memory_store` agent writes).
async fn seed_memory(h: &Harness, user: Uuid, subject: &str, value: &str, tags: &str) -> Uuid {
    let sealed =
        nagent_server::credentials::crypto::encrypt(&h.key, value).expect("encrypt seed value");
    h.store
        .for_user(user)
        .memories()
        .upsert(nagent_db::types::NewMemoryRequest {
            subject: subject.to_string(),
            predicate: "name".to_string(),
            value_nonce: sealed.nonce,
            value_ciphertext: sealed.ciphertext,
            notes_nonce: None,
            notes_ciphertext: None,
            tags: tags.to_string(),
            confidence: 1.0,
            source_session_id: None,
            source_kind: "user_stated".to_string(),
        })
        .await
        .expect("seed memory")
}

async fn get(app: &axum::Router, uri: &str, bearer: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn patch(
    app: &axum::Router,
    uri: &str,
    bearer: &str,
    body: serde_json::Value,
    csrf: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method("PATCH")
        .uri(uri)
        .header(header::AUTHORIZATION, bearer)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn list_is_metadata_only_and_search_ranks_without_plaintext() {
    let h = boot(true).await;
    let _doctor_id = seed_memory(&h, h.user, "doctor", "Dr Martin", "medical").await;
    let allergy_id = seed_memory(&h, h.user, "allergy", "penicillin", "medical").await;

    // Plain list: metadata only — no plaintext anywhere in the body.
    let resp = get(&h.app, "/api/memories", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r["subject"].is_string()));
    assert!(rows.iter().all(|r| r["revision"].is_string()));
    let raw = body.to_string();
    assert!(!raw.contains("Dr Martin"), "list must not carry plaintext");
    assert!(!raw.contains("penicillin"));

    // Search: the hit carries the rank, still no plaintext.
    let resp = get(&h.app, "/api/memories?q=penicillin", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "the BM25 hit");
    assert_eq!(rows[0]["id"].as_str().unwrap(), allergy_id.to_string());
    assert!(rows[0]["rank"].as_f64().unwrap() > 0.0);
    assert!(!body.to_string().contains("penicillin"));

    // Pagination is deterministic.
    let page = get(&h.app, "/api/memories?limit=1&offset=0", &h.bearer).await;
    let body = body_json(page).await;
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
    assert_eq!(body["total"], 2);
}

#[tokio::test]
async fn detail_reveals_plaintext_only_for_the_owner() {
    let h = boot(true).await;
    let id = seed_memory(&h, h.user, "doctor", "Dr Martin", "medical").await;

    let resp = get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["value"], "Dr Martin");
    assert!(body["revision"].is_string());

    // A foreign id is an indistinguishable 404.
    let foreign_session = h
        .store
        .admin()
        .sessions
        .create(h.other, std::time::Duration::from_secs(60), None, None)
        .await
        .unwrap();
    let foreign_token = foreign_session.plaintext_token.unwrap();
    let resp = get(
        &h.app,
        &format!("/api/memories/{id}"),
        &format!("Bearer {foreign_token}"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn detail_refuses_credential_like_content_with_422() {
    let h = boot(true).await;
    // The agent path refuses secrets, but a row can exist from an
    // out-of-band write — the detail surface must refuse it too.
    let id = seed_memory(
        &h,
        h.user,
        "leak",
        "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "",
    )
    .await;
    let resp = get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = body_json(resp).await;
    let err = body["error"].as_str().unwrap();
    assert!(err.contains("credential marker"));
    assert!(
        !err.contains("ghp_"),
        "the refusal must not echo the matched value"
    );
    // Forget stays available for the refused row.
    let del = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header("x-csrf-token", "ignored")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Bearer auth is CSRF-exempt, so the DELETE succeeds.
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn edit_requires_csrf_on_cookies_and_honours_revisions() {
    let h = boot(true).await;
    let id = seed_memory(&h, h.user, "doctor", "Dr Martin", "medical").await;
    let detail = body_json(get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await).await;
    let revision = detail["revision"].as_str().unwrap().to_string();

    let edit = serde_json::json!({
        "subject": "doctor",
        "predicate": "name",
        "tags": "medical, cardiology",
        "value": "Dr Martin Smith",
        "confidence": 0.9,
        "expected_revision": revision,
    });

    // Cookie auth WITHOUT the CSRF header is refused.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/memories/{id}"))
                .header(header::COOKIE, h.cookie.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(edit.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Bearer auth + the current revision succeeds and returns a new
    // token; the old one is now stale.
    let resp = patch(
        &h.app,
        &format!("/api/memories/{id}"),
        &h.bearer,
        edit.clone(),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let new_revision = body["revision"].as_str().unwrap().to_string();
    assert_ne!(new_revision, revision);

    // The stale revision is a 409.
    let mut stale = edit;
    stale["expected_revision"] = serde_json::Value::String(revision);
    let resp = patch(
        &h.app,
        &format!("/api/memories/{id}"),
        &h.bearer,
        stale,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // The edited content is visible through the detail.
    let detail = body_json(get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await).await;
    assert_eq!(detail["value"], "Dr Martin Smith");
    assert_eq!(detail["tags"], "medical, cardiology");
}

#[tokio::test]
async fn edit_refuses_credential_content_and_invalid_kind_of_input() {
    let h = boot(true).await;
    let id = seed_memory(&h, h.user, "doctor", "Dr Martin", "").await;
    let detail = body_json(get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await).await;
    let revision = detail["revision"].as_str().unwrap().to_string();

    let bad = serde_json::json!({
        "subject": "doctor",
        "predicate": "name",
        "value": "sk-ant-000000000000000000000000000000000000",
        "expected_revision": revision,
    });
    let resp = patch(&h.app, &format!("/api/memories/{id}"), &h.bearer, bad, None).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = body_json(resp).await;
    let err = body["error"].as_str().unwrap().to_string();
    assert!(err.contains("credential marker"));
    assert!(!err.contains("sk-ant"));

    // An empty subject is a 400.
    let empty = serde_json::json!({
        "subject": "  ",
        "predicate": "name",
        "value": "x",
        "expected_revision": revision,
    });
    let resp = patch(
        &h.app,
        &format!("/api/memories/{id}"),
        &h.bearer,
        empty,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn forget_is_owner_scoped() {
    let h = boot(true).await;
    let id = seed_memory(&h, h.user, "doctor", "Dr Martin", "").await;

    // The foreign user cannot see or delete it.
    let foreign_session = h
        .store
        .admin()
        .sessions
        .create(h.other, std::time::Duration::from_secs(60), None, None)
        .await
        .unwrap();
    let foreign_token = foreign_session.plaintext_token.unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/memories/{id}"))
                .header(header::AUTHORIZATION, format!("Bearer {foreign_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // The owner forgets it.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn keyless_deployment_keeps_metadata_and_refuses_plaintext() {
    let h = boot(false).await;
    // The row is seeded with the harness key on the CLIENT side; the
    // keyless SERVER cannot decrypt it — that is exactly the
    // deployment this test models.
    let id = seed_memory(&h, h.user, "doctor", "Dr Martin", "medical").await;

    // The metadata list still works.
    let resp = get(&h.app, "/api/memories", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"].as_array().unwrap().len(), 1);

    // The taxonomy LIKE search degrades to plaintext columns only.
    let resp = get(&h.app, "/api/memories?q=doctor", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Plaintext detail + edit refuse with a clear 503.
    let resp = get(&h.app, &format!("/api/memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let edit = serde_json::json!({
        "subject": "doctor",
        "predicate": "name",
        "value": "x",
        "expected_revision": "irrelevant",
    });
    let resp = patch(
        &h.app,
        &format!("/api/memories/{id}"),
        &h.bearer,
        edit,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Forget stays available even without a key.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn anonymous_callers_are_rejected() {
    let h = boot(true).await;
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/memories")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

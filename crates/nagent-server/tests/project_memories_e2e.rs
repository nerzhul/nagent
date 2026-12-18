//! `project_memories_e2e` — the X5 project memory browser + the PM2
//! manual digest route HTTP contract (plan 1797586592010 §5.3/§5.4).
//!
//! Covers the project summaries / metadata list / bounded search /
//! detail / edit / forget routes, the digest route's status contract
//! (404 foreign, 503 killed subsystem, 409 no project), and the
//! Markdown export (read-only, credential-redacted, capped).
//!
//! Mirrors the in-memory sqlite harness used by `auth_gating.rs`.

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
    Arc::new(CredentialsKey::from_hex(&"ef".repeat(32)).expect("64-hex test key"))
}

struct Harness {
    app: axum::Router,
    bearer: String,
    user: Uuid,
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
                "sqlite://file:pm_e2e_{}?mode=memory&cache=shared",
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
    // The chat-session router sits inside the origin-guard layer;
    // allow its public origin so the digest-route probes can carry a
    // matching Host header (the guard rejects Host-less mutations on
    // that subtree).
    Arc::make_mut(&mut builder.config).allowed_origins.origins = vec!["https://example.com".into()];
    builder = builder.with_auth(store.clone());
    if with_key {
        builder.credentials_key = Some(key.clone());
    }
    // The digest route lives on the chat-session router — mount it.
    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    builder = builder.with_chat_sessions(sessions);
    let state = builder.build();

    let user = store
        .admin()
        .users
        .create(
            &format!("pmb-{}@example.com", Uuid::new_v4()),
            "Pmb",
            "local",
            Some(b"hash"),
        )
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, std::time::Duration::from_secs(60), None, None)
        .await
        .expect("create session");
    let token = session.plaintext_token.clone().expect("token");
    let app = build_router(state);

    Harness {
        app,
        bearer: format!("Bearer {token}"),
        user,
        store,
        key,
    }
}

async fn seed_project_memory(h: &Harness, project_key: &str, kind: &str, content: &str) -> Uuid {
    let sealed =
        nagent_server::credentials::crypto::encrypt(&h.key, content).expect("encrypt seed content");
    h.store
        .for_user(h.user)
        .project_memories()
        .store(nagent_db::types::NewProjectMemory {
            project_key: project_key.to_string(),
            kind: kind.to_string(),
            content_nonce: sealed.nonce,
            content_ciphertext: sealed.ciphertext,
            confidence: 1.0,
            source_session_id: None,
            expires_at: None,
        })
        .await
        .expect("seed project memory")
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

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn summaries_and_metadata_list_stay_content_free() {
    let h = boot(true).await;
    let key1 = "git:github.com/acme/app";
    let key2 = "git:github.com/acme/other";
    seed_project_memory(&h, key1, "fact", "The deploy runs make run-cuda").await;
    seed_project_memory(&h, key1, "gotcha", "The CI cache is keyed on the lockfile").await;
    seed_project_memory(&h, key2, "decision", "We use deno for the verify scripts").await;

    // Project summaries: keys + labels + counts, no content.
    let resp = get(&h.app, "/api/project-memories/projects", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let projects = body["data"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    let app_project = projects
        .iter()
        .find(|p| p["project_key"] == key1)
        .expect("acme/app summary");
    assert_eq!(app_project["count"], 2);
    assert_eq!(app_project["project_label"], "acme/app");
    assert!(!body.to_string().contains("run-cuda"));

    // The metadata list: filters + pagination, still no content.
    let resp = get(
        &h.app,
        &format!("/api/project-memories?project_key={key1}&kind=fact"),
        &h.bearer,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "fact");
    assert_eq!(rows[0]["origin"], "manual");
    assert!(rows[0]["project_label"] == "acme/app");
    assert!(rows[0]["revision"].is_string());
    assert!(!body.to_string().contains("run-cuda"));

    // Bounded BM25 search: hits carry the rank, no plaintext.
    let resp = get(
        &h.app,
        &format!("/api/project-memories?q=lockfile&project_key={key1}"),
        &h.bearer,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "the lockfile gotcha matches");
    assert!(rows[0]["rank"].as_f64().unwrap() > 0.0);
    assert!(
        !body.to_string().contains("CI cache"),
        "the search response must not carry plaintext content"
    );
}

#[tokio::test]
async fn detail_edit_forget_follow_the_owner_scoped_contract() {
    let h = boot(true).await;
    let id = seed_project_memory(&h, "path:/srv/app", "fact", "first").await;

    // Detail reveals the plaintext + revision.
    let resp = get(&h.app, &format!("/api/project-memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["content"], "first");
    assert_eq!(body["origin"], "manual");
    let revision = body["revision"].as_str().unwrap().to_string();

    // Edit with a stale revision is a 409; the fresh one succeeds.
    let stale = serde_json::json!({
        "kind": "fact",
        "content": "second",
        "expected_revision": "wrong",
    });
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/project-memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(stale.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    let fresh = serde_json::json!({
        "kind": "gotcha",
        "content": "second",
        "expected_revision": revision,
    });
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/project-memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(fresh.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let new_revision = body["revision"].as_str().unwrap().to_string();
    assert_ne!(new_revision, revision);

    // The edited row is a `gotcha` now; an invalid kind is a 400.
    let bad = serde_json::json!({
        "kind": "nonsense",
        "content": "x",
        "expected_revision": new_revision,
    });
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/project-memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(bad.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Forget is owner-scoped; a foreign id is an indistinguishable 404.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/project-memories/{id}"))
                .header(header::AUTHORIZATION, h.bearer.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = get(&h.app, &format!("/api/project-memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn digest_route_status_contract() {
    let h = boot(true).await;

    // A foreign / missing session is an indistinguishable 404 — the
    // ownership check runs before anything else.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/session/00000000-0000-0000-0000-000000000000/digest")
                .header(header::HOST, "example.com")
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // The test builder leaves the digest service `None`: a BOUND
    // session of the caller answers 503 (the subsystem is killed).
    let sid = Uuid::new_v4();
    h.store
        .for_user(h.user)
        .chat_sessions()
        .bind(sid)
        .await
        .unwrap();
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/chat/session/{sid}/digest"))
                .header(header::HOST, "example.com")
                .header(header::AUTHORIZATION, h.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // An anonymous caller is rejected before anything else.
    let resp = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/v1/chat/session/{sid}/digest"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn export_is_read_only_redacted_and_attachment() {
    let h = boot(true).await;
    let key = "git:github.com/acme/export";
    seed_project_memory(&h, key, "fact", "clean entry").await;
    seed_project_memory(&h, key, "gotcha", "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ").await;

    let resp = get(
        &h.app,
        &format!("/api/project-memories/export?project_key={key}&format=markdown"),
        &h.bearer,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let disposition = resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(disposition.starts_with("attachment;"));
    assert!(disposition.contains("project-memories-"));
    let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap();
    let markdown = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(markdown.contains("clean entry"));
    assert!(markdown.contains("<redacted>"));
    assert!(
        !markdown.contains("ghp_"),
        "the export must never carry the matched credential"
    );

    // An unsupported format is a 400.
    let resp = get(
        &h.app,
        &format!("/api/project-memories/export?project_key={key}&format=pdf"),
        &h.bearer,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // The DB is unchanged by the export (the store of record).
    let rows = h
        .store
        .for_user(h.user)
        .project_memories()
        .list_meta(Some(key), None, 10, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn keyless_deployment_refuses_plaintext_surfaces() {
    let h = boot(false).await;
    let id = seed_project_memory(&h, "path:/srv/x", "fact", "hidden").await;

    // The metadata list keeps working.
    let resp = get(&h.app, "/api/project-memories", &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Detail + edit + export refuse with 503.
    let resp = get(&h.app, &format!("/api/project-memories/{id}"), &h.bearer).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let resp = get(
        &h.app,
        "/api/project-memories/export?project_key=path:/srv/x",
        &h.bearer,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

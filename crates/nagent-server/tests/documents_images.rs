//! X14 — image upload e2e for `POST /v1/documents`.
//!
//! The upload route's image path stores the raw bytes, skips text
//! extraction, and answers with the image MIME + a `data_url`
//! preview. The allow-list is operator-driven; the stricter
//! `max_image_bytes` cap fires before the generic one. The proxy
//! side (`[image:<uuid>]` → `image_url` parts) is unit-tested in
//! `src/llm/proxy/images.rs` and resolves the rows this file
//! produces.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};
use nagent_db::AuthUser;
use nagent_server::chat::sessions::ChatSessions;
use nagent_server::config::DocumentsConfig;
use nagent_server::documents::DocumentStore;
use nagent_server::testing::app_state;
use serde_json::Value;
use tower::ServiceExt as _;
use uuid::Uuid;

/// A valid 70-byte 1×1 PNG — the upload route never parses image
/// bytes (no text extraction on the image path), but keeping a real
/// PNG makes the fixture honest.
const MINIMAL_PNG: [u8; 70] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 252, 207, 192, 80, 15, 0, 4,
    133, 1, 128, 132, 169, 140, 33, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

const BOUNDARY: &str = "----nagentX14testboundary921337";

/// In-memory sqlite store + a bound `(user, session)` pair + a
/// documents-enabled `AppState` over a private cache dir, with the
/// caller's `[documents]` overrides.
async fn image_test_rig(
    docs: DocumentsConfig,
    email: &str,
) -> (
    nagent_db::Db,
    Uuid,
    Uuid,
    AuthUser,
    Arc<nagent_server::AppState>,
    std::path::PathBuf,
) {
    let cache_dir = std::env::temp_dir().join(format!(
        "nagent-x14-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    std::fs::create_dir_all(&cache_dir).unwrap();

    let cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![nagent_server::config::AuthBackendKind::Local],
        public_url: "http://127.0.0.1:0".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: "sqlite::memory:".into(),
            max_connections: 1,
            auto_migrate: true,
        },
        password: Default::default(),
        oidc: Default::default(),
        passkey: Default::default(),
        credentials: Default::default(),
    };
    let opts: nagent_db::DbOptions = (&cfg).into();
    let store = nagent_db::Db::connect(&opts).await.expect("store connects");
    store.migrate().await.expect("migrations run");

    let user_id = store
        .admin()
        .users
        .create(email, "Img", "local", None)
        .await
        .expect("user create");
    let session_id = Uuid::new_v4();
    ChatSessions::new(store.admin().chat_sessions.clone())
        .bind(session_id, user_id)
        .await
        .expect("session bind");

    let mut builder = app_state();
    let doc_cfg = DocumentsConfig {
        enabled: true,
        cache_dir: cache_dir.clone(),
        ..docs
    };
    Arc::make_mut(&mut builder.config).documents = doc_cfg;
    builder.auth_store = Some(store.clone());
    builder.chat_sessions = Some(ChatSessions::new(store.admin().chat_sessions.clone()));
    builder.documents = Some(DocumentStore::new(
        store.clone(),
        100_000,
        20,
        20_000,
        cache_dir.clone(),
        0,
        30,
    ));
    let state = builder.build();

    let auth_user = AuthUser {
        id: user_id,
        email: email.to_string(),
        display_name: "Img".into(),
        provider: "local".into(),
        roles: vec![],
        created_at: chrono::Utc::now(),
        csrf_token: "unused-bearer".into(),
        session_expires_at: chrono::Utc::now() + Duration::from_secs(3600),
        session_token_hash: nagent_db::types::sha256_of(b"test"),
        // Bearer skips the CSRF check (bearer clients cannot be
        // tricked into cross-site submissions).
        session_source: nagent_db::SessionSource::Bearer,
    };

    (store, user_id, session_id, auth_user, state, cache_dir)
}

/// Build a multipart `POST /v1/documents` request carrying `file`
/// with the given filename + bytes, authenticated as the rig user.
fn upload_request(
    session_id: Uuid,
    auth_user: AuthUser,
    filename: &str,
    bytes: &[u8],
) -> axum::http::Request<Body> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());

    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/documents")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header("x-chat-session-id", session_id.to_string())
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut().insert(auth_user);
    req
}

async fn upload_response(
    state: Arc<nagent_server::AppState>,
    req: axum::http::Request<Body>,
) -> (StatusCode, Value) {
    // Mirror `build_documents_router`'s wiring, but construct the
    // state-applied router directly so the test can `oneshot` it
    // (the production helper keeps the outer state type for the
    // app-envelope merge).
    let body_cap = state.config.documents.max_file_size_bytes;
    let handler_state = nagent_server::documents::routes::DocumentHandlerState {
        store: state
            .documents
            .as_ref()
            .expect("rig wires a document store")
            .store
            .clone(),
        cfg: state.config.documents.clone(),
        app: state,
    };
    let router = Router::new()
        .route(
            "/v1/documents",
            axum::routing::post(nagent_server::documents::routes::upload_handler),
        )
        // Mirror `mount_documents`: the production router carries a
        // `DefaultBodyLimit` at `max_file_size_bytes` so the handler
        // (not the framework) owns the size rejection.
        .layer(axum::extract::DefaultBodyLimit::max(body_cap))
        .with_state(handler_state);
    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn image_upload_stores_bytes_and_returns_data_url() {
    let (store, user_id, session_id, auth_user, state, cache_dir) =
        image_test_rig(DocumentsConfig::default(), "img@example.com").await;

    let (status, body) = upload_response(
        state,
        upload_request(session_id, auth_user, "shot.png", &MINIMAL_PNG),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["mime"], "image/png");
    assert_eq!(body["name"], "shot.png");
    assert_eq!(body["extracted_chars"], 0);
    assert!(body["page_count"].is_null());
    // The data URL preview: standard base64 of the exact bytes.
    let data_url = body["data_url"]
        .as_str()
        .expect("data_url on image uploads");
    assert!(data_url.starts_with("data:image/png;base64,"), "{data_url}");
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(MINIMAL_PNG);
    assert!(data_url.ends_with(&encoded), "{data_url}");

    // The row landed in the DB scoped to (user, session) and the
    // raw bytes are on disk under the cache dir.
    let id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");
    let row = store
        .for_user(user_id)
        .documents()
        .get_for_session(id, session_id)
        .await
        .expect("lookup")
        .expect("row inserted");
    assert_eq!(row.mime, "image/png");
    assert_eq!(row.size_bytes, MINIMAL_PNG.len() as u64);
    let on_disk = std::fs::read(&row.disk_path).expect("file on disk");
    assert_eq!(on_disk, MINIMAL_PNG.to_vec());
    // Sanity: everything lives under the private cache dir.
    assert!(row.disk_path.starts_with(&cache_dir));

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[tokio::test]
async fn oversized_image_is_rejected_against_the_image_cap() {
    let (_store, _user_id, session_id, auth_user, state, cache_dir) =
        image_test_rig(DocumentsConfig::default(), "img-big@example.com").await;
    // 11 MiB payload — over the 10 MiB default `max_image_bytes`
    // but under the 20 MiB generic `max_file_size_bytes`, so the
    // image-specific cap is the one that must fire.
    let big = vec![0u8; 11 * 1024 * 1024];
    let (status, body) = upload_response(
        state,
        upload_request(session_id, auth_user, "big.png", &big),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    // Nothing was written to disk.
    let entries = std::fs::read_dir(&cache_dir).unwrap().count();
    assert_eq!(entries, 0, "the rejected upload must leave no file");
    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[tokio::test]
async fn disallowed_image_type_is_rejected() {
    let (_store, _user_id, session_id, auth_user, state, cache_dir) =
        image_test_rig(DocumentsConfig::default(), "img-svg@example.com").await;
    // SVG is script-bearing and not in the default allow-list —
    // its extension is not in the image map, so the upload is
    // unsupported (415), never stored.
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec();
    let (status, body) = upload_response(
        state,
        upload_request(session_id, auth_user, "art.svg", &svg),
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{body}");
    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[tokio::test]
async fn image_allow_list_is_operator_driven() {
    // Narrow the allow-list to gif only: the PNG upload must now be
    // rejected with 415, proving the list drives the image path.
    let (_store, _user_id, session_id, auth_user, state, cache_dir) = image_test_rig(
        DocumentsConfig {
            allowed_image_types: vec!["image/gif".into()],
            ..Default::default()
        },
        "img-gif@example.com",
    )
    .await;
    let (status, body) = upload_response(
        state,
        upload_request(session_id, auth_user, "shot.png", &MINIMAL_PNG),
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{body}");
    let _ = std::fs::remove_dir_all(&cache_dir);
}

//! End-to-end test for the system prompt preset routes (plan P2-1
//! A3): `GET /api/prompt-presets` + `GET /api/prompt-presets/{name}` —
//! auth gating, the merged catalogue (embedded + operator directory),
//! the operator-wins collision rule, and the 404 contract for unknown
//! or unsafe names.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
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
}

async fn boot_with_presets_dir(presets_dir: Option<String>) -> Harness {
    let store = temp_store("prompt_presets_e2e").await;
    let user = store
        .admin()
        .users
        .create("presets@example.com", "P", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("session");
    let bearer = format!("Bearer {}", session.plaintext_token.clone().expect("token"));

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:prompt_presets_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    Arc::make_mut(&mut builder.config).llm.prompt_presets_dir = presets_dir;

    let state = builder.with_auth(store).build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::prompt_presets::build_prompt_presets_router()
        .layer(auth_layer)
        .with_state(state);
    Harness { app, bearer }
}

async fn boot() -> Harness {
    boot_with_presets_dir(None).await
}

async fn call_text(h: &Harness, uri: &str, bearer: Option<&str>) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method("GET").uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn catalog_requires_auth_then_lists_the_embedded_presets() {
    let h = boot().await;

    let (status, _body) = call_text(&h, "/api/prompt-presets", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call_text(&h, "/api/prompt-presets", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).expect("json body");
    let names: Vec<&str> = v["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|row| row["name"].as_str().expect("name"))
        .collect();
    for expected in ["code-reviewer", "concise-translator", "sre-copilot"] {
        assert!(names.contains(&expected), "missing {expected} in {names:?}");
    }
    assert_eq!(v["count"], v["data"].as_array().unwrap().len());
}

#[tokio::test]
async fn operator_dir_merges_with_the_embedded_presets_and_wins_collisions() {
    let dir = std::env::temp_dir().join(format!("nagent-presets-e2e-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("my-preset.md"), "# Operator preset").unwrap();
    std::fs::write(dir.join("concise-translator.md"), "# Overridden").unwrap();
    std::fs::write(dir.join("notes.txt"), "not a preset").unwrap();

    let h = boot_with_presets_dir(Some(dir.to_string_lossy().into_owned())).await;
    let (status, body) = call_text(&h, "/api/prompt-presets", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).expect("json body");
    let rows = v["data"].as_array().expect("data array");
    let names: Vec<&str> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"my-preset"));
    assert!(names.contains(&"sre-copilot"));
    let translator_rows: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|r| r["name"].as_str() == Some("concise-translator"))
        .collect();
    assert_eq!(
        translator_rows.len(),
        1,
        "the collision must not duplicate the name: {names:?}"
    );
    assert_eq!(
        translator_rows[0]["source"].as_str(),
        Some("operator"),
        "the operator file must win the collision"
    );

    let (status, body) = call_text(&h, "/api/prompt-presets/my-preset", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "# Operator preset");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn preset_body_served_and_unknown_or_unsafe_names_404() {
    let h = boot().await;

    let (status, body) = call_text(&h, "/api/prompt-presets/sre-copilot", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("SRE copilot"), "body: {body}");

    let (status, _body) =
        call_text(&h, "/api/prompt-presets/does-not-exist", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _body) = call_text(&h, "/api/prompt-presets/..%2Fetc", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

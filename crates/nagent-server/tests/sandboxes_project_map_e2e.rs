//! End-to-end tests for the cached project-map routes (plan
//! 1797854520000 phase 2 H2, the baseline migration):
//! `GET /api/sandboxes/{id}/project-map?repo=<dest>` (+ `?path=<rel>`)
//! and `GET /api/sandboxes/{id}/project-maps`. The fixtures are plain
//! directories under `<root>/git/<dest>` with a `.git` dir + manifests
//! (no network, no git CLI, no credential — AGENTS.md §6). Cross-user
//! access is an indistinguishable 404; sandbox deletion sweeps the
//! cached rows.

use std::path::{Path, PathBuf};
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
    store: nagent_db::Db,
    bearer_a: String,
    bearer_b: String,
    base_dir: PathBuf,
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_pmap_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-pmap@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-pmap@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-pmap-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).expect("base_dir");

    let key = Arc::new(nagent_server::credentials::CredentialsKey::from_bytes(
        [0x2bu8; 32],
    ));
    let resolver =
        nagent_server::credentials::CredentialResolver::new(store.clone(), key.clone(), None, None);

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:sandboxes_pmap_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
    }
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = nagent_server::http::build_router(state).layer(axum::Extension(
        axum::extract::ConnectInfo::<std::net::SocketAddr>(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))),
    ));
    Harness {
        app,
        store,
        bearer_a,
        bearer_b,
        base_dir,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

async fn call_json(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: &str,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    builder = builder.header(axum::http::header::AUTHORIZATION, bearer);
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let resp = h
        .app
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let v = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    (status, v)
}

async fn create_sandbox(h: &Harness, name: &str) -> (Uuid, PathBuf) {
    let (status, body) = call_json(
        h,
        "POST",
        "/api/sandboxes",
        Some(serde_json::json!({ "name": name })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create sandbox: {body}");
    let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let root = PathBuf::from(body["root"].as_str().expect("root in response"));
    (id, root)
}

/// `<root>/git/<dest>/.git` + a Rust manifest.
fn make_rust_repo(root: &Path, dest: &str) {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"demo\"\n[workspace]\nmembers = [\"crates/a\"]\n",
    )
    .unwrap();
}

fn make_js_repo(root: &Path, dest: &str) {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts": {"build": "tsc", "test": "vitest"}}"#,
    )
    .unwrap();
}

#[tokio::test]
async fn project_map_compute_then_cache_then_invalidate() {
    let h = boot().await;
    let (id, root) = create_sandbox(&h, "pmap").await;
    make_rust_repo(&root, "demo");
    let url = format!("/api/sandboxes/{id}/project-map?repo=demo");

    let (status, body) = call_json(&h, "GET", &url, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK, "first call: {body}");
    let map = &body["map"];
    assert_eq!(map["ecosystem"], "rust");
    assert_eq!(map["repo"], "demo");
    assert_eq!(map["commands"]["build"]["command"], "cargo build");
    assert_eq!(map["commands"]["build"]["not_allowed"], false);
    assert_eq!(map["workspace_members"][0], "crates/a");
    assert_eq!(body["cached"], false, "first call computes");

    let (status, body) = call_json(&h, "GET", &url, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cached"], true, "second call is served from cache");
    assert_eq!(body["map"]["ecosystem"], "rust");

    // Manifest change invalidates the cache.
    std::fs::write(
        root.join("git/demo/Cargo.toml"),
        "[package]\nname = \"demo2\"\n",
    )
    .unwrap();
    let (status, body) = call_json(&h, "GET", &url, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cached"], false, "changed manifest re-detects");
    assert!(
        body["map"]["workspace_members"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn project_maps_lists_all_clones_capped_and_labeled() {
    let h = boot().await;
    let (id, root) = create_sandbox(&h, "pmaps").await;
    make_rust_repo(&root, "demo");
    make_js_repo(&root, "web");
    let url = format!("/api/sandboxes/{id}/project-maps");
    let (status, body) = call_json(&h, "GET", &url, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK, "list: {body}");
    assert_eq!(body["count"], 2);
    let repos: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["repo"].as_str().unwrap())
        .collect();
    assert!(repos.contains(&"demo") && repos.contains(&"web"));
    let web = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["repo"] == "web")
        .unwrap();
    assert_eq!(web["ecosystem"], "js_ts");
}

#[tokio::test]
async fn project_map_path_subdir_and_validation() {
    let h = boot().await;
    let (id, root) = create_sandbox(&h, "paths").await;
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("notes/go.mod"), "module x\n").unwrap();
    std::fs::create_dir_all(root.join("git")).unwrap();

    let ok = format!("/api/sandboxes/{id}/project-map?path=notes");
    let (status, body) = call_json(&h, "GET", &ok, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK, "path call: {body}");
    assert_eq!(body["map"]["ecosystem"], "go");
    assert!(body["map"]["repo"].is_null());

    // `..` either collapses in the router (404) or reaches the
    // containment check (400) — both refuse; never a 200.
    let esc = format!("/api/sandboxes/{id}/project-map?path=../..");
    let (status, _) = call_json(&h, "GET", &esc, None, &h.bearer_a).await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
        "escape refused, got {status}"
    );

    let missing = format!("/api/sandboxes/{id}/project-map?repo=nope");
    let (status, _) = call_json(&h, "GET", &missing, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let neither = format!("/api/sandboxes/{id}/project-map");
    let (status, _) = call_json(&h, "GET", &neither, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn project_map_cross_user_is_404() {
    let h = boot().await;
    let (id, root) = create_sandbox(&h, "owned").await;
    make_rust_repo(&root, "demo");
    let url = format!("/api/sandboxes/{id}/project-map?repo=demo");
    let (status, _) = call_json(&h, "GET", &url, None, &h.bearer_b).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let url = format!("/api/sandboxes/{id}/project-maps");
    let (status, _) = call_json(&h, "GET", &url, None, &h.bearer_b).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sandbox_delete_sweeps_cached_project_maps() {
    let h = boot().await;
    let user_a = h
        .store
        .admin()
        .users
        .list(None)
        .await
        .unwrap()
        .into_iter()
        .find(|u| u.email == "a-pmap@example.com")
        .unwrap()
        .id;
    let (id, root) = create_sandbox(&h, "sweep").await;
    make_rust_repo(&root, "demo");
    let url = format!("/api/sandboxes/{id}/project-map?repo=demo");
    let (status, _) = call_json(&h, "GET", &url, None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK);
    let cached = h
        .store
        .for_user(user_a)
        .project_maps()
        .get(&root.join("git/demo").to_string_lossy())
        .await
        .unwrap();
    assert!(cached.is_some(), "row cached after first GET");

    let (status, _) = call_json(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let remaining = h
        .store
        .for_user(user_a)
        .project_maps()
        .get(&root.join("git/demo").to_string_lossy())
        .await
        .unwrap();
    assert!(remaining.is_none(), "cached rows swept with the sandbox");
}

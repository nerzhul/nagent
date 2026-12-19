//! End-to-end tests for the project-rules injection (plan
//! 1797985400000 H5): each clone's `AGENTS.md` becomes a fenced
//! `<untrusted_input>` block injected into the ephemeral prompt block
//! when a sandbox is attached, with a per-sandbox opt-out
//! (`sandboxes.rules_opt_out`, the baseline migration) reachable through
//! `PATCH /api/sandboxes/{id}`. Operator decision 2026-12-14:
//! `AGENTS.md` only — `CLAUDE.md` / `.kilo/rules` are not read.

use std::path::{Path, PathBuf};
use std::process::Command;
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
    bearer_a: String,
    bearer_b: String,
    base_dir: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_rules_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-rules@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-rules@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-rules-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).expect("base_dir");

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:sandboxes_rules_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
    }
    let state = builder.with_auth(store.clone()).build();
    let app = nagent_server::http::build_router(state).layer(axum::Extension(
        axum::extract::ConnectInfo::<std::net::SocketAddr>(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))),
    ));
    Harness {
        app,
        bearer_a: format!("Bearer {}", session_a.plaintext_token.expect("token A")),
        bearer_b: format!("Bearer {}", session_b.plaintext_token.expect("token B")),
        base_dir,
    }
}

async fn call(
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
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("-c")
        .arg("user.email=e2e@example.com")
        .arg("-c")
        .arg("user.name=E2E")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("init.defaultBranch=main")
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn create_sandbox_with_rules(h: &Harness) -> (Uuid, PathBuf) {
    let (status, body) = call(
        h,
        "POST",
        "/api/sandboxes",
        Some(serde_json::json!({ "name": "rules" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let root = PathBuf::from(body["root"].as_str().expect("root"));
    let repo = root.join("git").join("fixture");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init"]);
    std::fs::write(
        repo.join("AGENTS.md"),
        "# Project rules\n\nUse cargo fmt.\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);
    (id, root)
}

#[tokio::test]
async fn rules_block_is_fenced_and_opt_out_hides_it() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox_with_rules(&h).await;

    let block = nagent_server::sandboxes::rules::project_rules_block(&root, false).await;
    assert!(
        block.contains("<untrusted_input source=\"project rules (AGENTS.md) of repo fixture\">"),
        "fenced block expected: {block}"
    );
    assert!(
        block.contains("Use cargo fmt."),
        "content expected: {block}"
    );
    assert!(
        block.contains("</untrusted_input>"),
        "closing fence: {block}"
    );

    assert_eq!(
        nagent_server::sandboxes::rules::project_rules_block(&root, true).await,
        "",
        "opt-out hides the block"
    );

    // The opt-out round-trips through PATCH and the list response.
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/api/sandboxes/{sb_id}"),
        Some(serde_json::json!({ "rules_opt_out": true })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rules_opt_out"], true, "{body}");

    let (status, list) = call(&h, "GET", "/api/sandboxes", None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK);
    let row = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"].as_str() == Some(sb_id.to_string().as_str()))
        .expect("row");
    assert_eq!(row["rules_opt_out"], true, "{row}");

    // Rename still works alongside the new field.
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/api/sandboxes/{sb_id}"),
        Some(serde_json::json!({ "name": "renamed" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "renamed", "{body}");
    assert_eq!(body["rules_opt_out"], true, "rename keeps the opt-out");

    // Cross-user PATCH is an indistinguishable 404.
    let (status, _) = call(
        &h,
        "PATCH",
        &format!("/api/sandboxes/{sb_id}"),
        Some(serde_json::json!({ "rules_opt_out": false })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rules_block_skips_clones_without_agents_md() {
    let h = boot().await;
    let (status, body) = call(
        &h,
        "POST",
        "/api/sandboxes",
        Some(serde_json::json!({ "name": "norules" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let root = PathBuf::from(body["root"].as_str().expect("root"));
    let repo = root.join("git").join("plain");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init"]);
    std::fs::write(repo.join("README.md"), "no rules here\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);

    assert_eq!(
        nagent_server::sandboxes::rules::project_rules_block(&root, false).await,
        "",
        "a clone without AGENTS.md contributes nothing"
    );
}

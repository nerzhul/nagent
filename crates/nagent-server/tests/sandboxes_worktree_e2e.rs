//! End-to-end tests for per-run worktree isolation (plan 1797854580000
//! phase 3): a run with an attached sandbox executes in
//! `<root>/runs/<run_id>` on a local `nagent/run-<id>` branch; the run
//! JSON carries `worktree` + `isolated`; the run diff reads the
//! worktree; `GET/DELETE /api/sandboxes/:id/worktrees[/:run_id]` list
//! and clear worktrees (cross-user → 404). The git fixtures are real
//! local repos created with the git CLI under
//! `<base>/<user>/<sandbox>/git`; no network, no credential
//! (AGENTS.md §6). The `/ci` endpoints are covered for the
//! no-GitHub-account 400 path only (the GitHub pass-through itself
//! needs network).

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

async fn boot() -> Harness {
    let store = temp_store("sandboxes_worktree_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-wt@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-wt@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-wt-e2e-{}", Uuid::new_v4()));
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
                "sqlite://file:sandboxes_worktree_e2e_app_{}?mode=memory&cache=shared",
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

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: &str,
) -> (StatusCode, String) {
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
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn call_json(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: &str,
) -> (StatusCode, serde_json::Value) {
    let (status, text) = call(h, method, uri, body, bearer).await;
    let v = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    (status, v)
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Build `<root>/git/<dest>` with one commit; returns its sha.
fn make_repo(root: &Path, dest: &str) -> String {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);
    git(&repo, &["rev-parse", "HEAD"])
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

fn text_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "hello" } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":300,"y":0},
              "config": { "format": "markdown" } }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

/// Create a blueprint and run it once with the sandbox attached;
/// returns the run id.
async fn run_with_sandbox(h: &Harness, bp_name: &str, sandbox_id: Uuid) -> String {
    let (status, body) = call_json(
        h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": bp_name,
            "description": "worktree e2e",
            "graph": text_graph(),
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create blueprint: {body}");
    let (status, raw) = call(
        h,
        "POST",
        &format!("/api/blueprints/{bp_name}/run"),
        Some(serde_json::json!({ "inputs": { "t1": "hi" }, "sandbox_id": sandbox_id })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "run: {raw}");
    assert!(raw.contains("[DONE]"), "SSE must complete: {raw}");
    let (status, body) = call_json(
        h,
        "GET",
        &format!("/api/blueprints/{bp_name}/runs"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body["data"][0]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn run_with_sandbox_gets_a_worktree_and_the_diff_reads_it() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "wt").await;
    let base_sha = make_repo(&root, "fixture");

    let run_id = run_with_sandbox(&h, "wt-pipe", sb_id).await;

    // The run row records the worktree and the isolation flag.
    let (status, run) = call_json(
        &h,
        "GET",
        &format!("/api/blueprints/wt-pipe/runs/{run_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run["isolated"], true, "{run}");
    assert_eq!(run["worktree"], format!("runs/{run_id}"), "{run}");

    // The worktree exists on disk, on its own local branch.
    let wt = root.join("runs").join(&run_id);
    assert!(wt.join(".git").exists(), "worktree .git file missing");
    let branch = git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(
        branch,
        format!("nagent/run-{}", Uuid::parse_str(&run_id).unwrap().simple())
    );
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base_sha);

    // A change inside the worktree shows up in the run diff.
    std::fs::write(wt.join("file.txt"), "one\ntwo\n").unwrap();
    let (status, diff) = call_json(
        &h,
        "GET",
        &format!("/api/blueprints/wt-pipe/runs/{run_id}/diff"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{diff}");
    assert_eq!(diff["files"][0]["path"], "file.txt", "{diff}");
    assert_eq!(diff["base"], base_sha, "diff base must be the branch point");

    // The worktree is listed with branch/head/dirty.
    let (status, wts) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/worktrees"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wts["count"], 1, "{wts}");
    assert_eq!(wts["data"][0]["run_id"], run_id, "{wts}");
    assert_eq!(wts["data"][0]["path"], format!("runs/{run_id}"), "{wts}");
    assert_eq!(wts["data"][0]["dirty"], true, "{wts}");
    assert!(wts["data"][0]["size_bytes"].is_number(), "{wts}");

    // Cross-user: indistinguishable 404.
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/worktrees"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/worktrees/{run_id}"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Clearing the worktree removes the directory and nulls the run row.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/worktrees/{run_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!wt.exists(), "worktree dir must be gone");
    let (status, run) = call_json(
        &h,
        "GET",
        &format!("/api/blueprints/wt-pipe/runs/{run_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run["worktree"], serde_json::Value::Null, "{run}");
    assert_eq!(run["isolated"], false, "{run}");
    let (status, wts) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/worktrees"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wts["count"], 0, "{wts}");

    // Clearing an unknown worktree is a 404.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/worktrees/{run_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_without_sandbox_stays_unisolated_and_ci_needs_github() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "wt2").await;
    let _base = make_repo(&root, "fixture");

    // Blueprint + run with no sandbox attached.
    let (status, body) = call_json(
        &h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": "bare-pipe",
            "description": "no sandbox",
            "graph": text_graph(),
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, raw) = call(
        &h,
        "POST",
        "/api/blueprints/bare-pipe/run",
        Some(serde_json::json!({ "inputs": { "t1": "hi" } })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(raw.contains("[DONE]"));
    let (status, body) = call_json(
        &h,
        "GET",
        "/api/blueprints/bare-pipe/runs",
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let run_id = body["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(body["data"][0]["isolated"], false, "{body}");
    assert_eq!(
        body["data"][0]["worktree"],
        serde_json::Value::Null,
        "{body}"
    );
    assert!(!root.join("runs").join(&run_id).exists());

    // A run with a sandbox but no git clone stays unisolated too.
    let (sb2, _root2) = create_sandbox(&h, "wt2-empty").await;
    let (status, raw) = call(
        &h,
        "POST",
        "/api/blueprints/bare-pipe/run",
        Some(serde_json::json!({ "inputs": { "t1": "hi" }, "sandbox_id": sb2 })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    let (status, body) = call_json(
        &h,
        "GET",
        "/api/blueprints/bare-pipe/runs",
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["isolated"], false, "{body}");
    assert_eq!(
        body["data"][0]["worktree"],
        serde_json::Value::Null,
        "{body}"
    );

    // The /ci endpoint fails closed without a configured GitHub account
    // (no network involved): 400, and never a credential in the body.
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/blueprints/bare-pipe/runs/{run_id}/ci"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/repos/fixture/ci"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Deleting a run with a live worktree removes the worktree.
    let run_id = run_with_sandbox(&h, "wt-pipe2", sb_id).await;
    let wt = root.join("runs").join(&run_id);
    assert!(wt.exists());
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/blueprints/wt-pipe2/runs/{run_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!wt.exists(), "run delete must remove the worktree");
}

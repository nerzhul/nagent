//! End-to-end tests for the read-only diff endpoints (plan
//! 1797854580000 phase 1): `GET /api/sandboxes/{id}/repos/{dest}/diff`
//! and `GET /api/blueprints/{name}/runs/{run_id}/diff` — JSON shape,
//! patch download, base validation, per-repo selection when a sandbox
//! holds several git clones, run without sandbox → 400, and cross-user
//! isolation (404, never a leak). The git fixtures are real local
//! repos created with the git CLI under `<base>/<user>/<sandbox>/git`;
//! no network, no credential (AGENTS.md §6).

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
    store: nagent_db::Db,
    user_a: Uuid,
    base_dir: PathBuf,
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_diff_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-diff@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-diff@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-diff-e2e-{}", Uuid::new_v4()));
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
                "sqlite://file:sandboxes_diff_e2e_app_{}?mode=memory&cache=shared",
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
        store,
        user_a,
        base_dir,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

struct Resp {
    status: StatusCode,
    content_type: String,
    content_disposition: String,
    body: String,
}

async fn req(app: &axum::Router, bearer: Option<&str>, uri: &str) -> Resp {
    let mut b = HttpRequest::builder().method("GET").uri(uri);
    if let Some(bearer) = bearer {
        b = b.header(axum::http::header::AUTHORIZATION, bearer);
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let content_disposition = headers
        .get(axum::http::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    Resp {
        status,
        content_type,
        content_disposition,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn post_json(
    app: &axum::Router,
    bearer: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri(uri)
                .header(axum::http::header::AUTHORIZATION, bearer)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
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

/// Build `<root>/git/<dest>` with two commits plus one uncommitted
/// worktree change; returns the first commit sha (a stable `base`).
fn make_repo(root: &Path, dest: &str) -> String {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);
    let sha1 = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("file.txt"), "one\ntwo\n").unwrap();
    std::fs::write(repo.join("added.txt"), "hi\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c2"]);
    std::fs::write(repo.join("file.txt"), "one\ntwo\nthree\n").unwrap();
    sha1
}

async fn create_sandbox(h: &Harness, name: &str) -> (Uuid, PathBuf) {
    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/sandboxes",
        serde_json::json!({ "name": name }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create sandbox: {body}");
    let sb: serde_json::Value = serde_json::from_str(&body).expect("sandbox json");
    let id = Uuid::parse_str(sb["id"].as_str().unwrap()).unwrap();
    let root = h
        .base_dir
        .join(sb["root"].as_str().expect("root in response"));
    (id, root)
}

async fn create_run(h: &Harness, sandbox_id: Option<Uuid>) -> (String, Uuid) {
    let bp = h
        .store
        .for_user(h.user_a)
        .blueprints()
        .create(nagent_db::NewBlueprint {
            name: format!("bp-{}", &Uuid::new_v4().simple().to_string()[..8]),
            description: "diff e2e".into(),
            graph: "{}".into(),
            skills: None,
        })
        .await
        .expect("create blueprint");
    let run = h
        .store
        .for_user(h.user_a)
        .blueprints()
        .start_run(nagent_db::NewBlueprintRun {
            blueprint_id: bp.id,
            inputs: "{}".into(),
            source: "e2e".into(),
            schedule_id: None,
            webhook_event_id: None,
            sandbox_id,
        })
        .await
        .expect("start run");
    (bp.name, run.id)
}

#[tokio::test]
async fn diff_routes_require_auth() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");
    let uris = [
        format!("/api/sandboxes/{sb_id}/repos/app/diff?base={sha1}"),
        "/api/blueprints/bp/runs/00000000-0000-0000-0000-000000000000/diff".to_string(),
    ];
    for uri in uris {
        let r = req(&h.app, None, &uri).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "uri {uri}");
    }
}

#[tokio::test]
async fn repo_diff_json_and_patch() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");

    let uri = format!("/api/sandboxes/{sb_id}/repos/app/diff?base={sha1}");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK, "body: {}", r.body);
    assert!(r.content_type.starts_with("application/json"));
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["repo"], "app");
    assert_eq!(v["base"], sha1);
    assert_eq!(v["truncated"], false);
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "file.txt + added.txt: {v}");
    let file = files.iter().find(|f| f["path"] == "file.txt").unwrap();
    assert_eq!(file["status"], "modified");
    assert_eq!(file["added"], 2);
    assert_eq!(file["deleted"], 0);
    assert!(!file["hunks"].as_array().unwrap().is_empty());
    let added = files.iter().find(|f| f["path"] == "added.txt").unwrap();
    assert_eq!(added["status"], "added");
    assert_eq!(v["stats"]["files"], 2);
    assert_eq!(v["stats"]["added"], 3);
    assert_eq!(v["stats"]["deleted"], 0);

    let uri = format!("/api/sandboxes/{sb_id}/repos/app/diff?base={sha1}&format=patch");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK, "body: {}", r.body);
    assert!(
        r.content_type.starts_with("application/x-patch"),
        "content-type: {}",
        r.content_type
    );
    assert!(r.content_disposition.contains("attachment"));
    assert!(r.content_disposition.contains(".patch"));
    assert!(r.body.contains("diff --git a/file.txt b/file.txt"));
    assert!(r.body.contains("+three"));

    let uri = format!("/api/sandboxes/{sb_id}/repos/app/diff");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK, "body: {}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["stats"]["files"], 1, "default base = HEAD: {v}");
    assert_eq!(v["stats"]["added"], 1);
}

#[tokio::test]
async fn repo_diff_rejects_bad_base_and_unknown_repo() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");

    let r = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("/api/sandboxes/{sb_id}/repos/app/diff?base=--upload-pack=x"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "flag base: {}", r.body);

    let r = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("/api/sandboxes/{sb_id}/repos/app/diff?base=doesnotexist"),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "bogus base: {}", r.body);

    let r = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("/api/sandboxes/{sb_id}/repos/nope/diff"),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::BAD_REQUEST,
        "unknown repo: {}",
        r.body
    );
}

#[tokio::test]
async fn repo_diff_is_per_user() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");

    let r = req(
        &h.app,
        Some(&h.bearer_b),
        &format!("/api/sandboxes/{sb_id}/repos/app/diff?base={sha1}"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "cross-user: {}", r.body);
    assert!(!r.body.contains("file.txt"), "no content leak: {}", r.body);

    let r = req(
        &h.app,
        Some(&h.bearer_b),
        &format!("/api/sandboxes/{sb_id}/repos/app/diff?format=patch"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "cross-user patch");
}

#[tokio::test]
async fn run_diff_endpoint() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");
    let (bp_name, run_id) = create_run(&h, Some(sb_id)).await;

    let uri = format!("/api/blueprints/{bp_name}/runs/{run_id}/diff?base={sha1}");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK, "body: {}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["repo"], "app", "single repo picked by default: {v}");
    assert_eq!(v["stats"]["added"], 3);

    let uri = format!("/api/blueprints/{bp_name}/runs/{run_id}/diff?base={sha1}&format=patch");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.content_type.starts_with("application/x-patch"));

    let (_bp2, run2) = create_run(&h, None).await;
    let bp2 = h
        .store
        .for_user(h.user_a)
        .blueprints()
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.name != bp_name)
        .unwrap();
    let uri = format!("/api/blueprints/{}/runs/{run2}/diff", bp2.name);
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "no sandbox: {}", r.body);
    assert!(r.body.contains("no sandbox"), "body: {}", r.body);

    let uri = format!("/api/blueprints/{bp_name}/runs/{run_id}/diff?base={sha1}");
    let r = req(&h.app, Some(&h.bearer_b), &uri).await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "cross-user run: {}",
        r.body
    );
    assert!(!r.body.contains("file.txt"), "no leak: {}", r.body);
}

fn text_graph(text: &str) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": text } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":300,"y":0},
              "config": { "format": "markdown" } }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

#[tokio::test]
async fn run_with_explicit_sandbox_id_attaches_it() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");

    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/blueprints",
        serde_json::json!({ "name": "pipe", "description": "d", "graph": text_graph("hello") }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create bp: {body}");

    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/blueprints/pipe/run",
        serde_json::json!({ "inputs": {}, "sandbox_id": sb_id.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "run: {body}");
    assert!(body.contains("event: run_started"), "{body}");

    let r = req(&h.app, Some(&h.bearer_a), "/api/blueprints/pipe/runs").await;
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let run = &v["data"][0];
    assert_eq!(run["sandbox_id"], sb_id.to_string(), "run row: {v}");
    let run_id = run["id"].as_str().unwrap().to_string();

    let r = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("/api/blueprints/pipe/runs/{run_id}/diff?base={sha1}"),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "diff on attached sandbox: {}",
        r.body
    );

    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/blueprints/pipe/run",
        serde_json::json!({ "sandbox_id": Uuid::new_v4().to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown sandbox: {body}");

    let (status, body) = post_json(
        &h.app,
        &h.bearer_b,
        "/api/sandboxes",
        serde_json::json!({ "name": "sb-b" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "sandbox B: {body}");
    let sb_b: serde_json::Value = serde_json::from_str(&body).unwrap();
    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/blueprints/pipe/run",
        serde_json::json!({ "sandbox_id": sb_b["id"].as_str().unwrap() }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "foreign sandbox: {body}");
}

#[tokio::test]
async fn register_provisions_default_sandbox() {
    let h = boot().await;
    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/auth/password/register",
        serde_json::json!({
            "email": "newbie@example.com",
            "display_name": "Newbie",
            "password": "sup3r-secret-password",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register: {body}");
    let new_user = h
        .store
        .admin()
        .users
        .get_by_email("newbie@example.com")
        .await
        .unwrap()
        .expect("new user row");
    let rows = h
        .store
        .for_user(new_user.id)
        .sandboxes()
        .list()
        .await
        .expect("sandbox list");
    assert_eq!(rows.len(), 1, "default sandbox provisioned: {rows:?}");
    assert_eq!(rows[0].name, "default");
    assert!(Path::new(&rows[0].root).is_dir(), "root dir exists");
    let r = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("/api/sandboxes/{}/repos", rows[0].id),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "new user cannot see A's sandbox"
    );
}

#[tokio::test]
async fn run_diff_requires_repo_param_when_sandbox_has_several_repos() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");
    make_repo(&root, "other");
    let (bp_name, run_id) = create_run(&h, Some(sb_id)).await;

    let uri = format!("/api/blueprints/{bp_name}/runs/{run_id}/diff?base={sha1}");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "multi-repo: {}", r.body);
    assert!(
        r.body.contains("app") && r.body.contains("other"),
        "list: {}",
        r.body
    );

    let uri = format!("/api/blueprints/{bp_name}/runs/{run_id}/diff?repo=other&base={sha1}");
    let r = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(r.status, StatusCode::OK, "body: {}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["repo"], "other");
}

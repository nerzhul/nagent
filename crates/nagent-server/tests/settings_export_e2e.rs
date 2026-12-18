//! End-to-end tests for `POST /api/me/settings/export` (plan C7).
//!
//! The export is the password-gated migration path: it returns the
//! per-user preferences (including the privacy toggles), every saved
//! integration field DECRYPTED from the vault, and the saved prompts.
//! Security contract under test (AGENTS.md §6):
//!
//! - a wrong password answers a generic 401 and the response body
//!   never contains the submitted password;
//! - an anonymous caller gets 401;
//! - an account without a local password (OIDC/passkey) gets 400;
//! - the decrypted secrets appear ONLY in the success response of
//!   the password-verified owner — the GET /api/integrations* routes
//!   keep masking them (covered by credentials_e2e.rs).
//!
//! The handler reads `ConnectInfo` (same as the login route for the
//! rate limiter), so the test serves the router over a real TCP
//! listener instead of `oneshot`.

use std::sync::Arc;
use std::time::Duration;

use nagent_server::config::{AuthBackendKind, AuthConfig, AuthDbConfig};
use nagent_server::credentials::CredentialResolver;
use nagent_server::credentials::crypto::encrypt;
use nagent_server::credentials::key::CredentialsKey;
use tokio::net::TcpListener;
use uuid::Uuid;

const PASSWORD: &str = "correct-horse-battery-staple";

async fn temp_store(tag: &str) -> nagent_db::Db {
    let cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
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

const TEST_SVC: nagent_agents::ServiceDef = nagent_agents::ServiceDef {
    id: "caldav",
    display_name: "CalDAV",
    icon: "📅",
    fields: &[
        nagent_agents::FieldDef {
            key: "url",
            label: "URL",
            kind: nagent_agents::FieldKind::Url,
            required: true,
            help: None,
            placeholder: None,
            options: &[],
            echo_on_edit: nagent_agents::ECHO_ON_EDIT_NON_PASSWORD,
        },
        nagent_agents::FieldDef {
            key: "password",
            label: "Password",
            kind: nagent_agents::FieldKind::Password,
            required: true,
            help: None,
            placeholder: None,
            options: &[],
            echo_on_edit: nagent_agents::ECHO_ON_EDIT_PASSWORD,
        },
    ],
    managed_fields: &[],
    docs_url: None,
};

struct Harness {
    base: String,
    bearer: String,
    bearer_no_password: String,
}

async fn boot() -> Harness {
    let store = temp_store("settings_export_e2e").await;

    let hash = nagent_server::auth::password::hash_password_bounded(
        Arc::new(tokio::sync::Semaphore::new(4)),
        PASSWORD,
        8192,
        2,
        1,
    )
    .await
    .expect("hash password");
    let user_id = store
        .admin()
        .users
        .create("alice@example.com", "Alice", "local", Some(&hash))
        .await
        .expect("create user");
    let no_pw_user_id = store
        .admin()
        .users
        .create("oidc@example.com", "Oidc", "oidc", None)
        .await
        .expect("create oidc user");

    let key = Arc::new(CredentialsKey::from_bytes([0x5au8; 32]));
    let url_sealed = encrypt(&key, "https://dav.example.com/cal/").expect("seal url");
    let pwd_sealed = encrypt(&key, "s3cr3t-p4ss").expect("seal password");
    store
        .admin()
        .credentials
        .upsert(
            user_id,
            "caldav",
            &[
                ("url".to_string(), url_sealed.nonce, url_sealed.ciphertext),
                (
                    "password".to_string(),
                    pwd_sealed.nonce,
                    pwd_sealed.ciphertext,
                ),
            ],
        )
        .await
        .expect("upsert vault rows");

    store
        .for_user(user_id)
        .preferences()
        .upsert(nagent_db::types::UserPreferencesUpdate {
            share_location_enabled: true,
            share_timezone_enabled: false,
            reply_language: Some("fr".into()),
            additional_instructions: None,
            temperature: Some(0.3),
            memory_enabled: true,
            sandbox_write: Some(true),
            sandbox_exec: Some(false),
            subtask_model: Some("internal/qwen3:32b".into()),
        })
        .await
        .expect("seed preferences");

    let session = store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create session");
    let bearer = format!(
        "Bearer {}",
        session.plaintext_token.clone().expect("plaintext token")
    );
    let session2 = store
        .admin()
        .sessions
        .create(no_pw_user_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create session 2");
    let bearer_no_password = format!(
        "Bearer {}",
        session2.plaintext_token.expect("plaintext token 2")
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends = vec![AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:settings_export_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let resolver = CredentialResolver::new(store.clone(), key.clone(), None, None);
    let state = builder
        .with_auth(store)
        .with_credential_resolver(Arc::new(resolver), key)
        .with_services(Arc::new(nagent_agents::ServiceRegistry::new(&[TEST_SVC])))
        .build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::auth::router::build_protected_auth_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // `into_make_service_with_connect_info` so the handler's
    // `ConnectInfo<SocketAddr>` extractor (rate-limiter IP) resolves.
    let make_service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, make_service).await;
    });
    Harness {
        base: format!("http://{addr}"),
        bearer,
        bearer_no_password,
    }
}

async fn post_export(h: &Harness, bearer: Option<&str>, password: &str) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(format!("{}/api/me/settings/export", h.base))
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({ "password": password }));
    if let Some(b) = bearer {
        req = req.header("Authorization", b);
    }
    req.send().await.expect("send")
}

#[tokio::test]
async fn export_requires_authentication() {
    let h = boot().await;
    let resp = post_export(&h, None, PASSWORD).await;
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn export_rejects_wrong_password_without_echoing_it() {
    let h = boot().await;
    let wrong = "definitely-not-the-password";
    let resp = post_export(&h, Some(&h.bearer), wrong).await;
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "body: {body}");
    assert!(
        !body.contains(wrong),
        "error body must never contain the submitted password"
    );
}

#[tokio::test]
async fn export_rejects_account_without_local_password() {
    let h = boot().await;
    let resp = post_export(&h, Some(&h.bearer_no_password), "whatever").await;
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn export_with_correct_password_returns_preferences_integrations_blueprints_tasks() {
    let h = boot().await;
    let resp = post_export(&h, Some(&h.bearer), PASSWORD).await;
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();

    let prefs = &body["preferences"];
    assert_eq!(prefs["share_location_enabled"], true);
    assert_eq!(prefs["share_timezone_enabled"], false);
    assert_eq!(prefs["reply_language"], "fr");
    let temp = prefs["temperature"]
        .as_f64()
        .expect("temperature is a number");
    assert!((temp - 0.3).abs() < 1e-6, "temperature drifted: {temp}");
    assert_eq!(prefs["memory_enabled"], true);
    assert_eq!(prefs["sandbox_write"], true);
    assert_eq!(prefs["sandbox_exec"], false);
    assert_eq!(prefs["subtask_model"], "internal/qwen3:32b");

    // The vault fields are decrypted — including the password field,
    // which the GET /api/integrations routes never echo. This is the
    // deliberate, password-gated migration path.
    let caldav = &body["integrations"]["caldav"];
    assert_eq!(caldav["url"], "https://dav.example.com/cal/");
    assert_eq!(caldav["password"], "s3cr3t-p4ss");

    assert!(body["blueprints"].is_array());
    assert!(body["tasks"].is_array());
    // Autonomy objects: the export carries
    // schedules, webhook bindings and monitors so a migrated instance
    // does not silently lose its automations. Empty here (nothing
    // seeded), but the keys must exist.
    assert!(
        body["schedules"].is_array(),
        "export lost the `schedules` key"
    );
    assert!(
        body["webhook_bindings"].is_array(),
        "export lost the `webhook_bindings` key"
    );
    assert!(
        body["monitors"].is_array(),
        "export lost the `monitors` key"
    );
    assert_eq!(body["app"], "nagent");
}

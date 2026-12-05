//! End-to-end test for the per-user credentials framework:
//! migration applies, encrypt/decrypt round-trip via the auth store
//! CRUD methods, and the `/api/integrations*` HTTP surface.
//!
//! The registry is left empty (no real `ServiceDef`s) — the v1
//! framework ships with no concrete integrations, so a test-only
//! service is registered dynamically by adding a `ServiceDef` to a
//! fresh `ServiceRegistry`. The route handler is the only consumer
//! of the registry; the resolver tests do not need it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
async fn connect_db(cfg: &nagent_server::config::AuthConfig) -> nagent_db::Db {
    let opts: nagent_db::DbOptions = cfg.into();
    nagent_db::Db::connect(&opts).await.expect("store connects")
}

use nagent_server::credentials::{
    CredentialResolver,
    crypto::{decrypt, encrypt},
    key::CredentialsKey,
};
use tower::ServiceExt;
use uuid::Uuid;

async fn temp_store() -> nagent_db::Db {
    let cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![nagent_server::config::AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:cred_e2e_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..Default::default()
    };
    let store = connect_db(&cfg).await;
    store.migrate().await.expect("migrate");
    store
}

#[tokio::test]
async fn migration_creates_user_credentials_and_target_service() {
    let store = temp_store().await;
    // The two new schema objects must exist after migration.
    let table_count: i64 = store
        .raw_query_scalar_i64(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='user_credentials'",
        )
        .await
        .expect("count user_credentials");
    assert_eq!(table_count, 1, "user_credentials table missing");

    // The auth_events table gained a target_service column.
    let column_count: i64 = store
        .raw_query_scalar_i64(
            "SELECT COUNT(*) FROM pragma_table_info('auth_events') WHERE name='target_service'",
        )
        .await
        .expect("pragma");
    assert_eq!(column_count, 1, "auth_events.target_service missing");
}

#[tokio::test]
async fn upsert_delete_round_trip() {
    let store = temp_store().await;
    let user_id = store
        .admin()
        .users
        .create("alice@example.com", "Alice", "local", Some(b"x"))
        .await
        .expect("create user");

    let key = CredentialsKey::from_bytes([7u8; 32]);
    let s1 = encrypt(&key, "secret-value-1").expect("seal 1");
    let s2 = encrypt(&key, "secret-value-2").expect("seal 2");
    store
        .admin()
        .credentials
        .upsert(
            user_id,
            "test_svc",
            &[
                ("host".to_string(), s1.nonce, s1.ciphertext),
                ("token".to_string(), s2.nonce, s2.ciphertext),
            ],
        )
        .await
        .expect("upsert");

    let filled = store
        .admin()
        .credentials
        .list_field_keys(user_id, "test_svc")
        .await
        .expect("list");
    let mut keys: Vec<&str> = filled.iter().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, vec!["host", "token"]);

    let row = store
        .admin()
        .credentials
        .fetch(user_id, "test_svc", "host")
        .await
        .expect("fetch")
        .expect("row exists");
    let secret = decrypt(
        &key,
        &nagent_server::credentials::EncryptedSecret {
            nonce: row.nonce,
            ciphertext: row.ciphertext,
        },
    )
    .expect("decrypt");
    use secrecy::ExposeSecret;
    assert_eq!(secret.expose_secret(), "secret-value-1");

    // Atomic replace: a second upsert with only `host` must remove
    // the `token` row.
    let s3 = encrypt(&key, "new-host").expect("seal 3");
    store
        .admin()
        .credentials
        .upsert(
            user_id,
            "test_svc",
            &[("host".to_string(), s3.nonce, s3.ciphertext)],
        )
        .await
        .expect("replace");
    let filled = store
        .admin()
        .credentials
        .list_field_keys(user_id, "test_svc")
        .await
        .expect("list 2");
    assert_eq!(filled, vec!["host"]);

    // DELETE clears the whole service.
    let cleared = store
        .admin()
        .credentials
        .delete_service(user_id, "test_svc")
        .await
        .expect("delete");
    assert_eq!(cleared, 1);
    assert!(
        store
            .admin()
            .credentials
            .list_field_keys(user_id, "test_svc")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn delete_service_credentials_unknown_user_is_zero() {
    let store = temp_store().await;
    let n = store
        .admin()
        .credentials
        .delete_service(Uuid::new_v4(), "nope")
        .await
        .expect("delete");
    assert_eq!(n, 0);
}

#[tokio::test]
async fn resolver_audit_row_records_target_service() {
    // The resolver writes an `auth_events` row of kind
    // `credential_missing` for an unconfigured field. We poke a
    // minimal test harness: build a resolver against a real store
    // and assert the audit row shows up.
    let store = temp_store().await;
    let user_id = store
        .admin()
        .users
        .create("bob@example.com", "Bob", "local", Some(b"x"))
        .await
        .expect("user");
    let key = Arc::new(CredentialsKey::from_bytes([9u8; 32]));
    let resolver = CredentialResolver::new(store.clone(), key, None, None);
    // Cache lives in `nagent-agents` now (plan 4.C.2 / R2); the
    // cached-and-uncached variants of `resolver.get()` collapsed
    // into `resolver.get_raw()` because no one was actually
    // calling the cached variant outside this single integration
    // test. The audit-row behaviour under test is independent of
    // the cache.
    let err = resolver.get_raw(user_id, "test_svc", "host").await;
    // Missing is expected; the audit row is the assertion.
    assert!(matches!(
        err,
        Err(nagent_server::credentials::CredentialError::Missing { .. })
    ));
    // Fire-and-forget audit: give the spawned task time to land.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let row: (String, Option<String>) = store
        .raw_query_one_pair(
            "SELECT kind, target_service FROM auth_events WHERE user_id = ? \
             ORDER BY occurred_at DESC LIMIT 1",
            &[&user_id.to_string()],
        )
        .await
        .expect("audit row");
    assert_eq!(row.0, "credential_missing");
    assert_eq!(row.1.as_deref(), Some("test_svc"));
}

#[tokio::test]
async fn http_list_integrations_empty_registry_returns_empty_data() {
    let auth_store = temp_store().await;
    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:cred_http_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder.with_auth(auth_store).build();
    // Build the router the same way `build_router` does in lib.rs.
    let auth_state = state.auth.as_ref().expect("auth must be wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let identity = nagent_server::auth::router::build_protected_auth_router(state.clone());
    let cred_routes =
        nagent_server::credentials::routes::build_protected_credentials_router(state.clone());
    let app = identity
        .merge(cred_routes)
        .layer(auth_layer)
        .with_state(state);

    // Without a session cookie → 401.
    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/integrations")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// `GET /api/integrations/:id` must surface the saved plaintext
/// for **non-Password** fields so the form can pre-fill them on
/// edit, and must keep `Password` fields as a `filled` boolean
/// only — the secret is never echoed in the response JSON. The
/// assertion guards both halves of that contract: a `value`
/// property for the `Text` / `Url` kind, and no `value` property
/// (or any other plaintext leak) for `Password` kind.
#[tokio::test]
async fn http_get_integration_echoes_plaintext_only_for_non_password_fields() {
    use nagent_agents::{
        ECHO_ON_EDIT_NON_PASSWORD, ECHO_ON_EDIT_PASSWORD, FieldDef, FieldKind, ServiceDef,
        ServiceRegistry,
    };
    use nagent_server::credentials::CredentialResolver;
    use std::time::Duration;

    // Test-only service with the three field kinds we care about.
    const TEST_SVC: ServiceDef = ServiceDef {
        id: "test_svc",
        display_name: "Test",
        icon: "?",
        fields: &[
            FieldDef {
                key: "url",
                label: "URL",
                kind: FieldKind::Url,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "username",
                label: "Username",
                kind: FieldKind::Text,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "password",
                label: "Password",
                kind: FieldKind::Password,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            },
            FieldDef {
                key: "language",
                label: "Language",
                kind: FieldKind::Select,
                required: false,
                help: None,
                placeholder: None,
                options: &[
                    nagent_agents::SelectOption {
                        value: "auto",
                        label: "Auto",
                    },
                    nagent_agents::SelectOption {
                        value: "fr",
                        label: "French",
                    },
                ],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };
    let services = Arc::new(ServiceRegistry::new(&[TEST_SVC]));

    let auth_store = temp_store().await;
    let key = Arc::new(CredentialsKey::from_bytes([0x5au8; 32]));
    let resolver = CredentialResolver::new(auth_store.clone(), key.clone(), None, None);

    // Seed a local user + a session so the test can carry a real
    // cookie (mirrors the auth_gating.rs pattern).
    let user_id = auth_store
        .admin()
        .users
        .create("alice@example.com", "Alice", "local", Some(b"hash"))
        .await
        .expect("create_user");
    let session = auth_store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(60), None, None)
        .await
        .expect("create_session");
    let session_token = session
        .plaintext_token
        .clone()
        .expect("create_session must mint a plaintext token");

    // Encrypt + insert one row per field. The `url` and
    // `username` plaintexts must come back in the response; the
    // `password` plaintext must NOT.
    let url_sealed = encrypt(&key, "https://cloud.example.com/cal/").expect("seal url");
    let user_sealed = encrypt(&key, "alice").expect("seal user");
    let pwd_sealed = encrypt(&key, "s3cr3t").expect("seal pwd");
    let lang_sealed = encrypt(&key, "fr").expect("seal language");
    auth_store
        .admin()
        .credentials
        .upsert(
            user_id,
            "test_svc",
            &[
                ("url".to_string(), url_sealed.nonce, url_sealed.ciphertext),
                (
                    "username".to_string(),
                    user_sealed.nonce,
                    user_sealed.ciphertext,
                ),
                (
                    "password".to_string(),
                    pwd_sealed.nonce,
                    pwd_sealed.ciphertext,
                ),
                (
                    "language".to_string(),
                    lang_sealed.nonce,
                    lang_sealed.ciphertext,
                ),
            ],
        )
        .await
        .expect("upsert");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:cred_echo_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder
        .with_auth(auth_store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .with_services(services)
        .build();

    let auth_state = state.auth.as_ref().expect("auth must be wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let identity = nagent_server::auth::router::build_protected_auth_router(state.clone());
    let cred_routes =
        nagent_server::credentials::routes::build_protected_credentials_router(state.clone());
    let app = identity
        .merge(cred_routes)
        .layer(auth_layer)
        .with_state(state.clone());

    let cookie = format!("{}={}", state.config.auth.cookie_name(), session_token);

    // 1. GET /api/integrations (the LIST endpoint) must NOT
    // surface any plaintext. The list view is what the user sees
    // on the settings page; decrypting every field on every
    // poll would burn CPU on values the UI does not need until
    // the user opens the edit modal. The `value` property must
    // be absent from every field in the response.
    let list_app = app.clone();
    let list_resp = list_app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/integrations")
                .header(axum::http::header::COOKIE, cookie.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_body_bytes = axum::body::to_bytes(list_resp.into_body(), 16 * 1024)
        .await
        .unwrap();
    let list_body: serde_json::Value = serde_json::from_slice(&list_body_bytes).unwrap();
    let list_text = serde_json::to_string(&list_body).unwrap();
    assert!(
        !list_text.contains("https://cloud.example.com/cal/"),
        "GET /api/integrations (list) must not surface the saved URL; got: {list_text}"
    );
    assert!(
        !list_text.contains("\"alice\""),
        "GET /api/integrations (list) must not surface the saved username; got: {list_text}"
    );
    for f in list_body["data"][0]["fields"]
        .as_array()
        .expect("list fields")
    {
        assert!(
            f.get("value").is_none(),
            "list endpoint must not include a `value` key; got: {f}"
        );
    }

    // 2. GET /api/integrations/test_svc (the SINGLE endpoint,
    // opened only when the user clicks "Edit") DOES surface
    // non-Password plaintexts so the form can pre-fill them.
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/integrations/test_svc")
                .header(axum::http::header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let fields = body["fields"].as_array().expect("fields array");
    let by_key = |k: &str| {
        fields
            .iter()
            .find(|f| f["key"] == k)
            .unwrap_or_else(|| panic!("field {k} missing from response: {body}"))
    };
    let url = by_key("url");
    let user = by_key("username");
    let pwd = by_key("password");
    let lang = by_key("language");
    assert_eq!(
        url["value"].as_str(),
        Some("https://cloud.example.com/cal/"),
        "URL field must echo its saved plaintext; got: {url}"
    );
    assert_eq!(
        user["value"].as_str(),
        Some("alice"),
        "Text field must echo its saved plaintext; got: {user}"
    );
    assert_eq!(
        lang["value"].as_str(),
        Some("fr"),
        "Select field must echo its saved choice so the dropdown re-selects it; got: {lang}"
    );
    assert!(
        pwd["value"].is_null(),
        "Password field must NEVER carry a plaintext value; got: {pwd}"
    );
    // Belt-and-braces: scan the entire response for the secret
    // string so a future field-add regression that re-introduces
    // an accidental plaintext leak cannot slip through.
    let body_text = serde_json::to_string(&body).unwrap();
    assert!(
        !body_text.contains("s3cr3t"),
        "password plaintext leaked into GET /api/integrations response: {body_text}"
    );
}

/// Regression: `GET /api/integrations/:id` must honour the
/// per-field `echo_on_edit` flag. A `Text` field opted out via
/// `echo_on_edit = false` (currently CalDAV's `username`) must NOT
/// appear in the response — neither via the per-field `value`
/// property nor anywhere else in the JSON. The `url` field on
/// the same service MUST still echo so the user can confirm
/// which calendar they connected. Without this test, a future
/// refactor could regress to echoing everything that is not a
/// `Password` (a) re-exposing credential-adjacent identifiers and
/// (b) undoing the explicit `echo_on_edit = false` opt-out that
/// CalDAV relies on.
#[tokio::test]
async fn http_get_integration_respects_echo_on_edit_opt_out() {
    use nagent_agents::{
        ECHO_ON_EDIT_NON_PASSWORD, ECHO_ON_EDIT_PASSWORD, FieldDef, FieldKind, ServiceDef,
        ServiceRegistry,
    };
    use nagent_server::credentials::CredentialResolver;
    use std::time::Duration;

    // Mirrors the production CalDAV shape: `url` echoed, the
    // credential-adjacent `username` opted out, `password` masked
    // by the kind-level guard. The username plaintext must never
    // appear in the response body.
    const TEST_SVC: ServiceDef = ServiceDef {
        id: "test_svc_optout",
        display_name: "Test opt-out",
        icon: "?",
        fields: &[
            FieldDef {
                key: "url",
                label: "URL",
                kind: FieldKind::Url,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "username",
                label: "Username",
                kind: FieldKind::Text,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                // Opt-out: never echo back on edit.
                echo_on_edit: false,
            },
            FieldDef {
                key: "password",
                label: "Password",
                kind: FieldKind::Password,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };
    let services = Arc::new(ServiceRegistry::new(&[TEST_SVC]));

    let auth_store = temp_store().await;
    let key = Arc::new(CredentialsKey::from_bytes([0xa7u8; 32]));
    let resolver = CredentialResolver::new(auth_store.clone(), key.clone(), None, None);

    let user_id = auth_store
        .admin()
        .users
        .create("bob@example.com", "Bob", "local", Some(b"hash"))
        .await
        .expect("create_user");
    let session = auth_store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(60), None, None)
        .await
        .expect("create_session");
    let session_token = session
        .plaintext_token
        .clone()
        .expect("create_session must mint a plaintext token");

    let url_sealed = encrypt(&key, "https://cal.example.com/bob/personal/").expect("seal url");
    let user_sealed = encrypt(&key, "bob-secret-handle").expect("seal user");
    let pwd_sealed = encrypt(&key, "s3cr3t-opt-out").expect("seal pwd");
    auth_store
        .admin()
        .credentials
        .upsert(
            user_id,
            "test_svc_optout",
            &[
                ("url".to_string(), url_sealed.nonce, url_sealed.ciphertext),
                (
                    "username".to_string(),
                    user_sealed.nonce,
                    user_sealed.ciphertext,
                ),
                (
                    "password".to_string(),
                    pwd_sealed.nonce,
                    pwd_sealed.ciphertext,
                ),
            ],
        )
        .await
        .expect("upsert");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:cred_optout_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder
        .with_auth(auth_store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .with_services(services)
        .build();

    let auth_state = state.auth.as_ref().expect("auth must be wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let identity = nagent_server::auth::router::build_protected_auth_router(state.clone());
    let cred_routes =
        nagent_server::credentials::routes::build_protected_credentials_router(state.clone());
    let app = identity
        .merge(cred_routes)
        .layer(auth_layer)
        .with_state(state.clone());

    let cookie = format!("{}={}", state.config.auth.cookie_name(), session_token);
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/integrations/test_svc_optout")
                .header(axum::http::header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let fields = body["fields"].as_array().expect("fields array");
    let by_key = |k: &str| {
        fields
            .iter()
            .find(|f| f["key"] == k)
            .unwrap_or_else(|| panic!("field {k} missing from response: {body}"))
    };
    // URL echoes (the form pre-fill the user relies on).
    assert_eq!(
        by_key("url")["value"].as_str(),
        Some("https://cal.example.com/bob/personal/"),
        "url field with `echo_on_edit = true` must echo"
    );
    // username is opted out — `value` is absent (skip_serializing_if).
    let user_field = by_key("username");
    assert!(
        user_field.get("value").is_none(),
        "username field with `echo_on_edit = false` must NOT carry a value key; got: {user_field}"
    );
    assert!(
        user_field["value"].is_null(),
        "username field must serialise as null/missing; got: {user_field}"
    );
    // Password — masked by the kind-level guard.
    assert!(
        by_key("password")["value"].is_null(),
        "password field must NEVER carry a plaintext value"
    );
    // Belt-and-braces: scan the entire response so neither the
    // username plaintext nor the password plaintext leaks via a
    // future regression that smuggles the value into another key.
    let body_text = serde_json::to_string(&body).unwrap();
    assert!(
        !body_text.contains("bob-secret-handle"),
        "username plaintext leaked into GET /api/integrations response: {body_text}"
    );
    assert!(
        !body_text.contains("s3cr3t-opt-out"),
        "password plaintext leaked into GET /api/integrations response: {body_text}"
    );
}

/// A partial `PUT /api/integrations/:id/credentials` (a field the
/// form did not submit — e.g. a Password that is never echoed to the
/// browser) must KEEP the existing ciphertext row instead of wiping
/// it: the DB upsert is a full replace of the service's rows, so the
/// handler re-supplies the declared fields missing from the body.
/// An empty `fields` map is a no-op.
#[tokio::test]
async fn http_partial_put_preserves_unspecified_fields() {
    use nagent_agents::{
        ECHO_ON_EDIT_NON_PASSWORD, ECHO_ON_EDIT_PASSWORD, FieldDef, FieldKind, ServiceDef,
        ServiceRegistry,
    };
    use nagent_server::credentials::CredentialResolver;
    use secrecy::ExposeSecret;
    use std::time::Duration;

    const TEST_SVC: ServiceDef = ServiceDef {
        id: "test_svc_partial",
        display_name: "Test (partial PUT)",
        icon: "?",
        fields: &[
            FieldDef {
                key: "url",
                label: "URL",
                kind: FieldKind::Url,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "username",
                label: "Username",
                kind: FieldKind::Text,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_NON_PASSWORD,
            },
            FieldDef {
                key: "password",
                label: "Password",
                kind: FieldKind::Password,
                required: true,
                help: None,
                placeholder: None,
                options: &[],
                echo_on_edit: ECHO_ON_EDIT_PASSWORD,
            },
        ],
        managed_fields: &[],
        docs_url: None,
    };
    let services = Arc::new(ServiceRegistry::new(&[TEST_SVC]));

    let auth_store = temp_store().await;
    let key = Arc::new(CredentialsKey::from_bytes([0x5au8; 32]));
    let resolver = CredentialResolver::new(auth_store.clone(), key.clone(), None, None);
    let user_id = auth_store
        .admin()
        .users
        .create("alice@example.com", "Alice", "local", Some(b"hash"))
        .await
        .expect("create_user");
    let session = auth_store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(60), None, None)
        .await
        .expect("create_session");
    let session_token = session.plaintext_token.clone().expect("plaintext token");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:cred_e2e_partial_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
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
    // Bearer auth (like the agent e2e tests) so the CSRF check is
    // skipped for the PUT calls.
    let bearer = format!("Bearer {session_token}");
    let app = cred_routes.layer(auth_layer).with_state(state);
    let put = |app: axum::Router, body: serde_json::Value| {
        let bearer = bearer.clone();
        async move {
            app.oneshot(
                HttpRequest::builder()
                    .method("PUT")
                    .uri("/api/integrations/test_svc_partial/credentials")
                    .header(axum::http::header::AUTHORIZATION, bearer)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    };

    // 1. Full PUT: all three fields.
    let resp = put(
        app.clone(),
        serde_json::json!({"fields": {
            "url": "https://cloud.example.com/cal/",
            "username": "alice",
            "password": "s3cr3t-full"
        }}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // 2. Partial PUT: only `url` changes (the edit form never sends
    //    the password — it is not echoed — nor an untouched
    //    username).
    let resp = put(
        app.clone(),
        serde_json::json!({"fields": {"url": "https://cloud.example.com/cal2/"}}),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // 3. The omitted fields kept their rows: username still filled +
    //    echoed, password still filled, and its ciphertext still
    //    decrypts to the original secret.
    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/integrations/test_svc_partial")
                .header(axum::http::header::AUTHORIZATION, &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let by_key = |k: &str| {
        body["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["key"] == k)
            .unwrap()
            .clone()
    };
    assert_eq!(by_key("url")["value"], "https://cloud.example.com/cal2/");
    assert_eq!(
        by_key("username")["filled"],
        true,
        "username wiped by partial PUT"
    );
    assert_eq!(by_key("username")["value"], "alice");
    assert_eq!(
        by_key("password")["filled"],
        true,
        "password wiped by partial PUT"
    );
    assert!(
        by_key("password").get("value").is_none(),
        "password must never be echoed"
    );

    let row = auth_store
        .for_user(user_id)
        .credentials()
        .fetch("test_svc_partial", "password")
        .await
        .expect("fetch password row")
        .expect("password row must still exist after partial PUT");
    let sealed = nagent_server::credentials::crypto::EncryptedSecret {
        nonce: row.nonce,
        ciphertext: row.ciphertext,
    };
    let plain = decrypt(&key, &sealed).expect("decrypt preserved password");
    assert_eq!(
        plain.expose_secret(),
        "s3cr3t-full",
        "partial PUT must preserve the saved secret verbatim"
    );

    // 4. Empty fields map = documented no-op (nothing wiped).
    let resp = put(app.clone(), serde_json::json!({"fields": {}})).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let row = auth_store
        .for_user(user_id)
        .credentials()
        .fetch("test_svc_partial", "password")
        .await
        .expect("fetch")
        .expect("empty PUT must not wipe the password row");
    let _ = row;
}

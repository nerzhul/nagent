//! End-to-end test for the per-user LLM provider registry (plan
//! 1796220971384 phase 1): `GET/POST /api/llm/providers`,
//! `PATCH/DELETE /api/llm/providers/:name` — auth gating, CRUD,
//! duplicate-name 409, the reserved `internal` id, `visible_models`
//! validation, the vault API-key lifecycle (`has_api_key` only —
//! never the plaintext, AGENTS.md §6), rename moving the vault key,
//! and cross-user isolation.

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
    bearer: String,
    bearer_b: String,
}

async fn boot() -> Harness {
    let store = temp_store("llm_prov_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b@example.com", "B", "local", Some(b"hash"))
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

    let key = Arc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [3u8; 32],
    ));
    let resolver = nagent_server::credentials::resolver::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:llm_prov_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let llm_client =
        nagent_server::llm::client::LlmClient::new(Arc::new(nagent_server::config::LlmConfig {
            enabled: true,
            ..Default::default()
        }))
        .expect("llm client");
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .with_llm(llm_client)
        .build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::llm::providers::build_llm_providers_router()
        .layer(auth_layer)
        .with_state(state);

    Harness {
        app,
        store,
        bearer: bearer_a,
        bearer_b,
    }
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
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
    let json = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    (status, json)
}

fn provider_body(name: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "kind": "openai",
        "base_url": "https://api.openai.com/v1",
        "default_model": "gpt-4o",
        "api_key": "sk-test-secret-123",
    })
}

#[tokio::test]
async fn llm_providers_crud_vault_and_isolation() {
    let h = boot().await;

    // Unauthenticated → 401.
    let (status, _) = call(&h, "GET", "/api/llm/providers", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // List starts with the internal provider only.
    let (status, body) = call(&h, "GET", "/api/llm/providers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let providers = body["providers"].as_array().expect("providers array");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["id"], "internal");
    assert_eq!(providers[0]["scope"], "internal");

    // Reserved id rejected.
    let (status, _) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(provider_body("internal")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Bad kind rejected.
    let mut bad_kind = provider_body("perso");
    bad_kind["kind"] = serde_json::json!("google");
    let (status, _) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(bad_kind),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Bad visible_models rejected.
    let mut bad_vis = provider_body("perso");
    bad_vis["visible_models"] = serde_json::json!("everything");
    let (status, _) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(bad_vis),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Create → 201, api_key write-only (has_api_key true, key absent).
    let (status, body) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(provider_body("perso-openai")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["id"], "perso-openai");
    assert_eq!(body["scope"], "user");
    assert_eq!(body["has_api_key"], true);
    assert!(
        body.get("api_key").is_none(),
        "api_key must never be returned"
    );
    assert!(
        !body.to_string().contains("sk-test-secret-123"),
        "the plaintext key must not appear anywhere in the response"
    );

    // The vault row exists encrypted; the plaintext is not stored raw.
    let user_a = h
        .store
        .admin()
        .users
        .list(None)
        .await
        .expect("users")
        .into_iter()
        .find(|u| u.email == "a@example.com")
        .expect("user A")
        .id;
    let row = h
        .store
        .for_user(user_a)
        .credentials()
        .fetch("llm_provider_perso-openai", "api_key")
        .await
        .expect("vault fetch")
        .expect("api_key row");
    let raw = String::from_utf8_lossy(&row.ciphertext).into_owned();
    assert!(
        !raw.contains("sk-test-secret-123"),
        "ciphertext must not contain the plaintext key"
    );

    // Duplicate name → 409.
    let (status, _) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(provider_body("perso-openai")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // List now shows internal + the user provider.
    let (status, body) = call(&h, "GET", "/api/llm/providers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let providers = body["providers"].as_array().expect("providers array");
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[1]["id"], "perso-openai");

    // Cross-user isolation: user B sees only internal, cannot get/delete A's.
    let (status, body) = call(&h, "GET", "/api/llm/providers", None, Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["providers"].as_array().unwrap().len(), 1);
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/llm/providers/perso-openai",
        None,
        Some(&h.bearer_b),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Patch: rename + restrict visible_models; the vault key follows
    // the rename (still present under the new service id).
    let (status, body) = call(
        &h,
        "PATCH",
        "/api/llm/providers/perso-openai",
        Some(serde_json::json!({
            "name": "perso",
            "visible_models": ["gpt-4o"],
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], "perso");
    assert_eq!(body["visible_models"], "[\"gpt-4o\"]");
    assert_eq!(body["has_api_key"], true, "rename must carry the vault key");
    assert!(
        h.store
            .for_user(user_a)
            .credentials()
            .fetch("llm_provider_perso", "api_key")
            .await
            .expect("vault fetch")
            .is_some()
    );
    assert!(
        h.store
            .for_user(user_a)
            .credentials()
            .fetch("llm_provider_perso-openai", "api_key")
            .await
            .expect("vault fetch")
            .is_none()
    );

    // Patch on internal → 400.
    let (status, _) = call(
        &h,
        "PATCH",
        "/api/llm/providers/internal",
        Some(serde_json::json!({"label": "x"})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Delete → 204 and the vault key is gone.
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/llm/providers/perso",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        h.store
            .for_user(user_a)
            .credentials()
            .fetch("llm_provider_perso", "api_key")
            .await
            .expect("vault fetch")
            .is_none()
    );

    // Delete again → 404.
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/llm/providers/perso",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// The featured-provider catalog + the generic `openai_compatible`
/// kind: the catalog route serves four entries with no key material,
/// and a custom endpoint can be created without an api_key.
#[tokio::test]
async fn provider_catalog_and_openai_compatible_kind() {
    let h = boot().await;

    let (status, catalog) = call(
        &h,
        "GET",
        "/api/llm/providers/catalog",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entries = catalog.as_array().expect("catalog array");
    assert_eq!(entries.len(), 4);
    let ids: Vec<&str> = entries.iter().filter_map(|e| e["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec!["openai", "anthropic", "mistral", "openai_compatible"]
    );
    let raw = serde_json::to_string(&catalog).unwrap();
    assert!(!raw.contains("sk-test"), "no key material in catalog");

    let mut body = provider_body("my-vllm");
    body["kind"] = serde_json::json!("openai_compatible");
    body["base_url"] = serde_json::json!("http://127.0.0.1:8000/v1");
    body["default_model"] = serde_json::json!("qwen2.5-32b");
    body.as_object_mut().unwrap().remove("api_key");
    let (status, created) = call(
        &h,
        "POST",
        "/api/llm/providers",
        Some(body),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["kind"], "openai_compatible");
    assert_eq!(created["has_api_key"], false);

    // Duplicate name → 409, kind-independent.
    let mut dup = provider_body("my-vllm");
    dup["kind"] = serde_json::json!("openai_compatible");
    dup["base_url"] = serde_json::json!("http://127.0.0.1:8000/v1");
    let (status, _) = call(&h, "POST", "/api/llm/providers", Some(dup), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// Phase 2 routing: `resolve_upstream` picks the user provider from
/// the `x-llm-provider` header or the `provider/model` full id, and
/// decrypts its vault API key. The resolved struct's `Debug` must
/// never print the key (AGENTS.md §6).
#[tokio::test]
async fn resolve_upstream_routes_to_user_provider() {
    use std::sync::Arc as StdArc;

    use nagent_server::config::{LlmConfig, LlmProvider};
    use nagent_server::llm::client::LlmClient;
    use nagent_server::llm::providers::INTERNAL_PROVIDER_ID;
    use nagent_server::llm::resolve::{LLM_PROVIDER_HEADER, resolve_upstream};

    let store = temp_store("llm_resolve_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("r@example.com", "R", "local", Some(b"hash"))
        .await
        .expect("create user");

    let key = StdArc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [7u8; 32],
    ));
    let resolver = nagent_server::credentials::resolver::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    );

    let llm_cfg = LlmConfig {
        enabled: true,
        provider: LlmProvider::Ollama,
        base_url: "http://127.0.0.1:11434".into(),
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        ..Default::default()
    };
    let llm_client = LlmClient::new(StdArc::new(llm_cfg.clone())).expect("client");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:llm_resolve_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(StdArc::new(resolver), key.clone())
        .with_llm(llm_client)
        .build();
    let app = StdArc::new(state);
    let auth = app.auth.as_ref().expect("auth");

    // Register a user provider + its vault key directly.
    let row = auth
        .store
        .for_user(user_a)
        .llm_providers()
        .create(nagent_db::NewLlmProvider {
            name: "perso".into(),
            kind: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            default_model: "gpt-4o".into(),
            visible_models: "[\"gpt-4o\"]".into(),
            enabled: true,
        })
        .await
        .expect("create provider");
    let sealed =
        nagent_server::credentials::crypto::encrypt(&key, "sk-resolve-secret").expect("encrypt");
    auth.store
        .for_user(user_a)
        .credentials()
        .upsert(
            "llm_provider_perso",
            &[("api_key".to_string(), sealed.nonce, sealed.ciphertext)],
        )
        .await
        .expect("vault upsert");
    assert_eq!(row.name, "perso");

    let auth_user = nagent_db::AuthUser {
        id: user_a,
        email: "r@example.com".into(),
        display_name: "R".into(),
        provider: "local".into(),
        roles: vec![],
        created_at: chrono::Utc::now(),
        csrf_token: "csrf".into(),
        session_expires_at: chrono::Utc::now(),
        session_source: nagent_db::SessionSource::Bearer,
        session_token_hash: [0u8; nagent_db::SESSION_HASH_BYTES],
    };

    // No header, bare model → internal.
    let headers = axum::http::HeaderMap::new();
    let r = resolve_upstream(
        app.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        Some("llama3.1".into()),
    )
    .await
    .expect("internal resolves");
    assert_eq!(r.provider_id, INTERNAL_PROVIDER_ID);
    assert_eq!(r.cfg.base_url, "http://127.0.0.1:11434");
    assert_eq!(r.model, "llama3.1");

    // Header selects the user provider; its key is decrypted and its
    // base_url wins.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        LLM_PROVIDER_HEADER,
        axum::http::HeaderValue::from_static("perso"),
    );
    let r = resolve_upstream(
        app.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect("user provider resolves");
    assert_eq!(r.provider_id, "perso");
    assert_eq!(r.cfg.base_url, "https://api.openai.com/v1");
    assert_eq!(
        r.model, "gpt-4o",
        "bare model falls back to the provider default"
    );
    assert_eq!(r.cfg.api_key.as_deref(), Some("sk-resolve-secret"));
    let dbg = format!("{:?}", r);
    assert!(
        !dbg.contains("sk-resolve-secret"),
        "ResolvedUpstream Debug must not leak the api key: {dbg}"
    );

    // `provider/model` full id selects the provider and strips the prefix.
    let headers = axum::http::HeaderMap::new();
    let r = resolve_upstream(
        app.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        Some("perso/gpt-4o-mini".into()),
    )
    .await
    .expect("full id resolves");
    assert_eq!(r.provider_id, "perso");
    assert_eq!(r.model, "gpt-4o-mini");

    // Unknown provider → 400-shaped error, no panic.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        LLM_PROVIDER_HEADER,
        axum::http::HeaderValue::from_static("ghost"),
    );
    let err = resolve_upstream(
        app.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect_err("unknown provider must fail");
    assert!(err.to_string().contains("ghost"));

    // The generic `openai_compatible` kind resolves onto
    // `LlmProvider::OpenAiCompatible` with the row's own base_url and
    // works with no vault key at all (self-hosted endpoints).
    auth.store
        .for_user(user_a)
        .llm_providers()
        .create(nagent_db::NewLlmProvider {
            name: "my-vllm".into(),
            kind: "openai_compatible".into(),
            base_url: "http://127.0.0.1:8000/v1".into(),
            default_model: "qwen2.5-32b".into(),
            visible_models: "\"all\"".into(),
            enabled: true,
        })
        .await
        .expect("create openai_compatible provider");
    let headers = axum::http::HeaderMap::new();
    let r = resolve_upstream(
        app.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        Some("my-vllm/qwen".into()),
    )
    .await
    .expect("openai_compatible resolves");
    assert_eq!(r.provider_id, "my-vllm");
    assert_eq!(r.model, "qwen");
    assert_eq!(r.cfg.provider, LlmProvider::OpenAiCompatible);
    assert_eq!(r.cfg.base_url, "http://127.0.0.1:8000/v1");
    assert!(r.cfg.api_key.is_none());
}

/// Migration 0019: the `internal` provider is editable at runtime —
/// `visible_models` + `enabled` only — via `PATCH
/// /api/llm/providers/internal`, surfaced on `GET
/// /api/llm/providers`, and enforced by `resolve_upstream` (a
/// disabled internal provider rejects requests).
#[tokio::test]
async fn internal_override_edit_disable_and_enforce() {
    use std::sync::Arc as StdArc;

    use nagent_server::config::{LlmConfig, LlmProvider};
    use nagent_server::llm::client::LlmClient;
    use nagent_server::llm::resolve::{LLM_PROVIDER_HEADER, resolve_upstream};

    let store = temp_store("llm_internal_ov_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("i@example.com", "I", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session_a = store
        .admin()
        .sessions
        .create(user_a, Duration::from_secs(3600), None, None)
        .await
        .expect("session");
    let bearer = format!(
        "Bearer {}",
        session_a.plaintext_token.clone().expect("token")
    );

    let key = StdArc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [9u8; 32],
    ));
    let resolver = nagent_server::credentials::resolver::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    );
    let llm_cfg = LlmConfig {
        enabled: true,
        provider: LlmProvider::Mistral,
        base_url: "https://api.mistral.ai/v1".into(),
        default_model: "mistral-small-latest".into(),
        visible_models: "\"all\"".into(),
        ..Default::default()
    };
    let llm_client = LlmClient::new(StdArc::new(llm_cfg)).expect("client");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:llm_internal_ov_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(StdArc::new(resolver), key)
        .with_llm(llm_client)
        .build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::llm::providers::build_llm_providers_router()
        .layer(auth_layer)
        .with_state(state.clone());
    let h = Harness {
        app,
        store: store.clone(),
        bearer,
        bearer_b: String::new(),
    };

    // Default: internal enabled, visible_models "all".
    let (status, body) = call(&h, "GET", "/api/llm/providers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let internal = &body["providers"][0];
    assert_eq!(internal["id"], "internal");
    assert_eq!(internal["enabled"], true);
    assert_eq!(internal["visible_models"], "\"all\"");

    // Boot-config fields are rejected on internal.
    let (status, _) = call(
        &h,
        "PATCH",
        "/api/llm/providers/internal",
        Some(serde_json::json!({"base_url": "https://evil.example"})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Restrict visible_models.
    let (status, body) = call(
        &h,
        "PATCH",
        "/api/llm/providers/internal",
        Some(serde_json::json!({"visible_models": ["mistral-small-latest"]})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["visible_models"], "[\"mistral-small-latest\"]");
    assert_eq!(body["enabled"], true);

    // Persisted in the override table.
    let ov = store
        .for_user(user_a)
        .llm_internal_override()
        .get()
        .await
        .expect("override get")
        .expect("override row");
    assert_eq!(ov.visible_models, "[\"mistral-small-latest\"]");
    assert!(ov.enabled);

    // Disable internal → resolve_upstream rejects it.
    let (status, body) = call(
        &h,
        "PATCH",
        "/api/llm/providers/internal",
        Some(serde_json::json!({"enabled": false})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);

    let auth_user = nagent_db::AuthUser {
        id: user_a,
        email: "i@example.com".into(),
        display_name: "I".into(),
        provider: "local".into(),
        roles: vec![],
        created_at: chrono::Utc::now(),
        csrf_token: "csrf".into(),
        session_expires_at: chrono::Utc::now(),
        session_source: nagent_db::SessionSource::Bearer,
        session_token_hash: [0u8; nagent_db::SESSION_HASH_BYTES],
    };
    let auth = state.auth.as_ref().expect("auth");
    let headers = axum::http::HeaderMap::new();
    let err = resolve_upstream(
        state.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect_err("disabled internal must not resolve");
    assert!(
        err.to_string().contains("disabled"),
        "unexpected error: {err}"
    );
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        LLM_PROVIDER_HEADER,
        axum::http::HeaderValue::from_static("internal"),
    );
    let err = resolve_upstream(
        state.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect_err("header-selected disabled internal must not resolve");
    assert!(err.to_string().contains("disabled"));

    // Re-enable → resolves again.
    let (status, _) = call(
        &h,
        "PATCH",
        "/api/llm/providers/internal",
        Some(serde_json::json!({"enabled": true})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let r = resolve_upstream(
        state.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect("re-enabled internal resolves");
    assert_eq!(r.provider_id, "internal");
}

/// `llm.enabled = false` disables only the `internal` provider: the
/// proxy stays wired, a registered user provider still resolves, and
/// requests that fall back to `internal` fail with a clear error.
#[tokio::test]
async fn llm_disabled_keeps_user_providers_alive() {
    use std::sync::Arc as StdArc;

    use nagent_server::config::{LlmConfig, LlmProvider};
    use nagent_server::llm::client::LlmClient;
    use nagent_server::llm::resolve::{LLM_PROVIDER_HEADER, resolve_upstream};

    let store = temp_store("llm_disabled_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("d@example.com", "D", "local", Some(b"hash"))
        .await
        .expect("create user");
    let key = StdArc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [11u8; 32],
    ));
    let resolver = nagent_server::credentials::resolver::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    );
    let llm_cfg = LlmConfig {
        enabled: false,
        provider: LlmProvider::Ollama,
        base_url: "http://127.0.0.1:11434".into(),
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        ..Default::default()
    };
    let llm_client = LlmClient::new(StdArc::new(llm_cfg)).expect("client");

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:llm_disabled_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(StdArc::new(resolver), key)
        .with_llm(llm_client)
        .build();
    let auth = state.auth.as_ref().expect("auth");

    auth.store
        .for_user(user_a)
        .llm_providers()
        .create(nagent_db::NewLlmProvider {
            name: "perso".into(),
            kind: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            default_model: "gpt-4o".into(),
            visible_models: "\"all\"".into(),
            enabled: true,
        })
        .await
        .expect("create provider");

    let auth_user = nagent_db::AuthUser {
        id: user_a,
        email: "d@example.com".into(),
        display_name: "D".into(),
        provider: "local".into(),
        roles: vec![],
        created_at: chrono::Utc::now(),
        csrf_token: "csrf".into(),
        session_expires_at: chrono::Utc::now(),
        session_source: nagent_db::SessionSource::Bearer,
        session_token_hash: [0u8; nagent_db::SESSION_HASH_BYTES],
    };

    // Internal is rejected even though the proxy itself is wired.
    let headers = axum::http::HeaderMap::new();
    let err = resolve_upstream(
        state.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect_err("internal must be rejected when llm.enabled=false");
    assert!(
        err.to_string().contains("internal"),
        "unexpected error: {err}"
    );

    // The user provider still resolves through the same proxy.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        LLM_PROVIDER_HEADER,
        axum::http::HeaderValue::from_static("perso"),
    );
    let r = resolve_upstream(
        state.llm.as_ref(),
        Some(auth),
        Some(auth_user.id),
        &headers,
        None,
    )
    .await
    .expect("user provider resolves with llm.enabled=false");
    assert_eq!(r.provider_id, "perso");
    assert_eq!(r.cfg.base_url, "https://api.openai.com/v1");
}

/// Spawn a mock upstream that answers `GET /v1/models` with a fixed
/// status + JSON body. Returns the bare base url (`http://127.0.0.1:port`).
async fn spawn_models_upstream(status: StatusCode, body: &'static str) -> String {
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || async move {
            (
                status,
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("application/json"),
                )],
                body,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// The settings "List models" endpoints must surface upstream failures
/// as 502 instead of collapsing to a one-entry fallback list: with a
/// bad URL or API key the old behaviour answered `{"models":[""]}` and
/// the UI reported "1 models loaded." (plan vue3-ui-adoption, bug
/// report 2026-12-05: Ollama URL answered 401, UI still showed 1 model).
#[tokio::test]
async fn probe_and_list_models_surface_upstream_failure() {
    let h = boot().await;

    // Upstream answers 401 → probe-models returns 502 carrying the
    // upstream status, and never echoes the api key.
    let upstream_401 =
        spawn_models_upstream(StatusCode::UNAUTHORIZED, r#"{"error":"bad key"}"#).await;
    let (status, body) = call(
        &h,
        "POST",
        "/api/llm/providers/probe-models",
        Some(serde_json::json!({
            "kind": "openai_compatible",
            "base_url": upstream_401,
            "api_key": "sk-test-secret-123",
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let msg = body["error"].as_str().unwrap_or("");
    assert!(
        msg.contains("401"),
        "error must carry the upstream status, got: {msg}"
    );
    assert!(
        !body.to_string().contains("sk-test-secret-123"),
        "the api key must never appear in the error body"
    );

    // Unreachable upstream → 502 as well, not a fallback list.
    let (status, body) = call(
        &h,
        "POST",
        "/api/llm/providers/probe-models",
        Some(serde_json::json!({
            "kind": "ollama",
            "base_url": "http://127.0.0.1:1",
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().is_some());

    // Healthy upstream → the real model list, verbatim.
    let upstream_ok = spawn_models_upstream(
        StatusCode::OK,
        r#"{"object":"list","data":[{"id":"llama3.1"},{"id":"qwen3"}]}"#,
    )
    .await;
    let (status, body) = call(
        &h,
        "POST",
        "/api/llm/providers/probe-models",
        Some(serde_json::json!({
            "kind": "ollama",
            "base_url": upstream_ok,
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["models"], serde_json::json!(["llama3.1", "qwen3"]));

    // Same contract for a saved provider: GET .../providers/:name/models
    // 502s when its upstream is down, instead of returning
    // [default_model].
    let mut p = provider_body("perso-ollama");
    p["kind"] = serde_json::json!("ollama");
    p["base_url"] = serde_json::json!(upstream_401);
    p["default_model"] = serde_json::json!("llama3.1");
    let (status, _) = call(&h, "POST", "/api/llm/providers", Some(p), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &h,
        "GET",
        "/api/llm/providers/perso-ollama/models",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap_or("").contains("401"));

    // And the happy path for a saved provider returns the upstream list.
    let mut p = provider_body("perso-ok");
    p["kind"] = serde_json::json!("ollama");
    p["base_url"] = serde_json::json!(upstream_ok);
    p["default_model"] = serde_json::json!("llama3.1");
    let (status, _) = call(&h, "POST", "/api/llm/providers", Some(p), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &h,
        "GET",
        "/api/llm/providers/perso-ok/models",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["models"], serde_json::json!(["llama3.1", "qwen3"]));
}

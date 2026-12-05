//! `/api/llm/providers*` HTTP surface — LLM provider registry (plan
//! 1796220971384 phase 1).
//!
//! Routes (all on the auth-protected subtree, CSRF-checked on the
//! mutating ones):
//!
//! - `GET    /api/llm/providers`         — list: the `internal` instance
//!   provider first, then the caller's own providers
//! - `POST   /api/llm/providers`         — register one (409 on duplicate
//!   name, 400 on the reserved name `internal`)
//! - `PATCH  /api/llm/providers/:name`   — update one (404 when absent)
//! - `DELETE /api/llm/providers/:name`   — delete one (204; also drops
//!   the vault API key)
//!
//! The API key is accepted in the request body on create / update and
//! stored encrypted in the credentials vault under service
//! `llm_provider_<name>`, field `api_key`. It is never returned by any
//! route and never written to an audit row (AGENTS.md §6) — list
//! responses carry only a `has_api_key` boolean.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Extension as AxumExtension, Json, Router};
use nagent_db::{LlmProviderRow, NewLlmProvider};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;

/// The reserved provider id of the instance-wide default configured
/// through `[llm]` / `LLM_*`. User-registered providers may not use
/// it — the proxy resolves an absent `x-llm-provider` to this one.
pub const INTERNAL_PROVIDER_ID: &str = "internal";

/// Valid provider kinds on the wire. `ollama` covers any local
/// OpenAI-compatible server; `openai` / `mistral` are hosted
/// OpenAI-compatible APIs; `anthropic` gets its own request
/// translation (phase 3). `openai_compatible` is the generic
/// user-supplied endpoint speaking the OpenAI wire protocol
/// (OpenRouter, Groq, vLLM, LiteLLM, …) — `base_url` is free-form
/// and `api_key` is optional (self-hosted endpoints may have none).
/// The fixed `base_url` of the hosted kinds is a UI concern only:
/// the API itself accepts any non-empty URL for every kind.
pub const PROVIDER_KINDS: [&str; 5] = [
    "openai",
    "anthropic",
    "mistral",
    "ollama",
    "openai_compatible",
];

/// One featured card of the settings UI + the custom-endpoint flow.
/// Served verbatim by `GET /api/llm/providers/catalog` so the UI's
/// kind / base_url / copy never drift from the server.
#[derive(Debug, Serialize)]
pub struct ProviderCatalogEntry {
    /// Featured card id / form prefill kind.
    pub id: &'static str,
    pub label: &'static str,
    /// Empty for `openai_compatible` — the user supplies it.
    pub base_url: &'static str,
    pub editable_base_url: bool,
    /// Placeholder text for the API key field.
    pub key_hint: &'static str,
    pub docs_url: &'static str,
}

/// `ollama` is intentionally absent from the featured cards: it is a
/// local endpoint, not a hosted provider, and stays selectable in the
/// custom form's kind dropdown.
pub const PROVIDER_CATALOG: [ProviderCatalogEntry; 4] = [
    ProviderCatalogEntry {
        id: "openai",
        label: "OpenAI",
        base_url: "https://api.openai.com/v1",
        editable_base_url: false,
        key_hint: "sk-…",
        docs_url: "https://platform.openai.com/docs/api-reference",
    },
    ProviderCatalogEntry {
        id: "anthropic",
        label: "Anthropic",
        base_url: "https://api.anthropic.com",
        editable_base_url: false,
        key_hint: "sk-ant-…",
        docs_url: "https://docs.anthropic.com/en/api/getting-started",
    },
    ProviderCatalogEntry {
        id: "mistral",
        label: "Mistral",
        base_url: "https://api.mistral.ai/v1",
        editable_base_url: false,
        key_hint: "Mistral API key",
        docs_url: "https://docs.mistral.ai/api/",
    },
    ProviderCatalogEntry {
        id: "openai_compatible",
        label: "OpenAI-compatible",
        base_url: "",
        editable_base_url: true,
        key_hint: "API key (optional for self-hosted)",
        docs_url: "",
    },
];

/// Same slug rule as MCP server names: `[a-z0-9][a-z0-9-_]{0,40}`.
pub fn is_valid_provider_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > 41 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn validate_visible_models(raw: &str) -> Result<(), AuthError> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::String(s)) if s == "all" => Ok(()),
        Ok(serde_json::Value::Array(items))
            if items
                .iter()
                .all(|v| v.as_str().is_some_and(|m| !m.trim().is_empty())) =>
        {
            Ok(())
        }
        _ => Err(AuthError::BadRequest(
            "visible_models must be the JSON string \"all\" or a JSON array of model ids".into(),
        )),
    }
}

/// JSON shape of one provider as returned by the API. The API key is
/// never included — only the `has_api_key` flag.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderJson {
    pub id: String,
    pub scope: &'static str,
    pub label: String,
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    /// Raw JSON text: `"all"` or `["model-id", …]`.
    pub visible_models: String,
    pub enabled: bool,
    pub has_api_key: bool,
}

fn row_to_json(row: &LlmProviderRow, has_api_key: bool) -> ProviderJson {
    ProviderJson {
        id: row.name.clone(),
        scope: "user",
        label: row.name.clone(),
        kind: row.kind.clone(),
        base_url: row.base_url.clone(),
        default_model: row.default_model.clone(),
        visible_models: row.visible_models.clone(),
        enabled: row.enabled,
        has_api_key,
    }
}

/// The `internal` provider projected from the live
/// [`crate::config::LlmConfig`] plus the runtime override
/// (`llm_internal_override`: `visible_models` display filter + the
/// `enabled` soft switch). The boot TOML `visible_models` is the
/// fallback when no override row exists yet.
async fn internal_to_json(state: &Arc<AppState>, user_id: uuid::Uuid) -> ProviderJson {
    let (kind, base_url, default_model, cfg_visible, has_api_key) = match state.llm.as_ref() {
        Some(llm) => {
            let cfg = llm.client.cfg();
            (
                cfg.provider.as_str().to_string(),
                cfg.base_url.clone(),
                cfg.default_model.clone(),
                cfg.visible_models.clone(),
                cfg.api_key.is_some(),
            )
        }
        None => (
            "ollama".to_string(),
            String::new(),
            String::new(),
            "\"all\"".to_string(),
            false,
        ),
    };
    let mut visible_models = cfg_visible;
    let mut enabled = state.llm.is_some();
    if let Some(auth) = state.auth.as_ref()
        && let Ok(Some(ov)) = auth
            .store
            .for_user(user_id)
            .llm_internal_override()
            .get()
            .await
    {
        visible_models = ov.visible_models;
        enabled = enabled && ov.enabled;
    }
    ProviderJson {
        id: INTERNAL_PROVIDER_ID.to_string(),
        scope: "internal",
        label: format!("Internal ({kind})"),
        kind,
        base_url,
        default_model,
        visible_models,
        enabled,
        has_api_key,
    }
}

/// `visible_models` on the wire: either the string `"all"` or a JSON
/// array of model ids. Normalised to raw JSON text for storage.
fn normalize_visible_models(v: serde_json::Value) -> Result<String, AuthError> {
    match v {
        serde_json::Value::String(s) => {
            validate_visible_models(&format!("\"{s}\""))?;
            Ok(format!("\"{s}\""))
        }
        other @ serde_json::Value::Array(_) => {
            let raw = other.to_string();
            validate_visible_models(&raw)?;
            Ok(raw)
        }
        _ => Err(AuthError::BadRequest(
            "visible_models must be \"all\" or a JSON array of model ids".into(),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct ProviderBody {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    /// `"all"` or `["model-id", …]`.
    #[serde(default = "default_visible_models")]
    pub visible_models: serde_json::Value,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Write-only. `None` on update keeps the previously saved key.
    pub api_key: Option<String>,
}

fn default_visible_models() -> serde_json::Value {
    serde_json::json!("all")
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ProviderPatchBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub visible_models: Option<serde_json::Value>,
    #[serde(default)]
    pub enabled: Option<bool>,
    pub api_key: Option<String>,
}

fn validate_body(body: &ProviderBody) -> Result<NewLlmProvider, AuthError> {
    if !is_valid_provider_name(&body.name) {
        return Err(AuthError::BadRequest(
            "provider name must match [a-z0-9][a-z0-9-_]{0,40}".into(),
        ));
    }
    if body.name == INTERNAL_PROVIDER_ID {
        return Err(AuthError::BadRequest(format!(
            "`{INTERNAL_PROVIDER_ID}` is reserved for the instance-wide provider"
        )));
    }
    if !PROVIDER_KINDS.contains(&body.kind.as_str()) {
        return Err(AuthError::BadRequest(format!(
            "kind must be one of {}",
            PROVIDER_KINDS.join(", ")
        )));
    }
    if body.base_url.trim().is_empty()
        || body.base_url.len() > nagent_db::llm_providers::MAX_LLM_PROVIDER_URL_BYTES
    {
        return Err(AuthError::BadRequest(
            "base_url must be a non-empty URL of at most 2048 bytes".into(),
        ));
    }
    if body.default_model.trim().is_empty() {
        return Err(AuthError::BadRequest(
            "default_model must not be empty".into(),
        ));
    }
    let visible_models = normalize_visible_models(body.visible_models.clone())?;
    Ok(NewLlmProvider {
        name: body.name.clone(),
        kind: body.kind.clone(),
        base_url: body.base_url.trim().to_string(),
        default_model: body.default_model.trim().to_string(),
        visible_models,
        enabled: body.enabled,
    })
}

fn auth_parts(state: &Arc<AppState>) -> Result<&crate::state::AuthState, AuthError> {
    state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))
}

/// Vault service id holding a provider's API key.
pub fn vault_service(name: &str) -> String {
    format!("llm_provider_{name}")
}

async fn store_api_key(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    name: &str,
    api_key: Option<&str>,
) -> Result<(), AuthError> {
    let Some(api_key) = api_key else {
        return Ok(());
    };
    let auth = auth_parts(state)?;
    let Some(key) = auth.credentials_key.as_ref() else {
        return Err(AuthError::Internal(
            "no credentials key configured; cannot store the provider API key".into(),
        ));
    };
    let sealed = crate::credentials::crypto::encrypt(key, api_key.trim())
        .map_err(|e| AuthError::Internal(format!("encrypt provider api_key failed: {e}")))?;
    auth.store
        .for_user(user_id)
        .credentials()
        .upsert(
            &vault_service(name),
            &[("api_key".to_string(), sealed.nonce, sealed.ciphertext)],
        )
        .await
        .map_err(AuthError::from)?;
    Ok(())
}

async fn has_api_key(state: &Arc<AppState>, user_id: uuid::Uuid, name: &str) -> bool {
    let Some(auth) = state.auth.as_ref() else {
        return false;
    };
    auth.store
        .for_user(user_id)
        .credentials()
        .list_field_keys(&vault_service(name))
        .await
        .map(|keys| keys.iter().any(|k| k == "api_key"))
        .unwrap_or(false)
}

async fn delete_api_key(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    name: &str,
) -> Result<(), AuthError> {
    let auth = auth_parts(state)?;
    auth.store
        .for_user(user_id)
        .credentials()
        .delete_service(&vault_service(name))
        .await
        .map_err(AuthError::from)?;
    Ok(())
}

/// `GET /api/llm/providers` — `internal` first, then the caller's.
pub async fn list_providers(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Json<serde_json::Value>, AuthError> {
    // `llm.enabled = false` takes the internal provider out of the
    // list entirely; user providers are unaffected.
    let internal_listed = state.llm.as_ref().is_some_and(|l| l.client.cfg().enabled);
    let mut providers = Vec::new();
    if internal_listed {
        providers.push(internal_to_json(&state, user.id).await);
    }
    let auth = auth_parts(&state)?;
    let rows = auth
        .store
        .for_user(user.id)
        .llm_providers()
        .list()
        .await
        .map_err(AuthError::from)?;
    for row in &rows {
        let has = has_api_key(&state, user.id, &row.name).await;
        providers.push(row_to_json(row, has));
    }
    Ok(Json(json!({ "providers": providers })))
}

/// `POST /api/llm/providers` — register a user provider.
pub async fn create_provider(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ProviderBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let req = validate_body(&body)?;
    let auth = auth_parts(&state)?;
    let scoped = auth.store.for_user(user.id).llm_providers();
    let row = scoped.create(req).await.map_err(AuthError::from)?;
    store_api_key(&state, user.id, &row.name, body.api_key.as_deref()).await?;
    let has = has_api_key(&state, user.id, &row.name).await;
    Ok((StatusCode::CREATED, Json(json!(row_to_json(&row, has)))).into_response())
}

/// `PATCH /api/llm/providers/:name` — partial update (rename allowed).
pub async fn update_provider(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<ProviderPatchBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    if name == INTERNAL_PROVIDER_ID {
        return update_internal(state, user, headers, body).await;
    }
    let auth = auth_parts(&state)?;
    let scoped = auth.store.for_user(user.id).llm_providers();
    let Some(existing) = scoped.get(&name).await.map_err(AuthError::from)? else {
        return Err(AuthError::NotFound);
    };
    let new_name = body.name.unwrap_or_else(|| existing.name.clone());
    if new_name != existing.name {
        if !is_valid_provider_name(&new_name) {
            return Err(AuthError::BadRequest(
                "provider name must match [a-z0-9][a-z0-9-_]{0,40}".into(),
            ));
        }
        if new_name == INTERNAL_PROVIDER_ID {
            return Err(AuthError::BadRequest(format!(
                "`{INTERNAL_PROVIDER_ID}` is reserved for the instance-wide provider"
            )));
        }
    }
    let kind = body.kind.unwrap_or_else(|| existing.kind.clone());
    if !PROVIDER_KINDS.contains(&kind.as_str()) {
        return Err(AuthError::BadRequest(format!(
            "kind must be one of {}",
            PROVIDER_KINDS.join(", ")
        )));
    }
    let base_url = body.base_url.unwrap_or_else(|| existing.base_url.clone());
    if base_url.trim().is_empty()
        || base_url.len() > nagent_db::llm_providers::MAX_LLM_PROVIDER_URL_BYTES
    {
        return Err(AuthError::BadRequest(
            "base_url must be a non-empty URL of at most 2048 bytes".into(),
        ));
    }
    let default_model = body
        .default_model
        .unwrap_or_else(|| existing.default_model.clone());
    if default_model.trim().is_empty() {
        return Err(AuthError::BadRequest(
            "default_model must not be empty".into(),
        ));
    }
    let visible_models = match &body.visible_models {
        Some(v) => normalize_visible_models(v.clone())?,
        None => existing.visible_models.clone(),
    };
    let enabled = body.enabled.unwrap_or(existing.enabled);
    let req = NewLlmProvider {
        name: new_name.clone(),
        kind,
        base_url: base_url.trim().to_string(),
        default_model: default_model.trim().to_string(),
        visible_models,
        enabled,
    };
    let Some(row) = scoped.update(&name, req).await.map_err(AuthError::from)? else {
        return Err(AuthError::NotFound);
    };
    // A rename moves the vault key to the new service id. The
    // encrypted row is copied verbatim — the plaintext key is never
    // decrypted on this path (AGENTS.md §6).
    if new_name != name {
        move_api_key(&state, user.id, &name, &new_name).await?;
    } else {
        store_api_key(&state, user.id, &row.name, body.api_key.as_deref()).await?;
    }
    let has = has_api_key(&state, user.id, &row.name).await;
    Ok(Json(json!(row_to_json(&row, has))).into_response())
}

/// `PATCH /api/llm/providers/internal` — the only knobs editable on
/// the instance-wide provider are `visible_models` and `enabled`;
/// kind / base_url / default_model / api_key stay boot-config driven.
async fn update_internal(
    state: Arc<AppState>,
    user: AuthUser,
    headers: axum::http::HeaderMap,
    body: ProviderPatchBody,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    if body.name.is_some()
        || body.kind.is_some()
        || body.base_url.is_some()
        || body.default_model.is_some()
        || body.api_key.is_some()
    {
        return Err(AuthError::BadRequest(
            "only visible_models and enabled can be edited on `internal`".into(),
        ));
    }
    if body.visible_models.is_none() && body.enabled.is_none() {
        return Err(AuthError::BadRequest(
            "nothing to update: pass visible_models and/or enabled".into(),
        ));
    }
    let auth = auth_parts(&state)?;
    let current = internal_to_json(&state, user.id).await;
    let visible_models = match &body.visible_models {
        Some(v) => normalize_visible_models(v.clone())?,
        None => current.visible_models,
    };
    let enabled = body.enabled.unwrap_or(current.enabled);
    auth.store
        .for_user(user.id)
        .llm_internal_override()
        .upsert(&visible_models, enabled)
        .await
        .map_err(AuthError::from)?;
    Ok(Json(json!(internal_to_json(&state, user.id).await)).into_response())
}

/// `GET /api/llm/providers/internal/models` — upstream model ids of
/// the internal provider, used by the settings edit dialog to build
/// the `visible_models` checkbox list. Unlike the page-load surfaces,
/// an upstream failure maps to 502 instead of a silent
/// `[default_model]` fallback, so a broken internal provider is
/// visible in the settings UI.
pub async fn list_internal_models(
    State(state): State<Arc<AppState>>,
    AxumExtension(_user): AxumExtension<AuthUser>,
) -> Result<Json<serde_json::Value>, AuthError> {
    let Some(llm) = state.llm.as_ref() else {
        return Ok(Json(json!({ "models": [] })));
    };
    let cfg = llm.client.cfg();
    let auth = crate::llm::anthropic::auth_headers(cfg);
    let models =
        match crate::llm::proxy::fetch_models_for_strict(&llm.client.http, &cfg.base_url, &auth)
            .await
        {
            Ok(models) => models,
            Err(e) => return Err(AuthError::BadGateway(e)),
        };
    Ok(Json(json!({ "models": models })))
}

/// `GET /api/llm/providers/:name/models` — upstream model ids of a
/// saved user provider, decrypted server-side from the vault (the
/// settings edit dialog calls this so "List models" works without
/// re-entering the key, which is never sent to the browser). An
/// upstream failure maps to 502 — the settings UI must show the real
/// error, not a single-model fallback that hides a bad URL or key.
pub async fn list_provider_models(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, AuthError> {
    if name == INTERNAL_PROVIDER_ID {
        return list_internal_models(State(state), AxumExtension(user)).await;
    }
    let auth = auth_parts(&state)?;
    let row = auth
        .store
        .for_user(user.id)
        .llm_providers()
        .get(&name)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let api_key = match auth.credentials_key.as_ref() {
        Some(key) => auth
            .store
            .for_user(user.id)
            .credentials()
            .fetch(&vault_service(&row.name), "api_key")
            .await
            .map_err(AuthError::from)?
            .and_then(|cred_row| {
                let sealed = crate::credentials::crypto::EncryptedSecret::from(&cred_row);
                crate::credentials::crypto::decrypt(key.as_ref(), &sealed)
                    .ok()
                    .map(|s| secrecy::ExposeSecret::expose_secret(&s).to_string())
            }),
        None => None,
    };
    let http = match state.llm.as_ref() {
        Some(llm) => llm.client.http.clone(),
        None => reqwest::Client::new(),
    };
    let auth_headers = match row.kind.as_str() {
        "anthropic" => {
            let mut tmp = state
                .llm
                .as_ref()
                .map(|l| l.client.cfg().clone())
                .unwrap_or_default();
            tmp.api_key = api_key.clone();
            crate::llm::anthropic::auth_headers(&tmp)
        }
        _ => crate::llm::client::bearer_header(api_key.as_deref())
            .into_iter()
            .collect::<Vec<_>>(),
    };
    let models =
        match crate::llm::proxy::fetch_models_for_strict(&http, &row.base_url, &auth_headers).await
        {
            Ok(models) => models,
            Err(e) => return Err(AuthError::BadGateway(e)),
        };
    Ok(Json(json!({ "models": models })))
}

/// Copy the encrypted `api_key` row from service `llm_provider_<old>`
/// to `llm_provider_<new>` and delete the old service. The ciphertext
/// moves as-is; the plaintext never leaves the vault crypto module.
async fn move_api_key(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    old: &str,
    new: &str,
) -> Result<(), AuthError> {
    let auth = auth_parts(state)?;
    let creds = auth.store.for_user(user_id).credentials();
    let row = creds
        .fetch(&vault_service(old), "api_key")
        .await
        .map_err(AuthError::from)?;
    if let Some(row) = row {
        creds
            .upsert(
                &vault_service(new),
                &[("api_key".to_string(), row.nonce, row.ciphertext)],
            )
            .await
            .map_err(AuthError::from)?;
    }
    creds
        .delete_service(&vault_service(old))
        .await
        .map_err(AuthError::from)?;
    Ok(())
}

/// `DELETE /api/llm/providers/:name` — 204; also drops the vault key.
pub async fn delete_provider(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(name): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    if name == INTERNAL_PROVIDER_ID {
        return Err(AuthError::BadRequest(format!(
            "`{INTERNAL_PROVIDER_ID}` is the instance-wide provider and cannot be deleted"
        )));
    }
    let auth = auth_parts(&state)?;
    let scoped = auth.store.for_user(user.id).llm_providers();
    let removed = scoped.delete(&name).await.map_err(AuthError::from)?;
    if removed == 0 {
        return Err(AuthError::NotFound);
    }
    delete_api_key(&state, user.id, &name).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/llm/providers/probe-models` — fetch the upstream model
/// list for a not-yet-saved provider (the settings "List models"
/// button). Body-supplied credentials drive the call only and are
/// never persisted or returned; the response carries model ids only
/// (AGENTS.md §6). An upstream failure maps to 502 with the upstream
/// status — never a silent one-model fallback.
#[derive(Debug, Deserialize)]
pub struct ProbeModelsBody {
    pub kind: String,
    pub base_url: String,
    pub api_key: Option<String>,
}

pub async fn probe_models(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<ProbeModelsBody>,
) -> Result<Json<serde_json::Value>, AuthError> {
    check_csrf(&headers, &user)?;
    if !PROVIDER_KINDS.contains(&body.kind.as_str()) {
        return Err(AuthError::BadRequest(format!(
            "kind must be one of {}",
            PROVIDER_KINDS.join(", ")
        )));
    }
    if body.base_url.trim().is_empty()
        || body.base_url.len() > nagent_db::llm_providers::MAX_LLM_PROVIDER_URL_BYTES
    {
        return Err(AuthError::BadRequest(
            "base_url must be a non-empty URL of at most 2048 bytes".into(),
        ));
    }
    let provider = match body.kind.as_str() {
        "anthropic" => crate::config::LlmProvider::Anthropic,
        "mistral" => crate::config::LlmProvider::Mistral,
        "ollama" => crate::config::LlmProvider::Ollama,
        _ => crate::config::LlmProvider::OpenAiCompatible,
    };
    let tmp = crate::config::LlmConfig {
        provider,
        base_url: body.base_url.trim().to_string(),
        api_key: body.api_key.clone(),
        ..Default::default()
    };
    let auth = crate::llm::anthropic::auth_headers(&tmp);
    let http = match state.llm.as_ref() {
        Some(llm) => llm.client.http.clone(),
        None => reqwest::Client::new(),
    };
    let models = match crate::llm::proxy::fetch_models_for_strict(&http, &tmp.base_url, &auth).await
    {
        Ok(models) => models,
        Err(e) => return Err(AuthError::BadGateway(e)),
    };
    Ok(Json(json!({ "models": models })))
}

/// `GET /api/llm/providers/catalog` — featured-card catalog for the
/// settings UI (labels, fixed base_urls, key hints). Read-only, no
/// secret material.
pub async fn provider_catalog() -> Json<serde_json::Value> {
    Json(json!(PROVIDER_CATALOG))
}

pub fn build_llm_providers_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/llm/providers",
            get(list_providers).post(create_provider),
        )
        .route("/api/llm/providers/catalog", get(provider_catalog))
        .route(
            "/api/llm/providers/probe-models",
            axum::routing::post(probe_models),
        )
        .route(
            "/api/llm/providers/internal/models",
            get(list_internal_models),
        )
        .route("/api/llm/providers/:name/models", get(list_provider_models))
        .route(
            "/api/llm/providers/:name",
            patch(update_provider).delete(delete_provider),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_name_rules() {
        assert!(is_valid_provider_name("perso-openai"));
        assert!(is_valid_provider_name("a"));
        assert!(is_valid_provider_name("9lives"));
        assert!(!is_valid_provider_name(""));
        assert!(!is_valid_provider_name("Bad"));
        assert!(!is_valid_provider_name("has space"));
        assert!(!is_valid_provider_name("x".repeat(42).as_str()));
        assert!(!is_valid_provider_name("internal/../etc"));
    }

    #[test]
    fn visible_models_accepts_all_or_id_list() {
        assert!(validate_visible_models("\"all\"").is_ok());
        assert!(validate_visible_models("[\"gpt-4o\", \"gpt-4o-mini\"]").is_ok());
        assert!(validate_visible_models("[]").is_ok());
        assert!(validate_visible_models("\"some\"").is_err());
        assert!(validate_visible_models("[\"gpt-4o\", 3]").is_err());
        assert!(validate_visible_models("[\"\"]").is_err());
        assert!(validate_visible_models("not json").is_err());
    }

    #[test]
    fn internal_id_is_reserved() {
        let body = ProviderBody {
            name: INTERNAL_PROVIDER_ID.to_string(),
            kind: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            default_model: "gpt-4o".into(),
            visible_models: serde_json::json!("all"),
            enabled: true,
            api_key: None,
        };
        let err = validate_body(&body).unwrap_err();
        assert!(matches!(err, AuthError::BadRequest(_)));
        assert!(err.to_string().contains("reserved"));
    }

    #[test]
    fn bad_kind_and_url_rejected() {
        let mut body = ProviderBody {
            name: "ok-name".into(),
            kind: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            default_model: "claude-sonnet-4-5".into(),
            visible_models: serde_json::json!("all"),
            enabled: true,
            api_key: None,
        };
        assert!(validate_body(&body).is_ok());
        body.kind = "google".into();
        assert!(validate_body(&body).is_err());
        body.kind = "ollama".into();
        body.base_url = "   ".into();
        assert!(validate_body(&body).is_err());
    }

    #[test]
    fn openai_compatible_kind_accepted_without_api_key() {
        let body = ProviderBody {
            name: "my-vllm".into(),
            kind: "openai_compatible".into(),
            base_url: "http://localhost:8000/v1".into(),
            default_model: "qwen2.5-32b".into(),
            visible_models: serde_json::json!("all"),
            enabled: true,
            api_key: None,
        };
        let req = validate_body(&body).expect("openai_compatible with no key is valid");
        assert_eq!(req.kind, "openai_compatible");
        assert_eq!(req.base_url, "http://localhost:8000/v1");
    }

    #[test]
    fn openai_compatible_kind_still_requires_base_url() {
        let body = ProviderBody {
            name: "my-vllm".into(),
            kind: "openai_compatible".into(),
            base_url: "  ".into(),
            default_model: "qwen2.5-32b".into(),
            visible_models: serde_json::json!("all"),
            enabled: true,
            api_key: None,
        };
        let err = validate_body(&body).unwrap_err();
        assert!(matches!(err, AuthError::BadRequest(_)));
        assert!(err.to_string().contains("base_url"));
    }

    #[test]
    fn provider_catalog_has_no_secret_material() {
        assert_eq!(PROVIDER_CATALOG.len(), 4);
        for entry in &PROVIDER_CATALOG {
            let json = serde_json::to_string(entry).expect("catalog entry serializes");
            assert!(!json.contains("api_key"));
            // key_hint is a short placeholder, never a full credential.
            assert!(entry.key_hint.len() < 64);
            if entry.id == "openai_compatible" {
                assert!(entry.editable_base_url);
                assert!(entry.base_url.is_empty());
            } else {
                assert!(!entry.editable_base_url);
                assert!(entry.base_url.starts_with("https://"));
            }
        }
    }
}

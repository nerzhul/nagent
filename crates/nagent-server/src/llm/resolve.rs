//! Per-request LLM provider resolution (plan 1796220971384 phase 2).
//!
//! A chat-completions request selects its upstream provider through
//! either of two channels:
//!
//! - the `x-llm-provider: <id>` header, or
//! - a `provider/model` full id in the request body's `model` field.
//!
//! Absent both, the `internal` instance provider (the `[llm]` /
//! `LLM_*` boot config) is used. User providers live in the
//! `llm_providers` table; their API key is decrypted from the vault
//! per request (service `llm_provider_<name>`, field `api_key`) and
//! never logged (AGENTS.md §6).

use axum::http::HeaderMap;
use secrecy::ExposeSecret;
use uuid::Uuid;

use crate::config::{LlmConfig, LlmProvider};
use crate::llm::client::LlmError;
use crate::llm::providers::{INTERNAL_PROVIDER_ID, vault_service};
use crate::state::{AuthState, LlmState};

/// Header carrying the explicit provider id for one request.
pub const LLM_PROVIDER_HEADER: &str = "x-llm-provider";

/// Split a `provider/model` full id into its two halves. A bare
/// model id yields `(None, model)`.
pub fn split_full_id(model: &str) -> (Option<&str>, &str) {
    match model.split_once('/') {
        Some((provider, rest)) if !provider.is_empty() && !rest.is_empty() => {
            (Some(provider), rest)
        }
        _ => (None, model),
    }
}

/// The upstream a single request will be forwarded to: a complete
/// [`LlmConfig`] resolved for the selected provider, plus the
/// provider id and the bare model id (full id stripped).
pub struct ResolvedUpstream {
    pub cfg: LlmConfig,
    pub provider_id: String,
    pub model: String,
}

/// Manual `Debug` so a stray log of the resolved upstream can never
/// print the provider API key carried in `cfg` (AGENTS.md §6).
impl std::fmt::Debug for ResolvedUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedUpstream")
            .field("provider_id", &self.provider_id)
            .field("model", &self.model)
            .field("base_url", &self.cfg.base_url)
            .finish_non_exhaustive()
    }
}

/// Map a user-provider `kind` onto the internal [`LlmProvider`] wire
/// family. `anthropic` currently rides the OpenAI-compatible forward
/// path; phase 3 of the plan gives it a dedicated translation.
fn kind_to_provider(kind: &str) -> LlmProvider {
    match kind {
        "ollama" => LlmProvider::Ollama,
        "mistral" => LlmProvider::Mistral,
        "anthropic" => LlmProvider::Anthropic,
        // Explicit arm for the generic user-supplied endpoint kind;
        // the catch-all below maps unknown kinds here too.
        "openai_compatible" => LlmProvider::OpenAiCompatible,
        _ => LlmProvider::OpenAiCompatible,
    }
}

/// Apply the `visible_models` display filter (raw JSON: `"all"` or an
/// array of ids) to a fetched model list. Display filter only — this
/// never gates `/v1/chat/completions`, it only shapes what the model
/// picker offers.
pub fn filter_visible(models: Vec<String>, visible_models_raw: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Value>(visible_models_raw) {
        Ok(serde_json::Value::Array(allow)) => {
            let allowed: std::collections::HashSet<&str> =
                allow.iter().filter_map(|v| v.as_str()).collect();
            models
                .into_iter()
                .filter(|m| allowed.contains(m.as_str()))
                .collect()
        }
        _ => models,
    }
}

/// Resolve the upstream for one `/v1/chat/completions` request.
///
/// `model` is the raw `model` field of the request body (may be a
/// `provider/model` full id). The header wins over the full id when
/// both are present. `user_id` is `None` on the `auth.enabled = false`
/// path — user providers are then unavailable and only `internal`
/// resolves.
pub async fn resolve_upstream(
    llm: Option<&LlmState>,
    auth: Option<&AuthState>,
    user_id: Option<Uuid>,
    headers: &HeaderMap,
    model: Option<String>,
) -> Result<ResolvedUpstream, LlmError> {
    let Some(llm_state) = llm else {
        return Err(LlmError::Disabled);
    };
    let internal = llm_state.client.cfg().clone();
    let raw_model = model.unwrap_or_default();
    let (hint_in_model, bare_model) = split_full_id(&raw_model);
    let header_hint = headers
        .get(LLM_PROVIDER_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let provider_id = header_hint
        .or(hint_in_model)
        .unwrap_or(INTERNAL_PROVIDER_ID);

    if provider_id == INTERNAL_PROVIDER_ID {
        // `llm.enabled = false` disables only the `internal` provider;
        // user providers below stay reachable.
        if !internal.enabled {
            return Err(LlmError::BadRequest(
                "the `internal` LLM provider is disabled (LLM_ENABLED=false)".into(),
            ));
        }
        // Per-user runtime override (`llm_internal_override`):
        // `enabled = false` soft-disables the instance provider for
        // this user; `visible_models` replaces the boot-config display
        // filter. With auth disabled there is no user row — the nil
        // UUID acts as the single implicit user's key.
        let mut internal = internal;
        if let Some(auth) = auth {
            let uid = user_id.unwrap_or_else(uuid::Uuid::nil);
            if let Ok(Some(ov)) = auth.store.for_user(uid).llm_internal_override().get().await {
                if !ov.enabled {
                    return Err(LlmError::BadRequest(
                        "the `internal` LLM provider is disabled".into(),
                    ));
                }
                internal.visible_models = ov.visible_models;
            }
        }
        let model = if bare_model.is_empty() {
            internal.default_model.clone()
        } else {
            bare_model.to_string()
        };
        return Ok(ResolvedUpstream {
            cfg: internal,
            provider_id: INTERNAL_PROVIDER_ID.to_string(),
            model,
        });
    }

    // User provider: needs the auth backend and an authenticated user.
    let (auth, uid) = match (auth, user_id) {
        (Some(a), Some(u)) => (a, u),
        _ => {
            return Err(LlmError::BadRequest(format!(
                "provider `{provider_id}` requires authentication"
            )));
        }
    };
    let row = auth
        .store
        .for_user(uid)
        .llm_providers()
        .get(provider_id)
        .await
        .map_err(|e| LlmError::BadRequest(format!("llm provider lookup failed: {e}")))?
        .ok_or_else(|| LlmError::BadRequest(format!("unknown LLM provider `{provider_id}`")))?;
    if !row.enabled {
        return Err(LlmError::BadRequest(format!(
            "LLM provider `{provider_id}` is disabled"
        )));
    }
    let api_key = match auth.credentials_key.as_ref() {
        Some(key) => match auth
            .store
            .for_user(uid)
            .credentials()
            .fetch(&vault_service(&row.name), "api_key")
            .await
        {
            Ok(Some(cred_row)) => {
                let sealed = crate::credentials::crypto::EncryptedSecret::from(&cred_row);
                match crate::credentials::crypto::decrypt(key.as_ref(), &sealed) {
                    Ok(secret) => Some(secret.expose_secret().to_string()),
                    Err(e) => {
                        tracing::warn!(
                            user_id = %uid,
                            error = %e,
                            "failed to decrypt llm provider api_key; continuing without it"
                        );
                        None
                    }
                }
            }
            Ok(None) => None,
            Err(e) => {
                return Err(LlmError::BadRequest(format!(
                    "llm provider credential read failed: {e}"
                )));
            }
        },
        None => None,
    };
    let mut cfg = internal.clone();
    cfg.provider = kind_to_provider(&row.kind);
    cfg.base_url = row.base_url.clone();
    cfg.default_model = row.default_model.clone();
    cfg.visible_models = row.visible_models.clone();
    cfg.api_key = api_key;
    let model = if bare_model.is_empty() {
        cfg.default_model.clone()
    } else {
        bare_model.to_string()
    };
    Ok(ResolvedUpstream {
        cfg,
        provider_id: row.name,
        model,
    })
}

/// Read the provider id stored on a chat session (`NULL` = internal).
pub async fn session_provider(
    auth: Option<&AuthState>,
    user_id: Option<Uuid>,
    session_id: Option<Uuid>,
) -> Option<String> {
    let (auth, user_id, session_id) = (auth?, user_id?, session_id?);
    auth.store
        .for_user(user_id)
        .chat_sessions()
        .get_llm_provider(&session_id.to_string())
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_id_split() {
        assert_eq!(split_full_id("gpt-4o"), (None, "gpt-4o"));
        assert_eq!(split_full_id("perso/gpt-4o"), (Some("perso"), "gpt-4o"));
        assert_eq!(
            split_full_id("internal/mistral-small-latest"),
            (Some("internal"), "mistral-small-latest")
        );
        assert_eq!(split_full_id("/orphan"), (None, "/orphan"));
        assert_eq!(split_full_id("orphan/"), (None, "orphan/"));
    }

    #[test]
    fn visible_models_filter() {
        let models = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(filter_visible(models.clone(), "\"all\""), models);
        assert_eq!(
            filter_visible(models.clone(), "[\"a\", \"c\"]"),
            vec!["a".to_string(), "c".to_string()]
        );
        assert!(filter_visible(models, "bogus").len() == 3);
    }
}

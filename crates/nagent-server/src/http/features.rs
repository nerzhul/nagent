//! `GET /api/features` — list enabled server features for the
//! frontend.
//!
//! Returns the set of optional subsystems the operator has turned
//! on at build + runtime. The browser fetches this once after
//! `/api/me` succeeds and uses the flags to gate UI sections
//! (the Documents panel, the Discussion-mode tab, the TTS
//! settings drawer, …). Without this endpoint the UI would
//! blindly render controls that 404 on every request when the
//! corresponding server subsystem is off — the user sees
//! broken UI rather than a curated feature surface.
//!
//! ## Wire shape
//!
//! ```http
//! GET /api/features
//! Cookie: nagent_session=<id>
//!
//! 200 OK
//! {
//! "documents": true,          // [documents].enabled = true
//! "llm": true,                // LLM proxy is wired
//! "llm_models": ["qwen2.5:14b", "llama3.1"], // upstream models (or [default_model] fallback)
//! "llm_provider": "ollama",   // [llm].provider ("ollama" | "openai-compatible" | "mistral")
//! "voice_embedded": false,    // always false now: STT/TTS run in nagent-voice-service
//! "stt": true,                // [voice.external] configured (voice served externally)
//! "tts": true,                // same as stt (the voice service exposes both)
//! "agents": true,             // at least one agent registered
//! "agent_names": ["get_weather", "read_document", ...],
//! "chat_sessions": true,      // X-Chat-Session-Id binding wired
//! "tools": ["get_weather", "read_document", ...]
//! }
//! ```
//!
//! `llm_models` is populated only when `llm: true`. The frontend reads
//! it once after `/api/me` succeeds and uses it to paint the
//! Discussion-mode `<select id="chat-model">` without a separate
//! `/v1/models` round-trip. The fetch is bounded by a short timeout
//! (see [`crate::llm::proxy::UPSTREAM_MODELS_TIMEOUT`]) so a slow or
//! unreachable Ollama does not delay page load — on any failure the
//! list collapses to `[default_model]` and the dropdown still has one
//! usable entry.
//!
//! The endpoint is authenticated (`RequireAuth` middleware) —
//! the response is not user-specific but the same envelope
//! already gates every other `/api/*` route. Cookies are
//! sufficient; CSRF is not checked because this is a `GET`.
//!
//! ## Voice split (plan 1791998742957)
//!
//! `voice_embedded` is always `false`: this binary never compiles the
//! STT/TTS pipeline — it lives in the standalone `nagent-voice-service`.
//! `stt` / `tts` therefore report whether the external voice service is
//! configured (`[voice.external]` present), so the frontend still shows
//! the mic / TTS controls when the split is deployed.

use std::sync::Arc;

use axum::extract::State;

/// One model entry in a [`ModelGroup`]: the bare upstream id plus the
/// `provider/model` full id the chat request should send.
#[derive(Debug, Clone, Serialize)]
pub struct ModelEntry {
    pub id: String,
    pub full_id: String,
}

/// One provider's slice of the model list (plan 1796220971384).
#[derive(Debug, Clone, Serialize)]
pub struct ModelGroup {
    pub provider: String,
    pub scope: &'static str,
    pub label: String,
    pub kind: String,
    pub models: Vec<ModelEntry>,
}
use axum::Json;
use serde::Serialize;

use crate::AppState;

/// Response shape of `GET /api/features`. Each flag is a boolean
/// indicating whether the corresponding subsystem is wired and
/// reachable from the request handler. The frontend reads this
/// once after `/api/me` succeeds and hides any UI element whose
/// flag is `false`.
///
/// New flags are additive — old clients ignore unknown fields
/// (serde default behaviour with `serde_json::Value` lookups
/// on the JS side). Renames are a breaking change.
#[derive(Debug, Clone, Serialize)]
pub struct Features {
    /// `[documents].enabled = true` AND the auth DB is
    /// reachable so the `uploaded_documents` table exists.
    /// The Discussion-mode Documents panel listens to this flag
    /// and removes itself from the DOM when `false`.
    #[serde(rename = "documents")]
    pub documents_enabled: bool,
    /// LLM proxy is wired (`state.llm.is_some()`). When false the
    /// Discussion-mode tab is hidden because every chat
    /// completion would fail with a 503.
    #[serde(rename = "llm")]
    pub llm_enabled: bool,
    /// Chat UI master switch (`[chat].enabled` / `CHAT_ENABLED`,
    /// default true). When false the frontend hides the Discussion
    /// tab and shows the disabled notice, whatever providers exist.
    #[serde(rename = "chat")]
    pub chat_enabled: bool,
    /// Models served by the upstream LLM (Ollama / OpenAI-compatible).
    /// Populated only when [`Self::llm_enabled`] is `true`; `[]`
    /// otherwise. The frontend uses this to populate the
    /// `<select id="chat-model">` dropdown without a separate
    /// `/v1/models` round-trip. On upstream failure the list
    /// collapses to a single-entry fallback (`[default_model]`) so
    /// the dropdown is never empty.
    #[serde(rename = "llm_models")]
    pub llm_models: Vec<String>,
    /// Models grouped by provider (plan 1796220971384 phase 2): the
    /// `internal` instance provider first, then the caller's enabled
    /// user providers. Each model carries its `provider/model` full id.
    /// `visible_models` (per provider) is applied here — a display
    /// filter only, hidden models stay callable via `/v1/chat/completions`.
    /// Populated only when [`Self::llm_enabled`] is `true`.
    #[serde(rename = "llm_model_groups")]
    pub llm_model_groups: Vec<ModelGroup>,
    /// Upstream provider family (`ollama`, `openai-compatible`,
    /// `mistral`) from `[llm].provider`. `None` when the LLM proxy is
    /// not wired. The frontend uses it to pick the right remediation
    /// hint on a `model_not_found` error (e.g. "pick another model in
    /// the dropdown" for a hosted provider instead of `ollama pull`).
    #[serde(rename = "llm_provider")]
    pub llm_provider: Option<String>,
    /// The external voice service is configured
    /// (`[voice.external]` present): the browser can mint a JWT via
    /// `GET /api/voice/token` and reach the voice service's `/ws`
    /// STT pipeline. When false the frontend hides every STT
    /// control (mic button, language picker, voice oscilloscope, …)
    /// so the user never sees a broken Record button.
    #[serde(rename = "stt")]
    pub stt_enabled: bool,
    /// Same external voice service exposes the TTS engine
    /// (`/v1/audio/*`). When false the TTS settings drawer is hidden
    /// and "Read aloud" is a no-op.
    #[serde(rename = "tts")]
    pub tts_enabled: bool,
    /// At least one LLM agent is registered (i.e. the
    /// `AgentRegistry` is non-empty AND `state.agents` is
    /// `Some`). Tool-call surfaces (the chat-pill badge, the
    /// agent toggle) hide when false.
    #[serde(rename = "agents")]
    pub agents_enabled: bool,
    /// Names of the agents actually wired (subset of
    /// `features.agents`). The frontend uses this to render
    /// per-agent UI hints (e.g. "weather card" mention only when
    /// `get_weather` is in the list).
    #[serde(rename = "agent_names")]
    pub agent_names: Vec<String>,
    /// Server-bound chat session id binding is wired
    /// (`state.chat_sessions.is_some()`). When false the browser
    /// falls back to a client-minted UUID for `X-Chat-Session-Id`
    /// (the server ignores it because no route reads it).
    #[serde(rename = "chat_sessions")]
    pub chat_sessions_enabled: bool,
    /// Server-side chat message store is wired
    /// (`state.chat_messages.is_some()`, plan 1791464974103).
    /// When false the A3 edit / regenerate + A1 export menu
    /// hide — the browser keeps using the localStorage copy as
    /// before.
    #[serde(rename = "chat_messages")]
    pub chat_messages_enabled: bool,
    /// Names of every LLM tool currently exposed (subset of
    /// `features.agent_names`). Used by the chat-completions
    /// payload builder on the JS side so it knows what tools to
    /// advertise in the OpenAI `tools` array.
    #[serde(rename = "tools")]
    pub tools: Vec<String>,
    /// The Shortcut OAuth flow ("Connect with Shortcut" button in
    /// the integrations UI) is wired — i.e. the `shortcut-api`
    /// cargo feature is on AND `[shortcut_oauth].enabled = true`
    /// AND a `client_id` is configured. When false the user falls
    /// back to the classic API-token field.
    #[serde(rename = "shortcut_oauth")]
    pub shortcut_oauth_enabled: bool,
    /// Always `false` (plan 1791998742957): this binary never embeds
    /// the voice pipeline — the browser must fetch a JWT from
    /// `GET /api/voice/token` and talk to the external
    /// `nagent-voice-service`. Kept in the response so the frontend
    /// has a single code path.
    #[serde(rename = "voice_embedded")]
    pub voice_embedded: bool,
    /// Per-user dev sandboxes are wired (`state.sandboxes.is_some()`,
    /// i.e. `[sandboxes].enabled = true` + auth DB, plan
    /// 1796759253278). The frontend shows the Sandboxes tab and the
    /// composer sandbox pill only when `true`.
    #[serde(rename = "sandboxes")]
    pub sandboxes_enabled: bool,
}

impl Features {
    /// Build a `Features` snapshot from the current `AppState`.
    /// Called on every `GET /api/features` request — the data is
    /// small and the call is cheap, so we don't cache.
    ///
    /// The `llm_models` field is `Some(_)` only when `llm_enabled`
    /// is `true`; we still have to *fetch* the upstream list to
    /// populate it, so `from_state` is async (and bound to a short
    /// upstream timeout — see
    /// [`crate::llm::proxy::UPSTREAM_MODELS_TIMEOUT`]). The fetch
    /// is skipped entirely when LLM is disabled.
    pub async fn from_state(state: &Arc<AppState>) -> Self {
        Self::from_state_as_user(state, None).await
    }

    /// `from_state` with the calling user, so the caller's own LLM
    /// providers join the `llm_model_groups` (plan 1796220971384).
    pub async fn from_state_as_user(
        state: &Arc<AppState>,
        user: Option<&crate::auth::session::AuthUser>,
    ) -> Self {
        let documents_enabled = state.documents.is_some();
        let llm_enabled = state.llm.is_some();
        let chat_enabled = state.config.chat.enabled;
        // Plan 1791998742957: the `/ws` and `/v1/audio/*` routes live
        // on the external voice service, but the UI must still show
        // the voice controls when `[voice.external]` is configured —
        // so `stt` / `tts` report the external service's presence.
        let voice_embedded = false;
        let stt_enabled = state.config.voice.external.is_some();
        let tts_enabled = state.config.voice.external.is_some();
        let chat_sessions_enabled = state.chat_sessions.is_some();
        let chat_messages_enabled = state.chat_messages.is_some();
        // Plan 1796759253278: sandboxes subsystem mounted?
        let sandboxes_enabled = state.sandboxes.is_some();

        // `llm_models` is populated only when the proxy is wired.
        // The fetch is bounded by `UPSTREAM_MODELS_TIMEOUT` so a
        // down / unreachable upstream does not delay page-load; on
        // any failure the list collapses to `[default_model]` and
        // the dropdown still has one usable entry.
        // The flat `llm_models` list is internal-only; when
        // `llm.enabled = false` the internal provider is off, so the
        // list stays empty (user providers appear in the groups).
        let llm_models = match state.llm.as_ref() {
            Some(llm_state) if llm_state.cfg.enabled => {
                crate::llm::proxy::fetch_upstream_model_list(&llm_state.client).await
            }
            _ => Vec::new(),
        };
        let llm_provider = state
            .llm
            .as_ref()
            .map(|llm_state| llm_state.cfg.provider.as_str().to_string());

        // Plan 1796220971384 phase 2: per-provider model groups —
        // `internal` first, then the caller's enabled user providers.
        // Each upstream fetch is bounded by `UPSTREAM_MODELS_TIMEOUT`
        // and best-effort: a down user provider degrades to its
        // `default_model` entry instead of failing the whole endpoint.
        let llm_model_groups = if let Some(llm_state) = state.llm.as_ref() {
            build_model_groups(state, llm_state, user).await
        } else {
            Vec::new()
        };

        // Agent registry: empty when the master `agents.enabled`
        // toggle is off OR when no individual agent cargo
        // features are compiled in.
        let (agents_enabled, agent_names, tools) = match state.agents.as_ref() {
            Some(registry) => {
                let summaries = registry.list();
                let names: Vec<String> = summaries.iter().map(|s| s.name.clone()).collect();
                let tool_names: Vec<String> = summaries
                    .iter()
                    .filter(|s| !s.description.is_empty())
                    .map(|s| s.name.clone())
                    .collect();
                (!names.is_empty(), names, tool_names)
            }
            None => (false, Vec::new(), Vec::new()),
        };

        #[cfg(feature = "shortcut-api")]
        let shortcut_oauth_enabled = state
            .auth
            .as_ref()
            .and_then(|a| a.shortcut_oauth.as_ref())
            .is_some();
        #[cfg(not(feature = "shortcut-api"))]
        let shortcut_oauth_enabled = false;

        Self {
            documents_enabled,
            llm_enabled,
            chat_enabled,
            llm_models,
            llm_model_groups,
            llm_provider,
            stt_enabled,
            tts_enabled,
            agents_enabled,
            agent_names,
            chat_sessions_enabled,
            chat_messages_enabled,
            tools,
            shortcut_oauth_enabled,
            voice_embedded,
            sandboxes_enabled,
        }
    }
}

/// `GET /api/features` — authenticated. Returns the current
/// `Features` snapshot. Cached by the browser for the lifetime
/// of the page (no auto-refresh) — operators who flip a feature
/// at runtime need a server restart (or the operator can call the
/// endpoint manually).
///
/// Takes the full `Arc<AppState>` on purpose: it intentionally
/// reads every optional sub-state to build the snapshot. This is
/// the only handler outside `http/` and `app.rs` that names
/// `AppState`.
pub async fn features_handler(
    State(state): State<Arc<AppState>>,
    auth_user: Option<axum::Extension<crate::auth::session::AuthUser>>,
) -> Json<Features> {
    Json(Features::from_state_as_user(&state, auth_user.as_ref().map(|axum::Extension(u)| u)).await)
}

/// Build the per-provider model groups (plan 1796220971384 phase 2).
/// `internal` first, then each of the caller's enabled user providers;
/// each group's models are filtered by the provider's `visible_models`
/// (display filter only) and carry `provider/model` full ids.
async fn build_model_groups(
    state: &Arc<AppState>,
    llm_state: &crate::state::LlmState,
    user: Option<&crate::auth::session::AuthUser>,
) -> Vec<ModelGroup> {
    use crate::llm::providers::INTERNAL_PROVIDER_ID;
    use crate::llm::resolve::filter_visible;

    let mut groups = Vec::new();
    let cfg = llm_state.client.cfg();
    // Runtime override (`llm_internal_override`): a disabled internal
    // provider is omitted from the list; its `visible_models` replaces
    // the boot-config display filter.
    let mut internal_visible = cfg.visible_models.clone();
    // `llm.enabled = false` removes the internal group entirely;
    // the per-user override can soft-disable it on top.
    let mut internal_enabled = cfg.enabled;
    if let Some(auth) = state.auth.as_ref() {
        let uid = user.map(|u| u.id).unwrap_or_else(uuid::Uuid::nil);
        if let Ok(Some(ov)) = auth.store.for_user(uid).llm_internal_override().get().await {
            internal_enabled = ov.enabled;
            internal_visible = ov.visible_models;
        }
    }
    if internal_enabled {
        let internal_models = crate::llm::proxy::fetch_upstream_model_list(&llm_state.client).await;
        let internal_models = filter_visible(internal_models, &internal_visible);
        groups.push(ModelGroup {
            provider: INTERNAL_PROVIDER_ID.to_string(),
            scope: "internal",
            label: format!("Internal ({})", cfg.provider.as_str()),
            kind: cfg.provider.as_str().to_string(),
            models: internal_models
                .into_iter()
                .map(|id| ModelEntry {
                    full_id: format!("{INTERNAL_PROVIDER_ID}/{id}"),
                    id,
                })
                .collect(),
        });
    }

    let (Some(auth), Some(user)) = (state.auth.as_ref(), user) else {
        return groups;
    };
    let rows = match auth.store.for_user(user.id).llm_providers().list().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "failed to list llm providers for features; internal only");
            return groups;
        }
    };
    for row in rows.into_iter().filter(|r| r.enabled) {
        let api_key = match auth.credentials_key.as_ref() {
            Some(key) => auth
                .store
                .for_user(user.id)
                .credentials()
                .fetch(&crate::llm::providers::vault_service(&row.name), "api_key")
                .await
                .ok()
                .flatten()
                .and_then(|cred| {
                    let sealed = crate::credentials::crypto::EncryptedSecret::from(&cred);
                    crate::credentials::crypto::decrypt(key.as_ref(), &sealed)
                        .ok()
                        .map(|s| secrecy::ExposeSecret::expose_secret(&s).to_string())
                }),
            None => None,
        };
        let auth = match row.kind.as_str() {
            "anthropic" => {
                let mut tmp = llm_state.client.cfg().clone();
                tmp.api_key = api_key.clone();
                crate::llm::anthropic::auth_headers(&tmp)
            }
            _ => crate::llm::client::bearer_header(api_key.as_deref())
                .into_iter()
                .collect::<Vec<_>>(),
        };
        let models = crate::llm::proxy::fetch_models_for(
            &llm_state.client.http,
            &row.base_url,
            &auth,
            &row.default_model,
        )
        .await;
        let models = filter_visible(models, &row.visible_models);
        let provider_name = row.name.clone();
        groups.push(ModelGroup {
            provider: provider_name.clone(),
            scope: "user",
            label: row.name,
            kind: row.kind,
            models: models
                .into_iter()
                .map(|id| ModelEntry {
                    full_id: format!("{provider_name}/{id}"),
                    id,
                })
                .collect(),
        });
    }
    groups
}

/// Build the `/api/features` router. Mounted under the protected
/// subtree so `RequireAuth` (when auth is enabled) gates it; on
/// the `auth.enabled = false` trust boundary the route is
/// publicly reachable (the response is not user-specific so this
/// is safe).
pub fn build_features_router(state: Arc<AppState>) -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/api/features", axum::routing::get(features_handler))
        .with_state(state)
}

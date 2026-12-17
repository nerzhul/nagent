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
//! "llm_reasoning": {           // Settings → LLM surface
//!   "default": "auto",         // [llm].reasoning_default
//!   "operator_entries": 0      // [llm].reasoning_models entry count
//! },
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
//! ## Voice split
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
    /// Reasoning capability hint: the
    /// levels the resolved provider honours for this model, or
    /// `None` when the model sits outside every known family — the
    /// composer selector then shows every level and no warn badge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningHint>,
    /// Discovered capabilities from the model's fresh upstream card
    /// (plan `1797532119304` §6/§7), or `None` when the upstream
    /// published no card fields for this model — the UI then falls
    /// back to the generic row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ModelCapabilitiesHint>,
}

/// The `capabilities` object of a [`ModelEntry`]: the raw facts the
/// upstream's own model card declares. The wire rules derive the
/// policies (temperature lock, reasoning levels) from these server-
/// side; the UI reads them to adapt the model row (display name,
/// reasoning chevron, preview badge, context window) in P6.
#[derive(Debug, Clone, Serialize)]
pub struct ModelCapabilitiesHint {
    /// Where the facts come from — `"discovered"` for now (a fresh
    /// `/v1/models` card); operator and built-in tiers would add
    /// their own spellings later.
    pub source: &'static str,
    /// Display name from the card (`name`), when published — the UI
    /// falls back to the id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_length: Option<u64>,
    pub function_calling: bool,
    pub vision: bool,
    /// « Preview » badge derivation (plan `1797532119304` §4.7):
    /// the card's `released_at` is younger than the recency window.
    pub preview: bool,
}

impl ModelCapabilitiesHint {
    /// Build the view from a discovered card, or `None` when the
    /// card carries no discovered field (bare-id listings and the
    /// lenient fallback card stay un-annotated). `now_unix` feeds
    /// the preview recency derivation.
    fn from_card(card: &crate::llm::capabilities::ModelCard, now_unix: u64) -> Option<Self> {
        let discovered = card.reasoning.is_some()
            || card.max_context_length.is_some()
            || card.function_calling
            || card.vision
            || card.name.is_some()
            || !card.aliases.is_empty()
            || card.released_at.is_some();
        discovered.then_some(Self {
            source: "discovered",
            name: card.name.clone(),
            reasoning: card.reasoning,
            max_context_length: card.max_context_length,
            function_calling: card.function_calling,
            vision: card.vision,
            preview: card.is_preview(now_unix),
        })
    }
}

/// Unix seconds now — feeds the preview recency derivation. `0` on a
/// clock before the epoch (cannot happen in practice) makes every
/// dated card look ancient rather than panicking.
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The `reasoning` object of a [`ModelEntry`]: the wire-spelled
/// reasoning levels (`low` / `medium` / `high`) the model honours.
/// An empty list means "known, no levels" — the selector then offers
/// only Off/Auto.
#[derive(Debug, Clone, Serialize)]
pub struct ReasoningHint {
    pub levels: Vec<String>,
}

/// Server-side reasoning posture shown in Settings → LLM (plan
/// `1797985400000` R1-e): the effective default level for requests
/// without a `reasoning` field, plus where the capability map comes
/// from (built-in families and how many operator entries extend
/// them).
#[derive(Debug, Clone, Serialize)]
pub struct LlmReasoningInfo {
    /// `[llm].reasoning_default` (`auto`, `off`, `low`, `medium`,
    /// `high`).
    pub default: String,
    /// Number of `[llm].reasoning_models` entries on top of the
    /// built-in families.
    pub operator_entries: usize,
}

/// One provider's slice of the model list.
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
    /// Models grouped by provider: the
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
    /// Server-side reasoning posture:
    /// effective default level + capability-map source, rendered in
    /// Settings → LLM. `None` when the LLM proxy is not wired.
    #[serde(rename = "llm_reasoning")]
    pub llm_reasoning: Option<LlmReasoningInfo>,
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
    /// (`state.chat_messages.is_some()`).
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
    #[serde(rename = "voice_embedded")]
    pub voice_embedded: bool,
    #[serde(rename = "sandboxes")]
    pub sandboxes_enabled: bool,
    /// Per-user skills subsystem is wired (`LlmState.skill_source`
    /// is `Some`, i.e. `[skills].enabled`, `LLM_ALLOW_USER_SKILLS`
    /// and an auth DB). The frontend hides the
    /// Settings → Skills tab when `false`.
    #[serde(rename = "skills")]
    pub skills_enabled: bool,
    /// Reminders + timers + activity center subsystem is wired
    /// (`AppState.reminders` is `Some`, i.e. `[reminders].enabled` +
    /// an auth DB). The frontend hides
    /// the activity drawer, the `/api/events` WebSocket client and the
    /// Settings → Notifications tab when `false`.
    #[serde(rename = "reminders")]
    pub reminders_enabled: bool,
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
    /// providers join the `llm_model_groups`.
    pub async fn from_state_as_user(
        state: &Arc<AppState>,
        user: Option<&crate::auth::session::AuthUser>,
    ) -> Self {
        let documents_enabled = state.documents.is_some();
        let llm_enabled = state.llm.is_some();
        let chat_enabled = state.config.chat.enabled;
        // the `/ws` and `/v1/audio/*` routes live
        // on the external voice service, but the UI must still show
        // the voice controls when `[voice.external]` is configured —
        // so `stt` / `tts` report the external service's presence.
        let voice_embedded = false;
        let stt_enabled = state.config.voice.external.is_some();
        let tts_enabled = state.config.voice.external.is_some();
        let chat_sessions_enabled = state.chat_sessions.is_some();
        let chat_messages_enabled = state.chat_messages.is_some();
        // sandboxes subsystem mounted?
        let sandboxes_enabled = state.sandboxes.is_some();
        // reminders subsystem mounted?
        let reminders_enabled = state.reminders.is_some();
        // skills source wired?
        let skills_enabled = state.llm.as_ref().is_some_and(|l| l.skill_source.is_some());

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
        // surface the server-side reasoning
        // default + capability-map source in Settings → LLM.
        let llm_reasoning = state.llm.as_ref().map(|llm_state| LlmReasoningInfo {
            default: llm_state.cfg.reasoning_default.as_str().to_string(),
            operator_entries: llm_state.cfg.reasoning_models.len(),
        });

        // per-provider model groups —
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
            llm_reasoning,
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
            skills_enabled,
            reminders_enabled,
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

/// Outbound auth headers for one provider's `/v1/models` probe:
/// Anthropic-key shape for `anthropic` rows, bearer otherwise.
fn provider_auth_headers(
    cfg: &crate::config::LlmConfig,
    kind: &str,
    api_key: Option<&str>,
) -> Vec<(axum::http::HeaderName, axum::http::HeaderValue)> {
    match kind {
        "anthropic" => {
            let mut tmp = cfg.clone();
            tmp.api_key = api_key.map(str::to_string);
            crate::llm::anthropic::auth_headers(&tmp)
        }
        _ => crate::llm::client::bearer_header(api_key)
            .into_iter()
            .collect(),
    }
}

/// Build the per-provider model groups.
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
        let internal_cards = crate::llm::proxy::fetch_upstream_model_cards(&llm_state.client).await;
        let internal_models = filter_visible(
            internal_cards.iter().map(|c| c.id.clone()).collect(),
            &internal_visible,
        );
        let families = crate::llm::provider::ReasoningFamilySet::for_provider(cfg.provider);
        let upstream_key = crate::llm::capabilities::upstream_key(&cfg.base_url);
        let now_unix = now_unix_secs();
        groups.push(ModelGroup {
            provider: INTERNAL_PROVIDER_ID.to_string(),
            scope: "internal",
            label: format!("Internal ({})", cfg.provider.as_str()),
            kind: cfg.provider.as_str().to_string(),
            models: internal_models
                .into_iter()
                .map(|id| {
                    let reasoning = crate::llm::provider::reasoning_capability_hint(
                        &id,
                        cfg,
                        families,
                        &upstream_key,
                    )
                    .map(|levels| ReasoningHint { levels });
                    let capabilities = internal_cards
                        .iter()
                        .find(|c| c.matches(&id))
                        .and_then(|c| ModelCapabilitiesHint::from_card(c, now_unix));
                    ModelEntry {
                        full_id: format!("{INTERNAL_PROVIDER_ID}/{id}"),
                        id,
                        reasoning,
                        capabilities,
                    }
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
        let auth = provider_auth_headers(cfg, &row.kind, api_key.as_deref());
        let cards = crate::llm::proxy::fetch_model_cards_for(
            &llm_state.client.http,
            &row.base_url,
            &auth,
            &row.default_model,
        )
        .await;
        let models = filter_visible(
            cards.iter().map(|c| c.id.clone()).collect(),
            &row.visible_models,
        );
        let provider_name = row.name.clone();
        // the capability map is global
        // (`[llm].reasoning_models`), but the family set follows the
        // user provider's kind — Anthropic models get the Claude
        // families, Mistral models the Mistral families, everything
        // else the OpenAI-compatible set. The discovered tier is
        // namespaced by the user provider's own upstream key.
        let families = crate::llm::provider::ReasoningFamilySet::for_kind(&row.kind);
        let upstream_key = crate::llm::capabilities::upstream_key(&row.base_url);
        let now_unix = now_unix_secs();
        groups.push(ModelGroup {
            provider: provider_name.clone(),
            scope: "user",
            label: row.name,
            kind: row.kind,
            models: models
                .into_iter()
                .map(|id| {
                    let reasoning = crate::llm::provider::reasoning_capability_hint(
                        &id,
                        cfg,
                        families,
                        &upstream_key,
                    )
                    .map(|levels| ReasoningHint { levels });
                    let capabilities = cards
                        .iter()
                        .find(|c| c.matches(&id))
                        .and_then(|c| ModelCapabilitiesHint::from_card(c, now_unix));
                    ModelEntry {
                        full_id: format!("{provider_name}/{id}"),
                        id,
                        reasoning,
                        capabilities,
                    }
                })
                .collect(),
        });
    }
    groups
}

/// Best-effort catalog of the `provider/model` full ids the caller
/// could pick, for server-side validation of the `task_spawn` `model`
/// argument. `None` when any upstream listing failed — the caller
/// then skips catalog validation rather than rejecting a valid model
/// because an upstream was unreachable. Unlike [`build_model_groups`]
/// this uses strict fetches and ignores the `visible_models` display
/// filter (display-only doctrine: hidden models stay callable).
pub async fn catalog_full_ids(
    state: &Arc<AppState>,
    user_id: Option<uuid::Uuid>,
) -> Option<Vec<String>> {
    use crate::llm::providers::INTERNAL_PROVIDER_ID;

    let llm_state = state.llm.as_ref()?;
    let cfg = llm_state.client.cfg();
    let mut out = Vec::new();

    // Internal provider, respecting the per-user runtime override.
    let mut internal_enabled = cfg.enabled;
    if let Some(auth) = state.auth.as_ref() {
        let uid = user_id.unwrap_or_else(uuid::Uuid::nil);
        if let Ok(Some(ov)) = auth.store.for_user(uid).llm_internal_override().get().await {
            internal_enabled = ov.enabled;
        }
    }
    if internal_enabled {
        let auth = llm_state
            .client
            .auth_header()
            .into_iter()
            .collect::<Vec<_>>();
        let cards = crate::llm::proxy::fetch_model_cards_for_strict(
            &llm_state.client.http,
            &cfg.base_url,
            &auth,
        )
        .await
        .ok()?;
        out.extend(
            cards
                .iter()
                .map(|c| format!("{INTERNAL_PROVIDER_ID}/{}", c.id)),
        );
    }

    let (Some(auth), Some(uid)) = (state.auth.as_ref(), user_id) else {
        return Some(out);
    };
    let rows = auth.store.for_user(uid).llm_providers().list().await.ok()?;
    for row in rows.into_iter().filter(|r| r.enabled) {
        let api_key = match auth.credentials_key.as_ref() {
            Some(key) => auth
                .store
                .for_user(uid)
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
        let auth_headers = provider_auth_headers(cfg, &row.kind, api_key.as_deref());
        let cards = crate::llm::proxy::fetch_model_cards_for_strict(
            &llm_state.client.http,
            &row.base_url,
            &auth_headers,
        )
        .await
        .ok()?;
        out.extend(cards.iter().map(|c| format!("{}/{}", row.name, c.id)));
    }
    Some(out)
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

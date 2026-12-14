//! Integration-test builder for [`crate::AppState`].
//!
//! Single builder replaces hand-built `AppState { ... }` literals
//! across `crates/nagent-server/tests/*.rs`. New fields on any
//! sub-state are picked up automatically; tests that need to set
//! them explicitly go through the [`AppStateBuilder`] setters.
//!
//! ## Usage
//!
//! ```ignore
//! use nagent_server::testing::app_state;
//!
//! let state = app_state().build();
//! let state = app_state().with_llm(LlmClient::new(...)?).build();
//! ```
//!
//! The default builder produces an `AppState` suitable for tests
//! that exercise the routing / feature-discovery / static-assets
//! paths:
//!
//! - default `Config` (`default_test_config()`, with a dummy
//!   `[voice.external]` so feature handlers see voice as configured);
//! - no auth (`auth = None`);
//! - no LLM, agents, documents, chat sessions;
//! - permissive per-IP rate limiter (the policy default).
//!
//! Tests that need to enable a subsystem call the matching
//! `with_*` setter before `.build()`.
//!
//! ## Feature gate
//!
//! The module is only compiled when the `test-util` cargo feature
//! is on. In the default build (`cargo build` without
//! `--features test-util`) the module is absent so production
//! binaries do not pay the cost of the helper imports. The
//! feature is added to the dev profile through `cargo test` (and
//! through every integration test that depends on it).

use std::sync::Arc;
use std::time::Duration;

use crate::agents::AgentRegistry;
use crate::auth::login_rate_limit::LoginRateLimiter;
use crate::config::{
    AgentConfig, AllowedOriginsConfig, AuthConfig, Config, DocumentsConfig, LimitsConfig,
    LlmAuthMode, LlmConfig, LlmProvider, RateLimitConfig, TrustedProxiesConfig, VoiceConfig,
    VoiceExternalConfig,
};
use crate::credentials::{CredentialResolver, CredentialsKey};
use crate::llm::LlmClient;
use crate::rate_limit::{RateLimitPolicy, RateLimiter};
use crate::state::{AppState, AuthState, ChatSessionsState, DocumentsState, LlmState};
use nagent_agents::ServiceRegistry;
use nagent_agents::agents::SkillSource;

/// Builder for an integration-test [`AppState`].
///
/// Construction is intentionally cheap — the builder holds an
/// `Arc<Config>` (cheap to clone) and a few `Option`s for the
/// subsystems that need to be opted in.
///
/// All fields are `pub` so the existing tests that need to
/// poke at the inner `Config` (e.g. `auth_gating.rs`) can keep
/// doing so without going through a setter.
pub struct AppStateBuilder {
    /// Configuration to share with the `AppState`. Mutated by
    /// the `with_*` setters that need to flip a runtime flag
    /// (e.g. `with_auth_enabled`).
    pub config: Arc<Config>,
    /// Pre-built `LlmClient`. `None` by default; set via
    /// [`Self::with_llm`].
    pub llm: Option<LlmClient>,
    /// Pre-built `AgentRegistry`. `None` by default; set via
    /// [`Self::with_agents`].
    pub agents: Option<AgentRegistry>,
    /// Pre-built `AuthStore` (sqlite / postgres). `None` by
    /// default; set via [`Self::with_auth`].
    pub auth_store: Option<nagent_db::Db>,
    /// OIDC sub-state to attach to `state.auth.oidc`. `None` by
    /// default; tests that exercise OIDC routes build their own.
    pub auth_oidc: Option<crate::auth::OidcState>,
    /// Passkey sub-state to attach to `state.auth.passkey`.
    /// `None` by default; tests that exercise passkey routes
    /// build their own.
    pub auth_passkey: Option<crate::auth::PasskeyState>,
    /// Per-user credential resolver to attach to
    /// `state.auth.credential_resolver`. `None` by default.
    pub credential_resolver: Option<Arc<CredentialResolver>>,
    /// Per-user credential encryption key. `None` by default;
    /// when set together with `credential_resolver`, the
    /// resulting `AuthState` is consistent.
    pub credentials_key: Option<Arc<CredentialsKey>>,
    /// Per-user integrations registry. Defaults to
    /// `ServiceRegistry::empty()`.
    pub services: Option<Arc<ServiceRegistry>>,
    /// Document store. `None` by default; set via
    /// [`Self::with_documents`].
    pub documents: Option<crate::documents::DocumentStore>,
    /// Chat session binding handle. `None` by default.
    pub chat_sessions: Option<crate::chat::sessions::ChatSessions>,
    /// Custom LLM rate limiter policy (per-minute cap). Defaults
    /// to the config default. Tests that exercise the rate
    /// limiter override via [`Self::with_llm_rate_per_min`].
    pub llm_rate_per_min: Option<u32>,
    /// MCP sub-state. `None` by default; set via
    /// [`Self::with_mcp`] (feature `mcp-agent`).
    #[cfg(feature = "mcp-agent")]
    pub mcp: Option<crate::mcp::McpState>,
    /// Per-user skills source for `LlmState.skill_source`. `None`
    /// by default; set via [`Self::with_skill_source`].
    pub skill_source: Option<Arc<dyn SkillSource>>,
}

impl std::fmt::Debug for AppStateBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppStateBuilder")
            .field("config", &self.config)
            .field("llm", &self.llm.as_ref().map(|_| "<LlmClient>"))
            .field("agents", &self.agents.as_ref().map(|_| "<AgentRegistry>"))
            .field(
                "auth_store",
                &self.auth_store.as_ref().map(|_| "<AuthStore>"),
            )
            .field("auth_oidc", &self.auth_oidc.as_ref().map(|_| "<OidcState>"))
            .field(
                "auth_passkey",
                &self.auth_passkey.as_ref().map(|_| "<PasskeyState>"),
            )
            .field(
                "credential_resolver",
                &self.credential_resolver.as_ref().map(|_| "<resolver>"),
            )
            .field(
                "credentials_key",
                &self.credentials_key.as_ref().map(|_| "<key>"),
            )
            .field("services", &self.services)
            .field(
                "documents",
                &self.documents.as_ref().map(|_| "<DocumentStore>"),
            )
            .field(
                "chat_sessions",
                &self.chat_sessions.as_ref().map(|_| "<ChatSessions>"),
            )
            .field("llm_rate_per_min", &self.llm_rate_per_min)
            .finish()
    }
}

impl AppStateBuilder {
    /// Default config: default rate limits, auth/credentials/documents
    /// off. Suitable for any test that exercises the router shape, the
    /// static frontend, the feature-discovery endpoint, or the voice
    /// token endpoint.
    pub fn new() -> Self {
        Self {
            config: Arc::new(default_test_config()),
            llm: None,
            agents: None,
            auth_store: None,
            auth_oidc: None,
            auth_passkey: None,
            credential_resolver: None,
            credentials_key: None,
            services: None,
            documents: None,
            chat_sessions: None,
            llm_rate_per_min: None,
            #[cfg(feature = "mcp-agent")]
            mcp: None,
            skill_source: None,
        }
    }

    /// Wire the per-user skills source onto `LlmState.skill_source`
    /// (plan 1796053196518 phase 2). Tests for the proxy skills
    /// block and the `load_skill` / `save_skill` agents attach a
    /// DB-backed (or stub) source here.
    pub fn with_skill_source(mut self, source: Arc<dyn SkillSource>) -> Self {
        self.skill_source = Some(source);
        self
    }

    /// Wire the MCP subsystem (`AppState.mcp`). Tests for the
    /// `/v1/mcp/servers*` routes build an `McpState` and attach it
    /// here.
    #[cfg(feature = "mcp-agent")]
    pub fn with_mcp(mut self, mcp: crate::mcp::McpState) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// Convenience: identical to [`Self::new`] — kept for the
    /// historical call sites that reach for it. The default
    /// config is already tuned for integration tests.
    pub fn for_tests() -> Self {
        Self::new()
    }

    pub fn with_llm(mut self, client: LlmClient) -> Self {
        self.llm = Some(client);
        self
    }

    pub fn with_agents(mut self, registry: AgentRegistry) -> Self {
        self.agents = Some(registry);
        self
    }

    /// Wire an auth store. OIDC/passkey sub-states are attached
    /// separately via [`Self::with_oidc`] / [`Self::with_passkey`].
    pub fn with_auth(mut self, store: nagent_db::Db) -> Self {
        self.auth_store = Some(store);
        self
    }

    pub fn with_oidc(mut self, oidc: crate::auth::OidcState) -> Self {
        self.auth_oidc = Some(oidc);
        self
    }

    pub fn with_passkey(mut self, passkey: crate::auth::PasskeyState) -> Self {
        self.auth_passkey = Some(passkey);
        self
    }

    pub fn with_credential_resolver(
        mut self,
        resolver: Arc<CredentialResolver>,
        key: Arc<CredentialsKey>,
    ) -> Self {
        self.credential_resolver = Some(resolver);
        self.credentials_key = Some(key);
        self
    }

    pub fn with_services(mut self, services: Arc<ServiceRegistry>) -> Self {
        self.services = Some(services);
        self
    }

    pub fn with_documents(mut self, store: crate::documents::DocumentStore) -> Self {
        self.documents = Some(store);
        self
    }

    pub fn with_chat_sessions(mut self, sessions: crate::chat::sessions::ChatSessions) -> Self {
        self.chat_sessions = Some(sessions);
        self
    }

    pub fn with_llm_rate_per_min(mut self, per_min: u32) -> Self {
        self.llm_rate_per_min = Some(per_min);
        self
    }

    pub fn build(self) -> Arc<AppState> {
        let llm_rate = self
            .llm_rate_per_min
            .unwrap_or_else(|| self.config.rate_limit.llm_per_min);
        let llm_limiter = RateLimiter::new(RateLimitPolicy::llm(llm_rate));

        let llm = self.llm.map(|client| LlmState {
            client,
            rate_limiter: llm_limiter.clone(),
            cfg: self.config.llm.clone(),
            memory_source: None,
            project_memory_source: None,
            skill_source: self.skill_source,
            tools_router: None,
            tool_debug_log: None,
            compact_requests: Default::default(),
        });

        let auth = self.auth_store.clone().map(|store| {
            let hash_concurrency = self.config.auth.password.hash_concurrency.max(1);
            AuthState {
                store,
                cfg: Arc::new(self.config.auth.clone()),
                oidc: self.auth_oidc,
                passkey: self.auth_passkey,
                #[cfg(feature = "x-agent")]
                x: None,
                #[cfg(feature = "shortcut-api")]
                shortcut_oauth: None,
                login_rate_limiter: LoginRateLimiter::new(),
                services: self
                    .services
                    .unwrap_or_else(|| ServiceRegistry::empty().into_arc()),
                credential_resolver: self.credential_resolver,
                credentials_key: self.credentials_key.clone(),
                password_semaphore: Arc::new(tokio::sync::Semaphore::new(hash_concurrency)),
            }
        });

        let documents = self.documents.map(|store| DocumentsState { store });
        // Plan 1797899000000 W1 phase 1: the sandboxes handle is
        // built before the chat-session state so the session-delete
        // cascade can reach it (mirrors `app.rs`).
        let sandboxes = self.auth_store.clone().and_then(|store| {
            crate::sandboxes::build_sandboxes_state(
                &self.config.sandboxes,
                store,
                self.credentials_key.clone(),
                &self.config.agents.github,
            )
        });
        let chat_sessions = self
            .chat_sessions
            .clone()
            .map(|sessions| ChatSessionsState {
                sessions,
                sandboxes: sandboxes.clone(),
            });
        // Plan 1791464974103: the chat-messages handle is paired
        // with the chat-sessions handle (so the per-row routes
        // can re-verify the `(user, session)` binding). The test
        // builder pairs the two when both are present; tests
        // that only set `chat_sessions` end up with `None` and
        // the messages routes are simply not mounted.
        let chat_messages = match (self.chat_sessions.clone(), self.auth_store.clone()) {
            (Some(sessions), Some(store)) => Some(crate::state::ChatMessagesState {
                messages: crate::chat::messages::ChatMessages::new(
                    store.admin().chat_messages,
                    sessions,
                ),
                tool_events: store.admin().chat_tool_events,
            }),
            _ => None,
        };

        let blueprints = crate::blueprints::build_blueprints_state(
            &self.config.blueprints,
            llm.as_ref(),
            auth.as_ref(),
            &self.config,
            self.credentials_key.clone(),
            self.agents.clone(),
        );

        Arc::new(AppState {
            llm,
            agents: self.agents,
            auth,
            documents,
            chat_sessions,
            chat_messages,
            permission_store: crate::llm::permission::PermissionStore::new(),
            discovered_tools: crate::llm::discovered_tools::DiscoveredTools::new(),
            scheduler: self.auth_store.clone().and_then(|store| {
                crate::scheduler::build_scheduler_state(
                    &self.config.scheduler,
                    blueprints.clone(),
                    store,
                )
            }),
            webhooks: self.auth_store.clone().and_then(|store| {
                crate::webhooks::build_webhooks_state(
                    &self.config.webhooks,
                    store,
                    &self.config.rate_limit,
                )
            }),
            blueprints,
            sandboxes,
            config: self.config,
            #[cfg(feature = "mcp-agent")]
            mcp: self.mcp,
        })
    }
}

impl Default for AppStateBuilder {
    fn default() -> Self {
        Self::new()
    }
}

pub fn app_state() -> AppStateBuilder {
    AppStateBuilder::for_tests()
}

/// `Config` shape used by every integration test that does not
/// care about any specific subsystem:
/// - `bind_addr = 127.0.0.1:0` (ephemeral port for tests that
///   actually bind),
/// - a dummy `[voice.external]` (the voice pipeline lives in the
///   external service; tests that exercise `/api/voice/token` need
///   the section present),
/// - `allowed_origins` populated with both `127.0.0.1` and
///   `localhost` for every realistic port (plan S-2 — the Origin /
///   Host guard would otherwise reject the test harness's request
///   because the ephemeral port does not equal `8080`).
/// - everything else defaulted.
fn default_test_config() -> Config {
    // The integration tests bind `127.0.0.1:0` so the kernel picks
    // an ephemeral port we cannot predict. Rather than threading
    // the resolved port through every helper, the test config
    // whitelists a small set of dev defaults. The Origin guard's
    // Host check matches on the host part of these URLs (with or
    // without the port) so any ephemeral port passes.
    let allowed_origins = AllowedOriginsConfig {
        origins: vec![
            "http://127.0.0.1:0".into(),
            "http://127.0.0.1:8080".into(),
            "http://localhost:8080".into(),
            "http://localhost:0".into(),
        ],
    };
    Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        limits: LimitsConfig::default(),
        rate_limit: RateLimitConfig::default(),
        trusted_proxies: TrustedProxiesConfig::default(),
        llm: LlmConfig {
            enabled: false,
            base_url: "http://localhost:11434".into(),
            default_model: "llama3.1".into(),
            visible_models: "\"all\"".into(),
            api_key: None,
            inbound_auth_key: None,
            auth_mode: LlmAuthMode::default(),
            request_timeout: Duration::from_secs(120),
            cors_allow_origins: vec![],
            system_prompt: None,
            allow_user_location: true,
            allow_user_timezone: true,
            allow_user_reply_language: true,
            allow_user_memory: true,
            allow_user_shortcut_language: true,
            allow_user_skills: true,
            allow_permanent_tool_permissions: true,
            llm_max_tool_rounds: 4,
            llm_max_auto_continues: 0,
            ollama_num_predict: None,
            ollama_num_ctx: None,
            provider: LlmProvider::Ollama,
            max_tokens: None,
            tool_debug_log_path: None,
            tool_debug_max_field_bytes: 4096,
            context_usage_in_ui: true,
            auto_compact: true,
            auto_compact_threshold_pct: 70,
            compact_summary_max_tokens: 2048,
            model_context_lengths: std::collections::BTreeMap::new(),
            context_keep_last_messages: 8,
            max_context_retries: 2,
            max_compactions_per_turn: 3,
            tool_prompt_summarize: true,
            tool_prompt_max_chars: 8000,
            context_warn_pct: 80,

            reasoning_models: Vec::new(),
            reasoning_default: crate::config::ReasoningDefaultLevel::default(),
        },
        chat: crate::config::ChatConfig::default(),
        agents: AgentConfig::default(),
        auth: AuthConfig::default(),
        documents: DocumentsConfig::default(),
        blueprints: crate::config::BlueprintsConfig::default(),
        scheduler: crate::config::SchedulerConfig::default(),
        webhooks: crate::config::WebhooksConfig::default(),
        allowed_origins,
        x_oauth: crate::config::XOAuthConfig::default(),
        shortcut_oauth: crate::config::ShortcutOAuthConfig::default(),
        voice: VoiceConfig {
            external: Some(VoiceExternalConfig {
                url: "http://127.0.0.1:8081".into(),
                ws_url: "ws://127.0.0.1:8081/ws".into(),
                http_url: "http://127.0.0.1:8081".into(),
                shared_secret: "t".repeat(64),
                token_audience: "nagent-voice".into(),
                token_ttl_seconds: 3_600,
                issuer: "nagent-server".into(),
            }),
        },
        sandboxes: crate::config::SandboxesConfig::default(),
    }
}

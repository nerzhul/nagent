//! `state/` — per-subsystem application state.
//!
//! `AppState` groups its fields into sub-states (`LlmState`,
//! `AuthState`, `DocumentsState`, `ChatSessionsState`) and exposes an
//! axum [`FromRef<Arc<AppState>>`] impl for each one. No handler outside
//! `http/` and `app.rs` names `AppState` — each handler extracts only
//! the sub-state it reads.
//!
//! `AuthState` carries the narrowed [`AuthConfig`] it needs
//! (cookie / session / password / passkey knobs) instead of the
//! whole resolved `Config`. The shared [`AppState`] still owns
//! the full `Arc<Config>` for the `http/` composition root and
//! the per-IP rate-limit resolver, both of which legitimately
//! span subsystems.
//!
//! ## Composition
//!
//! ```text
//! AppState
//! ├── llm:          Option<LlmState>
//! ├── agents:       Option<AgentRegistry>
//! ├── auth:         Option<AuthState>
//! ├── documents:    Option<DocumentsState>
//! ├── chat_sessions:Option<ChatSessionsState>
//! └── config:       Arc<Config>
//! ```
//!
//! There is no STT/TTS sub-state: the voice pipeline (STT WebSocket +
//! Piper TTS) runs only in the standalone `nagent-voice-service` binary
//! — this crate never compiles it.

use std::sync::Arc;

use axum::extract::FromRef;
use tokio::sync::Semaphore;

use crate::auth::login_rate_limit::LoginRateLimiter;
use crate::auth::{OidcState, PasskeyState};
use crate::config::{AuthConfig, Config, LlmConfig};
use crate::credentials::{CredentialResolver, CredentialsKey};
use crate::llm::discovered_tools::DiscoveredTools;
use crate::llm::permission::PermissionStore;
use crate::rate_limit::RateLimiter;
use crate::{agents, llm};
use nagent_agents::ServiceRegistry;
use nagent_agents::ToolsRouter;

#[cfg(feature = "shortcut-api")]
use crate::oauth::shortcut::ShortcutOAuthState;
#[cfg(feature = "x-agent")]
use crate::oauth::x::XOAuthState;

/// LLM proxy sub-state. `Some` when `LLM_ENABLED=true`.
#[derive(Clone)]
pub struct LlmState {
    pub client: llm::LlmClient,
    pub rate_limiter: RateLimiter,
    /// Owning clone of the [`LlmConfig`] the proxy was wired
    /// from. Carrying the config on the state (rather than just
    /// `Arc<Config>`) keeps the proxy's signature narrow: the
    /// per-tool-loop knobs (`llm_max_tool_rounds`,
    /// `llm_max_auto_continues`) and the Ollama-native
    /// generation + context knobs (`ollama_num_predict`,
    /// `ollama_num_ctx`) live on the LLM subtree, not on
    /// `AgentConfig`, and the proxy needs both the runtime state
    /// (client + rate limiter) and the config (knobs).
    pub cfg: LlmConfig,
    /// Per-user encrypted long-term memory source (plan
    /// 1791267136806, §2.2). `None` when the operator killed the
    /// subsystem (`LLM_ALLOW_USER_MEMORY=false` / no
    /// `[auth.credentials].key`). The proxy threads a per-request
    /// `Arc<dyn MemorySource>` into every chat-session
    /// `UserContext` so the four `memory_*` agents can run.
    pub memory_source: Option<Arc<dyn nagent_agents::agents::MemorySource>>,
    /// Per-project learned-memory source.
    /// `None` when the operator killed the subsystem
    /// (`LLM_ALLOW_USER_MEMORY=false` / no `[auth.credentials].key`).
    /// The proxy resolves the attached sandbox's `project_key` and
    /// threads this source + the key into every chat-session
    /// `UserContext` so the `project_memory_*` / `project_recall`
    /// agents can run and the `<project_memory>` block can be
    /// injected.
    pub project_memory_source: Option<Arc<dyn nagent_agents::agents::ProjectMemorySource>>,
    /// PM2 session-digest writer port (plan 1797586592010 §5.1).
    /// `None` under the same kill-switch gating as
    /// `project_memory_source` — the compaction funnels then skip the
    /// automatic digest (fail-open, the turn is never failed by a
    /// digest write). The tool loop threads it into the compaction
    /// hook context.
    pub session_digest_writer: Option<Arc<dyn crate::session_digests::SessionDigestWriter>>,
    /// Per-user skills source. `None`
    /// when the subsystem is killed (`SKILLS_ENABLED=false` /
    /// `LLM_ALLOW_USER_SKILLS=false` / no auth DB). The proxy reads it
    /// for the per-round skills block; the tool loop threads it into
    /// every chat-session `UserContext` for `load_skill` /
    /// `save_skill`.
    pub skill_source: Option<Arc<dyn nagent_agents::agents::SkillSource>>,
    /// the document read source the
    /// `@doc:<id>` mention resolver reads through. `None` when the
    /// documents subsystem is off or the auth DB is unreachable — the
    /// resolver then surfaces an error note instead of failing the
    /// turn. Same `StoreDocumentSource` the `read_document` agent
    /// uses (ownership enforced by the `(user, session)`-scoped
    /// store).
    pub document_source: Option<Arc<dyn nagent_agents::agents::DocumentSource>>,
    /// Persistent reminder store. `None`
    /// when `[reminders].enabled = false` or no auth DB. The tool loop
    /// threads it into every chat-session `UserContext` so the
    /// `reminder_*` agents can run.
    pub reminder_source: Option<Arc<dyn nagent_agents::agents::ReminderSource>>,
    /// In-memory timer store. `None` in
    /// the same cases as `reminder_source` — the `timer_*` agents fail
    /// closed.
    pub timer_source: Option<Arc<dyn nagent_agents::agents::TimerSource>>,
    /// Process-shared in-memory per-session todo store (consolidated
    /// plan P1-8). The `todo_write` agent holds
    /// the same `Arc` (constructor-injected by `build_registry`); the
    /// tool loop reads it for the post-compaction re-injection.
    /// `Some` in every wired build — the type is ungated so a slim
    /// build (no `todo-write-agent`) still carries the (empty) store.
    pub todo_store: Option<Arc<nagent_agents::agents::todo_store::TodoStore>>,
    /// the in-process BM25 router the proxy
    /// uses to pre-select tools per round. Built once at boot
    /// from the same `AgentRegistry` the rest of the server
    /// sees; cloned cheaply into the per-round tool builder.
    pub tools_router: Option<Arc<ToolsRouter>>,
    /// optional JSONL tool-call debug log.
    /// `Some` when `[llm].tool_debug_log_path` /
    /// `LLM_TOOL_DEBUG_LOG_PATH` is set (built once at boot in
    /// `app::build_app`); the proxy hands a clone to every tool loop
    /// so each chat request appends its own events.
    pub tool_debug_log: Option<Arc<crate::llm::debug_log::ToolDebugLog>>,
    /// Session ids for which the next chat turn must compact its
    /// history once, regardless of the `auto_compact_threshold_pct`
    /// ratio. Filled by `POST /v1/chat/session/{sid}/compact` (the
    /// context pill's one-click action at `context_warn_pct`) and
    /// drained by the tool loop's proactive-compaction check.
    pub compact_requests: CompactRequests,
}

/// Shared set of session ids flagged for a one-shot history
/// compaction on their next chat turn (see [`LlmState::compact_requests`]).
pub type CompactRequests = std::sync::Arc<std::sync::Mutex<std::collections::HashSet<uuid::Uuid>>>;

impl std::fmt::Debug for LlmState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmState")
            .field("client", &"<LlmClient>")
            .field("rate_limiter", &self.rate_limiter)
            .field(
                "memory_source",
                &self.memory_source.as_ref().map(|_| "<memory source>"),
            )
            .field(
                "project_memory_source",
                &self
                    .project_memory_source
                    .as_ref()
                    .map(|_| "<project memory source>"),
            )
            .field(
                "session_digest_writer",
                &self
                    .session_digest_writer
                    .as_ref()
                    .map(|_| "<session digest writer>"),
            )
            .field(
                "skill_source",
                &self.skill_source.as_ref().map(|_| "<skill source>"),
            )
            .field(
                "document_source",
                &self.document_source.as_ref().map(|_| "<document source>"),
            )
            .field(
                "reminder_source",
                &self.reminder_source.as_ref().map(|_| "<reminder source>"),
            )
            .field(
                "timer_source",
                &self.timer_source.as_ref().map(|_| "<timer source>"),
            )
            .field(
                "todo_store",
                &self.todo_store.as_ref().map(|_| "<todo store>"),
            )
            .finish()
    }
}

/// Auth subsystem sub-state. `Some` when `auth.enabled = true`
/// AND `auto_bootstrap` produced a `nagent_db::Db` connection.
///
/// `cfg` is `Arc<AuthConfig>` (not the whole `Config`) so the
/// auth subtree cannot reach into unrelated sections (LLM,
/// agents, documents, …).
#[derive(Clone)]
pub struct AuthState {
    pub store: nagent_db::Db,
    pub cfg: Arc<AuthConfig>,
    pub oidc: Option<OidcState>,
    pub passkey: Option<PasskeyState>,
    #[cfg(feature = "x-agent")]
    pub x: Option<Arc<XOAuthState>>,
    #[cfg(feature = "shortcut-api")]
    pub shortcut_oauth: Option<Arc<ShortcutOAuthState>>,
    pub login_rate_limiter: LoginRateLimiter,
    pub services: Arc<ServiceRegistry>,
    pub credential_resolver: Option<Arc<CredentialResolver>>,
    pub credentials_key: Option<Arc<CredentialsKey>>,
    pub totp_challenges: Arc<crate::auth::totp::TotpChallenges>,
    /// Semaphore gating concurrent argon2 hash/verify calls on
    /// the blocking pool (plan R1a). Sized by
    /// `cfg.password.hash_concurrency` at boot; clone once and
    /// pass to the password helpers via `Arc::clone`.
    pub password_semaphore: Arc<Semaphore>,
}

impl std::fmt::Debug for AuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthState")
            .field("store", &self.store)
            .field("cfg", &self.cfg)
            .field("oidc", &self.oidc.as_ref().map(|_| "<OidcState>"))
            .field("passkey", &self.passkey.as_ref().map(|_| "<PasskeyState>"))
            .field(
                "x",
                #[cfg(feature = "x-agent")]
                &self.x.as_ref().map(|_| "<XOAuthState>"),
                #[cfg(not(feature = "x-agent"))]
                &"<x-agent off>",
            )
            .field(
                "shortcut_oauth",
                #[cfg(feature = "shortcut-api")]
                &self.shortcut_oauth.as_ref().map(|_| "<ShortcutOAuthState>"),
                #[cfg(not(feature = "shortcut-api"))]
                &"<shortcut-api off>",
            )
            .field("login_rate_limiter", &self.login_rate_limiter)
            .field("services", &self.services)
            .field(
                "credential_resolver",
                &self.credential_resolver.as_ref().map(|_| "<resolver>"),
            )
            .field(
                "credentials_key",
                &self.credentials_key.as_ref().map(|_| "<key>"),
            )
            .field("totp_challenges", &"<totp challenges>")
            .finish()
    }
}

impl AuthState {
    /// Build the minimum viable auth state from a store and a
    /// config. `oidc`/`passkey`/credentials are off — the
    /// `app::build_app` boot path adds them when the operator
    /// opts in. Used by tests that only care about the
    /// middleware/auth-store interaction.
    pub fn new(store: nagent_db::Db, cfg: Arc<Config>) -> Self {
        let hash_concurrency = cfg.auth.password.hash_concurrency.max(1);
        Self {
            store,
            cfg: Arc::new(cfg.auth.clone()),
            oidc: None,
            passkey: None,
            #[cfg(feature = "x-agent")]
            x: None,
            #[cfg(feature = "shortcut-api")]
            shortcut_oauth: None,
            login_rate_limiter: LoginRateLimiter::new(),
            services: ServiceRegistry::empty().into_arc(),
            credential_resolver: None,
            credentials_key: None,
            totp_challenges: Arc::new(crate::auth::totp::TotpChallenges::new()),
            password_semaphore: Arc::new(Semaphore::new(hash_concurrency)),
        }
    }

    /// Helper for the credentials routes: clone the encryption
    /// key. Panics if the resolver is `Some` but the key is
    /// missing (a programmer error in `app::build_app`).
    pub fn credential_encryption_key(&self) -> Arc<CredentialsKey> {
        self.credentials_key
            .clone()
            .expect("credentials_key must match credential_resolver")
    }
}

/// Documents subsystem state. `Some` when
/// `[documents].enabled = true` AND the auth DB is reachable
/// (so the `uploaded_documents` table exists).
#[derive(Clone, Debug)]
pub struct DocumentsState {
    pub store: crate::documents::DocumentStore,
}

/// Server-bound chat-session id binding sub-state (SEV 2 fix).
/// `Some` when `auth.enabled = true`.
#[derive(Clone, Debug)]
pub struct ChatSessionsState {
    pub sessions: crate::chat::sessions::ChatSessions,
    /// Sandboxes subsystem handle:
    /// `None` when `[sandboxes].enabled = false` — the session-delete
    /// cascade then skips the chat-worktree cleanup (there is none to
    /// clean).
    pub sandboxes: Option<crate::sandboxes::SandboxesState>,
    /// In-memory session-scoped LLM stores (pending approvals +
    /// per-session tool overrides, and the discovered-tool sets).
    /// The session-delete cascade clears both so a deleted session
    /// leaves no entry behind (P2-5 dead-code follow-through: these
    /// handles are the production consumer of the two
    /// `clear_session` methods). Shared with `AppState` — same
    /// instance, cloned handle.
    pub permission_store: PermissionStore,
    pub discovered_tools: DiscoveredTools,
    /// PM2 session-digest service (plan 1797586592010 §5.1): the
    /// archive ensure-digest hook and the manual
    /// `POST /v1/chat/session/{sid}/digest` route. `None` when the
    /// subsystem is killed (`LLM_ALLOW_USER_MEMORY=false`) or there is
    /// no credentials key / DB — the routes then degrade per the plan
    /// (archive skips the digest, the manual route answers 503).
    pub session_digests: Option<Arc<crate::session_digests::SessionDigestService>>,
}

/// Per-session chat message store sub-state (plan
/// 1791464974103). `Some` when `auth.enabled = true` — the
/// table lives in the auth DB and the routes only mount when
/// the binding is reachable.
#[derive(Clone, Debug)]
pub struct ChatMessagesState {
    pub messages: crate::chat::messages::ChatMessages,
    /// Per-session tool-call trace: the full
    /// payloads streamed to the UI, persisted so a reload can
    /// re-render them. The LLM never receives `content_full`.
    pub tool_events: nagent_db::chat_tool_events::ChatToolEvents,
    /// Persisted compaction summaries: one active row per session — the latest
    /// summary + the `chat_messages.ordinal` it covers. The LLM-proxy
    /// rebuild starts from the summary when a row exists; the UI keeps
    /// reading the full `chat_messages` history.
    pub compactions: nagent_db::chat_compactions::ChatCompactions,
    /// Per-turn ordered block timeline (chat turn timeline UI, phase
    /// 4): `reasoning` / `text` / `tool` blocks per
    /// assistant message, so a reload renders the inter-tool narration
    /// exactly as the live stream showed it.
    pub blocks: nagent_db::chat_message_blocks::ChatMessageBlocks,
    /// In-memory per-session `todo_write` checklist (consolidated
    /// plan P1-8, phase 4): `GET /v1/chat/session/{sid}/todos` reads
    /// it for the chat todo strip and the inline checklist cards.
    pub todo_store: Option<Arc<nagent_agents::agents::todo_store::TodoStore>>,
    /// Chat-sessions handle (S4): the cross-session message search
    /// joins session titles onto its matches through it.
    pub sessions: crate::chat::sessions::ChatSessions,
}

/// Top-level shared application state injected into every axum
/// handler.
///
/// Built once per process by [`crate::app::build_app`] and
/// shared via `Arc<AppState>`. Every optional subsystem is
/// `None` when the corresponding runtime feature is off; the
/// `http::build_router` composition root reads those flags to
/// decide which routes to mount.
#[derive(Clone)]
pub struct AppState {
    pub llm: Option<LlmState>,
    pub agents: Option<agents::AgentRegistry>,
    pub auth: Option<AuthState>,
    pub documents: Option<DocumentsState>,
    pub chat_sessions: Option<ChatSessionsState>,
    pub chat_messages: Option<ChatMessagesState>,
    /// Per-session pending approvals and session-wide tool overrides.
    /// Always present; consulted by the tool loop's confirmation
    /// short-circuit and the chat-completion intercept path.
    /// MCP remote-server subsystem state.
    /// `None` when the `mcp-agent` cargo feature is off.
    #[cfg(feature = "mcp-agent")]
    pub mcp: Option<crate::mcp::McpState>,
    pub permission_store: PermissionStore,
    /// Per-session tool-discovery store.
    /// Always present; the chat-completions route writes here
    /// after every successful tool dispatch so the round-level
    /// helper can ship the discovered JSON Schemas on the next
    /// round.
    pub discovered_tools: DiscoveredTools,
    /// Blueprint pipelines + tasks subsystem.
    /// `None` when `[blueprints].enabled = false` or no auth backend.
    pub blueprints: Option<crate::blueprints::BlueprintsState>,
    /// Cron scheduler over tasks.
    /// `None` when `[scheduler].enabled = false` or blueprints are off.
    pub scheduler: Option<crate::scheduler::SchedulerState>,
    /// Inbound webhook receiver `POST /api/webhooks/{source}` (plan
    /// 1796658886857 Axis 3 §3.4 item 1). `None` when
    /// `[webhooks].enabled = false` or there is no auth DB (the repo →
    /// owner mapping reads the per-user vault).
    pub webhooks: Option<crate::webhooks::WebhooksState>,
    /// Webhook→runs drain supervisor. `None` when `[webhooks].drain_enabled = false`
    /// or blueprints are off — the `/api/webhook-bindings` routes stay
    /// unmounted and pending deliveries are never drained.
    pub webhook_drain: Option<crate::webhooks::drain::DrainState>,
    /// Polling monitors supervisor. `None` when `[monitors].enabled = false`, blueprints are
    /// off, or there is no credentials key — the `/api/monitors*` routes
    /// stay unmounted and no supervisor runs.
    pub monitors: Option<crate::monitors::MonitorsState>,
    /// Spec-first loop.
    /// `None` when `[specs].enabled = false` or the sandboxes
    /// subsystem is off — the `/api/specs*` routes stay unmounted and
    /// the `spec_write` tool source stays unwired.
    pub specs: Option<crate::specs::SpecsState>,
    /// Per-user dev sandboxes.
    /// `None` when `[sandboxes].enabled = false` or there is no auth
    /// DB — the `/api/sandboxes*` routes stay unmounted.
    pub sandboxes: Option<crate::sandboxes::SandboxesState>,
    /// Reminders + timers + activity center. `None` when `[reminders].enabled = false`
    /// or there is no auth DB — the `/api/reminders*`, `/api/timers*`
    /// and `/api/events` routes stay unmounted, no supervisor runs and
    /// the `reminder_*` / `timer_*` agents fail closed.
    pub reminders: Option<crate::reminders::RemindersState>,
    /// Unified notification center (N7). `None` when there is no
    /// auth DB — the `/api/notifications*` routes stay unmounted.
    pub notifications: Option<crate::notifications::NotificationsState>,
    /// X5 Settings → Memory browser (plan 1797586592010 §5.4): the
    /// DB + vault key behind the personal / project memory HTTP
    /// surfaces. `None` when there is no auth DB — the browser routes
    /// stay unmounted. A `None` KEY inside the state disables the
    /// plaintext detail / edit / export surfaces with 503 while the
    /// metadata list keeps working (plan §3.2).
    pub memory_browser: Option<crate::memory_browser::MemoryBrowserState>,
    pub config: Arc<Config>,
}

impl AppState {
    /// Debug projection of the MCP state field; `None` when the
    /// `mcp-agent` feature is off so the Debug impl can reference it
    /// unconditionally.
    #[cfg(feature = "mcp-agent")]
    fn mcp_dbg(&self) -> Option<&'static str> {
        self.mcp.as_ref().map(|_| "<McpState>")
    }

    #[cfg(not(feature = "mcp-agent"))]
    fn mcp_dbg(&self) -> Option<&'static str> {
        None
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("llm", &self.llm.as_ref().map(|_| "<LlmState>"))
            .field("agents", &self.agents.as_ref().map(|_| "<AgentRegistry>"))
            .field("auth", &self.auth.as_ref().map(|_| "<AuthState>"))
            .field(
                "documents",
                &self.documents.as_ref().map(|_| "<DocumentsState>"),
            )
            .field(
                "chat_sessions",
                &self.chat_sessions.as_ref().map(|_| "<ChatSessionsState>"),
            )
            .field(
                "chat_messages",
                &self.chat_messages.as_ref().map(|_| "<ChatMessagesState>"),
            )
            .field("mcp", &self.mcp_dbg())
            .field("permission_store", &self.permission_store)
            .field(
                "blueprints",
                &self.blueprints.as_ref().map(|_| "<BlueprintsState>"),
            )
            .field(
                "scheduler",
                &self.scheduler.as_ref().map(|_| "<SchedulerState>"),
            )
            .field(
                "webhooks",
                &self.webhooks.as_ref().map(|_| "<WebhooksState>"),
            )
            .field(
                "webhook_drain",
                &self.webhook_drain.as_ref().map(|_| "<DrainState>"),
            )
            .field(
                "monitors",
                &self.monitors.as_ref().map(|_| "<MonitorsState>"),
            )
            .field("specs", &self.specs.as_ref().map(|_| "<SpecsState>"))
            .field(
                "sandboxes",
                &self.sandboxes.as_ref().map(|_| "<sandboxes state>"),
            )
            .field(
                "reminders",
                &self.reminders.as_ref().map(|_| "<reminders state>"),
            )
            .field(
                "notifications",
                &self.notifications.as_ref().map(|_| "<notifications state>"),
            )
            .field("config", &self.config)
            .finish()
    }
}

impl AppState {
    /// Convenience helper for the credentials routes: clone the
    /// encryption key off the auth sub-state. Returns `None`
    /// when auth is disabled (callers are mounted only when
    /// the resolver is `Some`, so they must never see `None`).
    pub fn credential_encryption_key(&self) -> Arc<CredentialsKey> {
        self.auth
            .as_ref()
            .expect("auth must be enabled for credential_encryption_key")
            .credential_encryption_key()
    }
}

// axum `FromRef` impls — no handler outside `http/` and `app.rs` names
// `AppState`; each handler extracts its sub-state through `FromRef`.
//
// Rust's orphan rule forbids `impl FromRef<Arc<AppState>> for Arc<T>` for
// local `T` (the self type `Arc<T>` is foreign), so the few
// `Arc<LocalType>` extractors used by handlers
// (`Arc<Config>`, `Arc<LlmState>`, `Arc<AgentRegistry>`,
// `Arc<ServiceRegistry>`) live behind local newtype wrappers.
// The local-only sub-states (`LlmState`, `AuthState`, `DocumentsState`,
// `ChatSessionsState`, `AgentRegistry`) have a direct `FromRef` impl
// because they are themselves local types.

impl FromRef<Arc<AppState>> for LlmState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        // The LLM subtree is mounted only when `llm.is_some()`; the
        // handler that takes `State<LlmState>` therefore panics if
        // the route is reached without the LLM being wired (a
        // programmer error — the router never registers the route
        // in that case).
        state
            .llm
            .clone()
            .expect("LLM proxy handler reached without an LlmState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::blueprints::BlueprintsState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .blueprints
            .clone()
            .expect("blueprints handler reached without a BlueprintsState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::scheduler::SchedulerState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .scheduler
            .clone()
            .expect("scheduler handler reached without a SchedulerState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::reminders::RemindersState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        // Same `Some(_)` precondition as the scheduler — the
        // reminders subtree is mounted only when `reminders.is_some()`.
        state
            .reminders
            .clone()
            .expect("reminders handler reached without a RemindersState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::notifications::NotificationsState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        // Same `Some(_)` precondition — the notifications subtree is
        // mounted only when `notifications.is_some()`.
        state
            .notifications
            .clone()
            .expect("notifications handler reached without a NotificationsState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::webhooks::WebhooksState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .webhooks
            .clone()
            .expect("webhook handler reached without a WebhooksState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::webhooks::drain::DrainState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .webhook_drain
            .clone()
            .expect("drain handler reached without a DrainState on AppState")
    }
}

impl FromRef<Arc<AppState>> for crate::monitors::MonitorsState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .monitors
            .clone()
            .expect("monitors handler reached without a MonitorsState on AppState")
    }
}

impl FromRef<Arc<AppState>> for AuthState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        // Same `Some(_)` precondition as `LlmState` — the
        // auth-protected subtree is mounted only when auth is
        // enabled.
        state
            .auth
            .clone()
            .expect("auth handler reached without an AuthState on AppState")
    }
}

impl FromRef<Arc<AppState>> for DocumentsState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .documents
            .clone()
            .expect("documents handler reached without a DocumentsState on AppState")
    }
}

impl FromRef<Arc<AppState>> for ChatSessionsState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .chat_sessions
            .clone()
            .expect("chat-session handler reached without a ChatSessionsState on AppState")
    }
}

impl FromRef<Arc<AppState>> for ChatMessagesState {
    fn from_ref(state: &Arc<AppState>) -> Self {
        state
            .chat_messages
            .clone()
            .expect("chat-messages handler reached without a ChatMessagesState on AppState")
    }
}

impl ChatMessagesState {
    /// Convenience for the test builder and `app.rs`: clone with the
    /// shared todo store attached.
    pub fn with_todo_store(
        mut self,
        store: Option<Arc<nagent_agents::agents::todo_store::TodoStore>>,
    ) -> Self {
        self.todo_store = store;
        self
    }
}

impl FromRef<Arc<AppState>> for agents::AgentRegistryNewtype {
    fn from_ref(state: &Arc<AppState>) -> Self {
        agents::AgentRegistryNewtype(
            state
                .agents
                .clone()
                .expect("agents handler reached without an AgentRegistry on AppState"),
        )
    }
}

// These exist solely to satisfy Rust's orphan rule: `impl FromRef<…> for
// Arc<LocalType>` is rejected because both `FromRef` (foreign) and `Arc`
// (foreign) wrap a local type. Wrapping the Arc in a local newtype turns
// the self type into a local type and the impl is accepted.
//
// Handlers that need the inner value should call `state.0.clone()` or
// `&state.0` rather than going through `Arc::clone` directly — the `arc`
// form below implements `Deref` for ergonomics.
//
// `app_state_extractor!` generates the newtype plus its `Clone`, `Debug`
// and `FromRef<Arc<AppState>>` impls (and `Deref` for the `arc` form) from
// one field-building expression, so each extractor is a single line.

/// Handler-extractor newtype generator. `$build` is a non-capturing
/// closure `&Arc<AppState> -> $inner`.
macro_rules! app_state_extractor {
    (arc $name:ident : $inner:ty = $build:expr) => {
        pub struct $name(pub $inner);

        impl Clone for $name {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field("inner", &concat!("<", stringify!($inner), ">"))
                    .finish()
            }
        }

        impl std::ops::Deref for $name {
            type Target = <$inner as std::ops::Deref>::Target;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl FromRef<Arc<AppState>> for $name {
            fn from_ref(state: &Arc<AppState>) -> Self {
                let build: fn(&Arc<AppState>) -> $inner = $build;
                $name(build(state))
            }
        }
    };
    (opt $name:ident : $inner:ty = $build:expr) => {
        pub struct $name(pub $inner);

        impl Clone for $name {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field(
                        "inner",
                        &self
                            .0
                            .as_ref()
                            .map(|_| concat!("<", stringify!($inner), ">")),
                    )
                    .finish()
            }
        }

        impl FromRef<Arc<AppState>> for $name {
            fn from_ref(state: &Arc<AppState>) -> Self {
                let build: fn(&Arc<AppState>) -> $inner = $build;
                $name(build(state))
            }
        }
    };
    (plain $name:ident : $inner:ty = $build:expr) => {
        pub struct $name(pub $inner);

        impl Clone for $name {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field("inner", &self.0)
                    .finish()
            }
        }

        impl FromRef<Arc<AppState>> for $name {
            fn from_ref(state: &Arc<AppState>) -> Self {
                let build: fn(&Arc<AppState>) -> $inner = $build;
                $name(build(state))
            }
        }
    };
}

// `Arc<LlmState>` wrapper. The LLM proxy handler clones the underlying
// state once to hold it in the spawned tool-loop task.
app_state_extractor!(arc ArcLlmState: Arc<LlmState> = |s: &Arc<AppState>| {
    Arc::new(
        s.llm
            .clone()
            .expect("LLM proxy handler reached without an LlmState on AppState"),
    )
});

// `Arc<AgentRegistry>` wrapper. The agent HTTP routes keep the registry
// behind an Arc so the catalogue (`Arc<ServiceRegistry>` shared with the
// auth subtree) does not get duplicated on every call.
app_state_extractor!(arc ArcAgentRegistry: Arc<agents::AgentRegistry> = |s: &Arc<AppState>| {
    Arc::new(
        s.agents
            .clone()
            .expect("agents handler reached without an AgentRegistry on AppState"),
    )
});

// `Option<Arc<AgentRegistry>>` — the chat-completions handler threads
// this through the tool loop. `None` is the expected value when agents
// are disabled (the proxy still works, the tool loop is a pass-through,
// and the `tools` array is empty).
app_state_extractor!(opt OptArcAgentRegistry: Option<Arc<agents::AgentRegistry>> = |s: &Arc<AppState>| {
    s.agents.clone().map(Arc::new)
});

// `Option<Arc<AuthState>>` — the LLM proxy handler threads this
// through so it can look up the authenticated user's per-row
// preferences (today: reply language) when `auth.enabled = true`.
// `None` is the expected value when auth is disabled (the
// anonymous trust boundary) so the proxy must check before
// dereferencing.
app_state_extractor!(opt OptArcAuthState: Option<Arc<AuthState>> = |s: &Arc<AppState>| {
    s.auth.clone().map(Arc::new)
});

// `Arc<ServiceRegistry>` wrapper. The agents HTTP routes build a
// `UserContext` with this catalog so per-user agents (currently
// `read_document`) can resolve configured-only integrations.
app_state_extractor!(arc ArcServices: Arc<nagent_agents::ServiceRegistry> = |s: &Arc<AppState>| {
    // The agents subtree is mounted only when `state.agents`
    // is `Some`, and `state.auth.services` is populated
    // alongside the agents boot. When the operator runs with
    // `agents.enabled = false` but `auth.enabled = true` we
    // fall back to the empty registry so handlers that need
    // the catalog still type-check; the catalog itself is
    // empty in that case.
    s.auth
        .as_ref()
        .map(|a| a.services.clone())
        .unwrap_or_else(|| nagent_agents::ServiceRegistry::empty().into_arc())
});

// `Arc<AgentConfig>` wrapper (the `[agents]` section of `Config`).
// Always present — the section is unconditional.
app_state_extractor!(arc ArcAgentsConfig: Arc<crate::config::AgentConfig> = |s: &Arc<AppState>| {
    Arc::new(s.config.agents.clone())
});

// `PermissionStore` newtype wrapper. axum's `State<T>` extractor
// needs a `FromRef<Arc<AppState>>` impl, and Rust's orphan rule
// forbids the blanket `impl FromRef<Arc<AppState>> for PermissionStore`
// because `Arc<AppState>` is a foreign type wrapping a local one.
// The local newtype satisfies the orphan rule and gives the LLM
// proxy handler a thin extractor.
app_state_extractor!(plain ArcPermissionStore: PermissionStore = |s: &Arc<AppState>| {
    s.permission_store.clone()
});

// `DiscoveredTools` newtype wrapper. Same orphan-rule shape as
// `ArcPermissionStore`, matching it for the LLM proxy handler.
app_state_extractor!(plain ArcDiscoveredToolsStore: DiscoveredTools = |s: &Arc<AppState>| {
    s.discovered_tools.clone()
});

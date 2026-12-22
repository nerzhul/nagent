//! `nagent-server` — axum HTTP server for the `nagent`
//! chat-with-agents stack (LLM proxy, chat agents, per-user documents,
//! auth). The voice pipeline (STT + TTS) is NOT compiled into this
//! crate: it runs in the standalone `nagent-voice-service` binary and
//! the browser reaches it directly with a JWT minted by
//! `GET /api/voice/token`.
//!
//! ## Subsystems
//!
//! - [`config`], [`config_file`] — env-var + TOML parsing, layering.
//! - [`agents`] — server-side chat agents (e.g. `web_fetch`,
//!   `read_document`) callable from the LLM proxy through OpenAI-style
//!   tool/function calling. Direct agent HTTP routes live in
//!   [`crate::agents::routes`].
//! - [`audit`] — unified audit center (X12): read-only
//!   `/api/audit*` observability over auth events, webhook
//!   deliveries, runs, approvals and tool grants.
//! - [`auth`] — multi-user authentication (password / OIDC / passkey)
//!   plus the cookie + bearer session machinery. Login-attempt
//!   rate-limit lives at [`crate::auth::login_rate_limit`].
//! - [`chat`] — server-bound chat-session bookkeeping
//!   (`(user, session)` SEV 2 binding used by `read_document`).
//! - [`cli`] — operator subcommands (`stt-server {auth,migrate,documents}`).
//! - [`credentials`] — per-user credentials vault (AES-256-GCM at rest,
//!   decrypted on demand through a per-request `UserContext`).
//! - [`documents`] — Discussion-mode document uploads + the
//!   `read_document` LLM tool.
//! - [`http`] — HTTP transport plumbing: security headers, the static
//!   frontend embedding, the `/api/features` discovery endpoint, the
//!   LLM-proxy shared envelope middleware, and the `build_router`
//!   composition root that wires every `/v1/*` and `/api/*` route into
//!   a single axum `Router`.
//! - [`llm`] — optional OpenAI-compatible proxy to a local LLM
//!   (Ollama). Split into
//!   [`llm::client`](crate::llm::client) /
//!   [`llm::proxy`](crate::llm::proxy) /
//!   [`llm::tool_loop`](crate::llm::tool_loop) /
//!   [`llm::sse`](crate::llm::sse) /
//!   [`llm::privacy`](crate::llm::privacy) /
//!   [`llm::prompt`](crate::llm::prompt) submodules.
//! - [`rate_limit`] — per-source-IP rate bucket for LLM
//!   traffic (the login-attempt limiter lives at
//!   [`crate::auth::login_rate_limit`]). The shared governor-backed
//!   bucket maps / sweep-clock / TTL-map / bounded-blocking
//!   primitives now live in the `nagent-support` crate.
//! - [`state`] — the per-subsystem sub-state groups (`LlmState`,
//!   `AuthState`, `DocumentsState`, `ChatSessionsState`) and the
//!   top-level [`state::AppState`] that composes them. Built once per
//!   process by [`crate::app::build_app`].
//! - [`testing`] — integration-test builder for `AppState`,
//!   feature-gated behind `test-util` so production binaries do
//!   not pay the cost.
//!
//! ## Application boot
//!
//! [`app::build_app`] does the entire boot wiring (auth store
//! bootstrap, OIDC/passkey state, LLM client, agent registry,
//! documents store, per-IP rate limiters) from a single `&Config`
//! and returns an `Arc<AppState>`. `main.rs` calls it after CLI
//! parsing and feeds the result to [`http::build_router`].

#![warn(missing_debug_implementations)]

pub mod agents;
pub mod app;
pub mod audit;
pub mod auth;
pub mod blueprints;
pub mod chat;
pub mod cli;
pub mod config;
pub mod config_file;
pub mod consolidation;
pub mod credentials;
pub mod documents;
pub mod http;
pub mod link_preview;
pub mod llm;
#[cfg(feature = "mcp-agent")]
pub mod mcp;
pub mod memories;
pub mod memory_browser;
pub mod monitors;
pub mod notifications;
pub mod oauth;
pub mod observability;
pub mod probe;
pub mod project_memories;
pub mod prompt_presets;
pub mod rate_limit;
pub mod reminders;
pub mod sandboxes;
pub mod scheduler;
pub mod session_digests;
pub mod skills;
pub mod specs;
pub mod state;
#[cfg(feature = "test-util")]
pub mod testing;
pub mod tool_permissions;
pub mod version;
pub mod webhooks;

pub use config::Config;
pub use state::{AppState, AuthState, ChatMessagesState, ChatSessionsState};

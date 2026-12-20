//! `nagent-agents` — shared building blocks for the chat-agent subsystem.
//!
//! Crate layout:
//!
//! - [`agents`] — the `Agent` trait, `AgentError`, `UserContext`,
//!   `AgentRegistry` and every built-in agent implementation.
//!   The trait abstracts over per-user secrets (via [`SecretSource`])
//!   and per-session document access (via [`DocumentSource`]) so the
//!   crate has zero dependency on `nagent-server`, `sqlx`, or the
//!   credentials / documents internals.
//! - [`args_validation`] — the shared read-only JSON Schema validator
//!   every production dispatch path runs before confirmation,
//!   approval creation or `invoke` (plan P1-7).
//! - [`config`] — plain per-agent `*Config` structs (default +
//!   plain fields). TOML / env parsing stays in `nagent-server`'s
//!   `Config` layer because that is where the toml-mirror structs
//!   live.
//! - [`services`] — the service catalogue (`ServiceRegistry`,
//!   `ServiceDef`, `FieldKind`). Plain data types, no I/O.
//! - [`egress`] — re-export of `nagent_support::egress` (the egress
//!   HTTP client used by network agents to validate URLs and fetch
//!   remote resources). The module lives in `nagent-support` so the
//!   standalone wire-client crates (`nagent-shortcut`, …) can share
//!   the SSRF policy without depending on this crate.

pub mod agents;
/// Central read-only JSON Schema validation for tool arguments
/// (plan P1-7) — the single gate every production dispatch path runs
/// before confirmation / approval / `invoke`.
pub mod args_validation;
#[cfg(feature = "caldav-agent")]
pub mod caldav_service;
pub mod config;
/// Re-export of `nagent_support::egress` — kept as a module so every
/// `crate::egress::…` path in this crate (and every
/// `nagent_agents::egress::…` path in `nagent-server`) keeps
/// compiling unchanged.
pub mod egress {
    pub use nagent_support::egress::*;
}
#[cfg(feature = "email-agent")]
pub mod email_imap_service;
#[cfg(feature = "email-agent")]
pub mod email_smtp_service;
#[cfg(feature = "github-agent")]
pub mod github_service;
#[cfg(feature = "metrics-agent")]
pub mod metrics_endpoints;
#[cfg(feature = "metrics-agent")]
pub mod metrics_service;
/// The high-confidence credential marker scan (AGENTS.md §6) shared
/// by the project-memory agents and the server-side memory surfaces
/// (PM2 digest writer, X5 browser detail/edit/export). Ungated on
/// purpose: it is a pure privacy guard, not an agent capability.
pub mod secret_scan;
pub mod services;
// Ungated on purpose: `SHORTCUT_SERVICE` is the per-user credentials
// catalogue entry for the Shortcut integration (API token / OAuth
// pair used by the pure-API stories dashboard and probes), not part
// of the `shortcut_*` chat agents — it stays available even when
// `shortcut-agent` is off (MCP is the default Shortcut surface in
// chat).
pub mod shortcut_service;
pub mod tools_router;
#[cfg(feature = "x-agent")]
pub mod x_account_service;

pub use agents::{
    Agent, AgentError, AgentRegistry, AgentSummary, ConfirmationDecision, DocumentPayload,
    DocumentReadRequest, DocumentShape, DocumentSource, PageRange, SecretSink, SecretSource,
    SubtaskLlmSource, UserContext,
};
pub use args_validation::validate_agent_args;
pub use config::{
    ALLOWABLE_GIT_WRITE_VERBS, AgentConfigs, CalDavAgentConfig, CalculateAgentConfig,
    DEV_LOOP_ALLOWED_COMMANDS, DateTimeAgentConfig, DictionaryAgentConfig, EmailAgentConfig,
    GithubAgentConfig, LONG_BUILD_MAX_OUTPUT_BYTES, LONG_BUILD_TIMEOUT_MS, LocalExecAgentConfig,
    LocalFsAgentConfig, McpAgentConfig, McpAuthKind, McpServerConfig, McpUserServer,
    MemoryAgentConfig, MetricsAgentConfig, ReadDocumentAgentConfig, SandboxAgentConfig,
    ShortcutAgentConfig, SkillsAgentConfig, StockAgentConfig, ToolSearchAgentConfig,
    UnitConvertAgentConfig, WeatherAgentConfig, WebFetchAgentConfig, WikipediaAgentConfig,
    XTimelineAgentConfig,
};
pub use tools_router::{SEARCH_TOOLS_NAME, ToolsRouter};

#[cfg(feature = "read-document-agent")]
pub use agents::read_document::ReadDocumentAgent;
// Same pattern for the `search_tools` meta-agent (plan
// 1791317253718). Feature-gated so a slim build that does not need
// tool discovery drops the agent and its router cleanly.
#[cfg(feature = "tool-search-agent")]
pub use agents::tool_search::ToolSearchAgent;
pub use egress::{
    DEFAULT_MAX_BODY_BYTES, EgressClient, EgressConfig, EgressError, EgressTlsMaterial,
    MAX_REDIRECTS, MIN_TIMEOUT_MS, ValidateOk,
};
pub use services::{
    ECHO_ON_EDIT_NON_PASSWORD, ECHO_ON_EDIT_PASSWORD, FieldDef, FieldKind, FieldSummary,
    LANGUAGE_OPTIONS, SelectOption, ServiceDef, ServiceRegistry, ServiceSummary, language_label,
};

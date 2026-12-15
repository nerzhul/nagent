//! Provider-facing, DB-free LLM primitives (consolidated plan §1.2
//! workstream B — P1-7 seams, finished by P1-5).
//!
//! This crate holds the LLM modules that carry no `AppState` /
//! database / agent-registry dependencies, so they can be reused and
//! reasoned about behind a clean boundary. The P1-5 increment moved
//! the provider-wire surface (`provider`, `anthropic`, `client`,
//! `context_window`, `privacy`, the clean half of `prompt`, and the
//! configuration types) out of `nagent-server/src/llm`.
//!
//! ## Layering rule
//!
//! `nagent-llm` may depend on [`nagent_support`] only — never on
//! `nagent-server`, `nagent-db`, or `nagent-agents`. The boundary is
//! machine-checked by `crates/nagent-server/tests/layering.rs`.
//! External crates (reqwest / axum / tokio / serde_json / …) are
//! allowed — the rule is about the internal layering, not the
//! dependency graph.
//!
//! ## Current contents
//!
//! - [`sse`] — SSE frame parser + tool-loop event builders, and the
//!   `UpstreamByteStream` the proxy opens for round 0.
//! - [`context_budget`] — history rewriting for context-window
//!   management: tool-call-aware unit grouping, shrink-drop and
//!   summary substitution.
//! - [`config`] — the provider-facing configuration types
//!   (`LlmConfig`, `LlmProvider`, `LlmAuthMode`, the reasoning
//!   capability map): pure data + defaults. The server keeps the
//!   TOML/env *loading* side and re-exports these types.
//! - [`provider`] — per-provider request-body adaptation
//!   (`options.*` on Ollama vs. top-level `max_tokens` elsewhere) +
//!   the reasoning-level gating.
//! - [`anthropic`] — the Anthropic `/v1/messages` wire translation.
//! - [`client`] — `LlmClient` (the cheaply-cloneable upstream handle)
//!   + the shared `LlmError` + the upstream-response detectors.
//! - [`context_window`] — context-window resolution (config map →
//!   Ollama probe → llama.cpp `/slots` → Ollama-only `num_ctx`
//!   fallback) backing the usage indicator + compaction threshold.
//! - [`privacy`] — admin kill-switches for the browser-injected
//!   location / timezone / language / memory / skills blocks.
//! - [`prompt`] — the clean prompt layer: markers, the default
//!   system prompt, the language / sandbox / plan-mode / inject
//!   helpers. The five builders that name server or agent types stay
//!   in `nagent-server::llm::prompt` (which re-exports this module).
//!
//! What stays server-side is what touches `AppState` / the DB / the
//! agent registry: `proxy`, `tool_loop`, `permission`, `debug_log`,
//! `discovered_tools`, `compaction`, `tool_output`, `providers` (the
//! DB-backed provider catalog) and `resolve` (the vault/state glue).

pub mod anthropic;
pub mod client;
pub mod config;
pub mod context_budget;
pub mod context_window;
pub mod privacy;
pub mod prompt;
pub mod provider;
pub mod sse;

pub use config::{
    LlmAuthMode, LlmConfig, LlmProvider, ReasoningDefaultLevel, ReasoningModelCapability,
};

//! Provider-facing, DB-free LLM primitives.
//!
//! This crate holds the LLM modules that carry no `AppState` /
//! database / agent-registry dependencies, so they can be reused and
//! reasoned about behind a clean boundary.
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
//! - [`provider`] — the shared helpers + the exhaustive per-provider
//!   dispatch for request-body adaptation (`adapt_request_body`).
//! - [`response`] — response-side normalization for non-streaming
//!   completions: the single place that extracts the visible assistant
//!   text across content shapes (string, typed parts arrays, Anthropic
//!   top-level content), plus the shape diagnostics loud failures report.
//! - [`capabilities`] — discovered per-model cards (`/v1/models`)
//!   plus the in-memory TTL registry the wire rules and the UI
//!   resolve discovered-first.
//! - [`openai`], [`ollama`], [`mistral`] — the per-provider wire
//!   rules the dispatch delegates to (generic OpenAI-compatible,
//!   Ollama-native `options.*`, Mistral strictness).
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
pub mod capabilities;
pub mod client;
pub mod config;
pub mod context_budget;
pub mod context_window;
pub mod mistral;
pub mod ollama;
pub mod openai;
pub mod privacy;
pub mod prompt;
pub mod provider;
pub mod response;
pub mod sse;

pub use config::{
    LlmAuthMode, LlmConfig, LlmProvider, ReasoningDefaultLevel, ReasoningModelCapability,
};

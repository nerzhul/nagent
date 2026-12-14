//! Provider-facing, DB-free LLM primitives (consolidated plan §1.2
//! workstream B — P1-7 seams).
//!
//! This crate is the first increment of the `nagent-llm` extraction:
//! it holds the LLM modules that are fully self-contained (no
//! `nagent-server`, `nagent-db`, `nagent-agents`, or server-config
//! dependencies) so they can be reused and reasoned about behind a
//! clean boundary.
//!
//! ## Layering rule
//!
//! `nagent-llm` may depend on [`nagent_support`] only — never on
//! `nagent-server`, `nagent-db`, or `nagent-agents`. The boundary is
//! machine-checked by `crates/nagent-server/tests/layering.rs`.
//!
//! ## Current contents
//!
//! - [`sse`] — SSE frame parser + tool-loop event builders, and the
//!   `UpstreamByteStream` the proxy opens for round 0.
//! - [`context_budget`] — history rewriting for context-window
//!   management: tool-call-aware unit grouping, shrink-drop and
//!   summary substitution.
//!
//! The config-coupled (`provider`, `client`, `anthropic`,
//! `context_window`) and server-coupled (`prompt`, `privacy`,
//! `providers`, `resolve`) modules still live in `nagent-server` and
//! move here in a re-planned follow-up once their dependencies are
//! untangled.

pub mod context_budget;
pub mod sse;

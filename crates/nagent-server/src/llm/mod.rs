//! Server-side proxy to an OpenAI-compatible chat server (typically Ollama).
//!
//! The proxy exists for two reasons:
//! 1. Hide the upstream base URL / API key behind the same origin as the
//!    static frontend, so the browser never sees them.
//! 2. Keep the wire protocol identical to OpenAI's `/v1/chat/completions`
//!    so any other OpenAI-compatible client (curl, the OpenAI Python
//!    SDK, etc.) can also point at `stt-server` once `LLM_ENABLED=true`.
//!
//! SSE is forwarded verbatim: we do not parse or re-encode chunks.
//! Re-encoding would risk breaking clients that depend on the exact
//! framing, and there is nothing the server gains by inspecting the
//! tokens.
//!
//! Phase 1 of the architecture refactor split the file into:
//!
//! - [`client`] — `LlmClient` + the shared `LlmError` type + the
//!   chat-session header parser.
//! - [`privacy`] — admin kill-switches for the browser-injected
//!   location and timezone blocks.
//! - [`prompt`] — server-default system prompt and the
//!   user-integration block injected into every chat completion.
//! - [`provider`] — per-provider request-body adaptation
//!   (`options.*` on Ollama vs. top-level `max_tokens` elsewhere).
//! - [`sse`] — SSE frame parser + tool-loop event builders.
//! - [`tool_loop`] — the per-chat-completion tool loop, including
//!   the security-plan-#10 "read_document → web_fetch" rule.
//! - [`proxy`] — the top-level HTTP handlers (`chat_completions`,
//!   `models_list`, `agents_list`). No direct-invoke handler exists
//!   in any build (AGENTS.md §9).
//!
//! The `nagent-llm` extraction finished: `anthropic`, `client`,
//! `config`, `context_window`,
//! `privacy`, `provider` and `prompt`'s clean half now live in the
//! `nagent-llm` crate (provider-facing, DB-free; it may depend on
//! `nagent-support` only — `tests/layering.rs` enforces it). They are
//! re-exported below so every `crate::llm::*` path keeps resolving.
//! What stays server-side is what touches `AppState` / the DB / the
//! agent registry: `proxy`, `tool_loop`, `permission`, `debug_log`,
//! `discovered_tools`, `compaction`, `tool_output`, `send` (the shared
//! upstream-POST assembler), `providers` (the
//! DB-backed provider catalog routes) and `resolve` (the vault/state
//! resolution glue), plus `prompt`'s five coupled builders.

pub use nagent_llm::{
    anthropic, capabilities, client, context_window, privacy, provider, response,
};
/// Persisted compaction summaries (migration 0003) + the L7 server-side conversation rebuild the
/// summaries feed.
pub mod compaction;
/// optional JSONL tool-call debug log
/// (`[llm].tool_debug_log_path`), written by the tool loop.
pub mod debug_log;
/// per-session tool-discovery store. The
/// chat-completions route writes here on every successful tool
/// dispatch (and on `search_tools` itself) and reads it on every
/// round to keep the discovered JSON Schemas in the round's
/// `tools=[]`.
pub mod discovered_tools;
pub mod permission;
/// Server-default system prompt + user-integration blocks. The clean
/// half lives in `nagent-llm::prompt` (re-exported); this module adds
/// the five builders that name server / agent types (integrations
/// registry, project maps, memories, project memories, skills).
pub mod prompt;
/// DB-backed per-user provider catalog (`/v1/providers` routes) — the
/// provider *selection* glue, server-side by design (P1-5 note: the
/// plan listed it for the extraction, but it owns `nagent_db` rows +
/// `AppState` + auth, so the DB-free boundary keeps it here).
pub mod providers;
pub mod proxy;
/// Resolves the active provider for a request (vault row → static
/// config fallback). Server-side by design for the same reason as
/// [`providers`].
pub mod resolve;
pub mod send;
/// Per-request subtask LLM runner for the `task_spawn` agent's nested
/// loop.
pub mod subtask;
/// The shared non-streaming summarizer (compaction + PM2 session
/// digest prompts), extracted from [`tool_loop`] so every producer
/// shares one upstream call shape.
pub mod summarize;
pub mod tool_loop;
/// Tool-result summarization for the model side of the prompt: the full
/// payload streams to the UI, only a summary enters the history when
/// the result exceeds `[llm].tool_prompt_max_chars`.
pub mod tool_output;

// Back-compat re-exports — the pre-split callers reached these items
// through `crate::llm::*`; keep that working until the follow-up
// commit rewrites the call sites in place.
pub use client::{CHAT_SESSION_HEADER, LlmClient, LlmError, parse_chat_session_header};
pub use privacy::{strip_user_location_if_disabled, strip_user_timezone_if_disabled};
pub use proxy::{agents_list, chat_completions, models_list};
// `sse` + `context_budget` + the config types moved to the
// `nagent-llm` crate. Re-exported here so
// the existing `crate::llm::{sse, context_budget}::*` call sites keep
// working.
pub use nagent_llm::{context_budget, sse};

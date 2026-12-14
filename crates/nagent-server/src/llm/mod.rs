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

pub mod anthropic;
pub mod client;
/// Context-window resolution (config map → Ollama `/api/show` →
/// llama.cpp `/slots` → `ollama_num_ctx`) backing the context-usage
/// indicator and the auto-compaction threshold.
pub mod context_window;
/// Plan 1796156438437: optional JSONL tool-call debug log
/// (`[llm].tool_debug_log_path`), written by the tool loop.
pub mod debug_log;
/// Plan 1791317253718: per-session tool-discovery store. The
/// chat-completions route writes here on every successful tool
/// dispatch (and on `search_tools` itself) and reads it on every
/// round to keep the discovered JSON Schemas in the round's
/// `tools=[]`.
pub mod discovered_tools;
pub mod permission;
pub mod privacy;
pub mod prompt;
pub mod provider;
pub mod providers;
pub mod proxy;
pub mod resolve;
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
// Consolidated plan §1.2 B (P1-5): `sse` + `context_budget` moved to
// the `nagent-llm` crate (the first increment of the extraction — the
// two fully self-contained modules). Re-exported here so the existing
// `crate::llm::{sse, context_budget}::*` call sites keep working.
pub use nagent_llm::{context_budget, sse};

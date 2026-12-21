//! `llm::tool_loop` — the per-chat-completion tool loop.
//!
//! Each user message triggers a sequence of upstream rounds:
//!
//! 1. Open a fresh upstream `/v1/chat/completions` connection.
//! 2. Drain the SSE byte stream into the client channel (see
//!    [`sse::drain_upstream_round`]), buffering any `tool_calls` deltas.
//! 3. If the LLM emitted one or more tool calls, dispatch each one
//!    against the [`crate::agents::AgentRegistry`], append a
//!    `role: "tool"` message with the result, and loop.
//! 4. When the LLM emits a final `finish_reason: "stop"` (no tool
//!    calls), close the channel with `data: [DONE]\n\n`.
//!
//! the cross-agent confirmation rule (e.g.
//! "`read_document` → `web_fetch` requires user confirmation")
//! lives entirely in the agent's own
//! [`crate::agents::Agent::requires_confirmation`] impl; this
//! module never has to know about a specific agent by name.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use bytes::Bytes;
use serde_json::{Value, json};
use tracing::{debug, error, info, warn};

use crate::agents::{AgentRegistry, SecretSource, UserContext};
use crate::config::LlmConfig;
use crate::llm::compaction::persist_compaction;
use crate::llm::context_budget::{
    Budget, compacted_messages, estimate_prompt_tokens, messages_to_summarize, shrink_history,
    split_units,
};
use crate::llm::context_window::resolve_context_window;
use crate::llm::debug_log::{ToolDebugLog, obj as dbg_obj, tool_names};
use crate::llm::discovered_tools::DiscoveredTools;
use crate::llm::permission::{PermissionStore, approval_prompt, approval_prompt_json};
use crate::llm::prompt::SANDBOX_PINNED_LOCAL_TOOLS;
use crate::llm::provider::adapt_request_body;
use crate::llm::proxy::build_tools_for_round_opts;
use crate::llm::sse::{
    UpstreamByteStream, drain_upstream_round, sse_context_compacted_event,
    sse_context_exceeded_event, sse_context_usage_event, sse_error_event, sse_message_saved_event,
    sse_round_event, sse_round_paused, sse_tool_call_event, sse_tool_result_event,
    sse_tool_result_needs_approval,
};
use crate::llm::summarize::summarize_history;
use crate::llm::tool_output::llm_visible_tool_content;
use nagent_agents::agents::todo_store::{TodoStatus, TodoStore};
use nagent_agents::agents::{MemorySource, SandboxQuotaSource};
use nagent_agents::{SEARCH_TOOLS_NAME, ToolsRouter};

/// Active per-user dev sandbox for one chat request (plan
/// 1796759253278), resolved + ownership-checked server-side in the
/// proxy from the client-sent `sandbox` id. Threaded into every
/// per-round `UserContext` so the `local_*` tools extend their
/// `FsSandbox` with `root` and apply the capability/quota gates.
#[derive(Clone)]
pub(crate) struct SandboxAttachment {
    pub root: std::path::PathBuf,
    pub write: bool,
    pub exec_: bool,
    pub quota: Option<Arc<dyn SandboxQuotaSource>>,
}

/// Display copy of a tool-call arguments payload for the browser:
/// every occurrence of the absolute sandbox root is replaced by the
/// `<sandbox>` marker, so server-side layout never reaches the UI or
/// the client's local history (which feeds replay). Only the
/// displayed copy is rewritten — the executed call keeps the real
/// arguments (the permission flow dispatches the server-side pending
/// args, not what the browser shows). Free-form fields (`command`,
/// `content`) are masked too when they contain the known prefix; an
/// occurrence that is part of a longer path component (sibling
/// `<root>2`, mid-component) is left untouched.
pub(crate) fn mask_sandbox_root_for_display(
    args_json: &str,
    sandbox: Option<&SandboxAttachment>,
) -> String {
    let Some(sb) = sandbox else {
        return args_json.to_string();
    };
    let root = sb.root.to_string_lossy();
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return args_json.to_string();
    }
    let mut out = String::with_capacity(args_json.len());
    let mut rest = args_json;
    while let Some(idx) = rest.find(root) {
        let before_ok = rest[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !is_path_component_char(c));
        let after = &rest[idx + root.len()..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| !is_path_component_char(c));
        out.push_str(&rest[..idx]);
        if before_ok && after_ok {
            out.push_str("<sandbox>");
        } else {
            out.push_str(root);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Path-component continuation characters: an occurrence of the root
/// preceded or followed by one of these belongs to a longer component
/// and must not be rewritten.
fn is_path_component_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~')
}

/// Maximum number of consecutive tool-loop rounds whose only tool
/// calls are `search_tools` before the loop refuses to dispatch
/// another search. Without this guard a model that cannot find /
/// emit the right tool loops on `search_tools` (with degenerate
/// queries like "a", "zzz") until `max_rounds` (default 64) — the
/// "endless search" the chat UI showed. Two genuine searches in a
/// row are allowed; the third consecutive search-only round gets a
/// synthetic `[stop]` tool result telling the model to call one of
/// the already-returned tools by name or answer directly.
const MAX_CONSECUTIVE_SEARCH_ROUNDS: u32 = 10;

fn round_is_search_only(names: &[Option<String>]) -> bool {
    !names.is_empty()
        && names
            .iter()
            .all(|n| n.as_deref() == Some(SEARCH_TOOLS_NAME))
}

/// Synthetic tool result sent instead of dispatching `search_tools`
/// once [`MAX_CONSECUTIVE_SEARCH_ROUNDS`] consecutive search-only
/// rounds have elapsed. The wording must be unambiguous: stop
/// searching, call one of the tools the previous searches returned
/// (they are now in `tools=[]`), or answer the user.
fn search_loop_stop_message(streak: u32) -> String {
    format!(
        "[stop] You have called `search_tools` {streak} rounds in a row without calling \
         any tool. The tools returned by the previous `search_tools` results ARE available \
         to you now: call one of them by its exact `name` on the next round, or answer \
         the user directly if none fits. Do NOT call `search_tools` again this turn."
    )
}

/// Build the synthetic `role: "tool"` content the LLM sees on a
/// gated refusal. The LLM's default behaviour on a refusal is
/// to re-issue the call — exactly the vector this gate wants closed
/// — so the wording has to be unambiguous about
/// NOT retrying AND NOT continuing the turn. The agent's
/// `reason` (the same text surfaced to the user on the approval
/// card) is appended so the LLM can quote it back if needed.
///
/// We deliberately do NOT mention "click Approve" or any other
/// UI detail here: the LLM does not need to know about the
/// approval card, only that the tool did not run and that the
/// user will decide on their next message.
///
/// `pub(crate)`: the `[RETRY:…]` intercept in `llm::permission`
/// parks a gated retry with the same wording, so the
/// `rewrite_refusal_after_approval` prefix match keeps working for
/// both park sites.
pub(crate) fn refusal_message_for_llm(name: &str, reason: &str) -> String {
    format!(
        "Tool \"{name}\" did not run: the user has not approved it yet. The current \
         turn is paused. Do NOT re-call this tool and do NOT call any other tool — \
         wait for the user's next message; the tool will run only if the user \
         approves it then. Reason: {reason}"
    )
}

/// N5 (P0-1): human-visible payload for a sibling tool_call that was
/// never dispatched because an earlier call in the same round paused
/// for approval. Persisted with `decision: "dropped"` so the chat UI
/// re-renders the entry on reload instead of showing a silent gap.
const DROPPED_SIBLING_MESSAGE: &str = "Not dispatched — this round paused for approval of an \
     earlier tool call, so this call was dropped.";

/// Run the tool loop until the LLM stops or we hit `max_rounds`.
///
/// All output is pushed into `tx` as either verbatim upstream SSE
/// bytes or locally synthesised `event: tool_call` /
/// `event: tool_result` frames. The function exits when the
/// conversation is complete (LLM emits `finish_reason: "stop"`) or
/// when an unrecoverable error occurs; either way, `tx` is dropped
/// before return so the axum body stream terminates cleanly.
///
/// `first_stream` is the body stream of the upstream response that
/// `chat_completions` already opened for round 0; round 1+ reuse the
/// shared `http` client and open their own connection.
///
/// `chat_session_id` is the browser-supplied session id (read from
/// `X-Chat-Session-Id`). Threaded into the per-round `UserContext`
/// so session-scoped agents (`read_document`) can find their rows.
/// `None` for direct curl callers and for sessions that did not
/// send the header.
///
/// `user_id` is the authenticated user id from `AuthUser`
/// (SEV 2 fix). Threaded into the per-round `UserContext` so
/// per-user agents (`read_document`) can scope their queries.
///
/// `resolver` is the per-user credential resolver wrapped as
/// `Arc<dyn SecretSource>` (the server's `ResolverSecretSource`
/// adapts `CredentialResolver`). Wired into the per-round
/// `UserContext` so per-user agents that read `ctx.secret(...)`
/// (`caldav_list_events`, `x_timeline`, …) actually hit the
/// vault. `None` on the anonymous / `auth.enabled = false`
/// path; per-user agents then surface `CredentialsMissing`
/// without touching the DB, which is the right behaviour on
/// that trust boundary.
///
/// `permission_store` carries the per-session pending approvals and
/// session-wide overrides; the tool loop pushes a `PendingApproval`
/// on every `NeedsConfirmation` and consults the override set
/// before calling `Agent::requires_confirmation` so the
/// `[APPROVE_ALWAYS:...]` sentinel can skip the confirmation card
/// for subsequent calls of the same tool in the same session.
///
/// `max_rounds` is the maximum number of tool-call rounds a
/// single user turn may trigger before the proxy bails out and
/// surfaces an error bubble. This is purely a runaway guard for
/// agent loops — it has nothing to do with the LLM's reasoning
/// length, which is bounded by `max_auto_continues`.
///
/// `max_auto_continues` is the maximum number of auto-continue
/// rounds the loop appends when the upstream emits
/// `finish_reason: "length"` while still in the reasoning
/// phase of a reasoning-capable model (qwen3.5 with reasoning
/// on, DeepSeek-R1, o1/o3, …). Each round asks the model to
/// "continue from where you left off and produce the visible
/// answer now" without re-emitting the prior reasoning
/// (already streamed verbatim to the client via SSE). The
/// default of `32` is generous — a long question rarely needs
/// more than a handful of truncations on upstreams with a
/// sane `num_ctx`; raise the cap for providers with a small
/// fixed context window. Set to `0` to disable the heuristic
/// (the loop then closes the stream on truncation). See
/// `docs/llm-configuration.md` for the full contract.
/// Hints surfaced to the user when the prompt does not fit the window.
const CONTEXT_EXCEEDED_HINTS: &[&str] = &[
    "Start a new chat, or shorten the conversation.",
    "Raise the context window: `ollama_num_ctx` / `LLM_OLLAMA_NUM_CTX` / `OLLAMA_CONTEXT_LENGTH`.",
    "Or switch to a model with a larger context window.",
];

/// Opening fence of the todo re-injection block. Doubles as the "already injected" marker the summary
/// funnels check before appending a second copy.
const TODO_BLOCK_MARKER: &str = "<todo_list source=\"todo_write\">";

/// Max todo items the re-injection block carries verbatim; longer
/// lists are truncated (in_progress first, then pending, then
/// completed) with a `… N more` count line.
const TODO_BLOCK_MAX_ITEMS: usize = 10;

/// The fenced block carrying the session's current todo list
/// or `None`
/// when the store is unwired, no session is bound, or the list is
/// empty/cleared.
///
/// The block is the model's bounded "where was I" signal after a
/// compaction dropped the region that carried the last `todo_write`
/// result. Lists longer than [`TODO_BLOCK_MAX_ITEMS`] are truncated
/// to the most relevant items — `in_progress` first, then `pending`,
/// then `completed`, original relative order preserved within each
/// rank (a stable sort) — with a `… N more` count line.
pub(crate) fn todo_reinjection_block(
    store: Option<&Arc<TodoStore>>,
    user_id: uuid::Uuid,
    chat_session_id: Option<uuid::Uuid>,
) -> Option<String> {
    let store = store?;
    let sid = chat_session_id?;
    // The store key is the authenticated `(user, session)` pair — the
    // session id alone comes from the client header, so the user id
    // is what stops a replayed foreign header from surfacing another
    // user's list (see the `todo_store` module docs).
    let todos = store.read(user_id, sid)?;
    if todos.items.is_empty() {
        return None;
    }
    let total = todos.items.len();
    let completed = todos
        .items
        .iter()
        .filter(|i| i.status == TodoStatus::Completed)
        .count();
    let mut ranked = todos.items;
    if total > TODO_BLOCK_MAX_ITEMS {
        // Only the truncated view is rank-ordered (in_progress first,
        // then pending, then completed); a list under the cap keeps
        // the model's own writing order — the plan's example block
        // shows exactly that.
        ranked.sort_by_key(|i| match i.status {
            TodoStatus::InProgress => 0u8,
            TodoStatus::Pending => 1,
            TodoStatus::Completed => 2,
        });
    }
    let shown = ranked.len().min(TODO_BLOCK_MAX_ITEMS);
    let mut lines: Vec<String> = Vec::with_capacity(shown + 2);
    lines.push(TODO_BLOCK_MARKER.to_string());
    for item in &ranked[..shown] {
        lines.push(format!("- [{}] {}", item.status.as_str(), item.content));
    }
    if total > shown {
        lines.push(format!("… {} more", total - shown));
    }
    lines.push(format!("Progress: {completed}/{total} completed"));
    lines.push("</todo_list>".to_string());
    Some(lines.join("\n"))
}

/// Append the re-injection block to a compaction summary unless the
/// history already carries one (the pre-send shrink funnel injects a
/// standalone block at the head of the system region, which survives
/// the rewrite — appending a second copy would duplicate it).
fn summary_with_todos(summary: String, messages: &[Value], block: Option<String>) -> String {
    match block {
        Some(block) => {
            let already = messages.iter().any(|m| {
                m.get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains(TODO_BLOCK_MARKER))
            });
            if already {
                summary
            } else {
                format!("{summary}\n\n{block}")
            }
        }
        None => summary,
    }
}

/// Inject the re-injection block as a standalone system message right
/// after the leading system run (used by [`pre_send_shrink`], which
/// has no summary message to append to). The block stays inside the
/// head system region, so `split_units` counts it as a system message
/// from then on (never dropped by a later shrink) and the L7 store
/// rebuild preserves it with the other head blocks.
fn inject_todo_block_after_head(body: &mut Value, block: &str) {
    let Some(messages) = body.get("messages").and_then(Value::as_array).cloned() else {
        return;
    };
    let sys = messages
        .iter()
        .take_while(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .count();
    let mut out: Vec<Value> = Vec::with_capacity(messages.len() + 1);
    out.extend(messages[..sys].iter().cloned());
    out.push(json!({ "role": "system", "content": block }));
    out.extend(messages[sys..].iter().cloned());
    body["messages"] = Value::Array(out);
}

/// Build the PM2 digest hook context for a compaction funnel (plan
/// 1797586592010 §5.2): `Some` only when the user, the resolved
/// project key, the writer port, and the auth DB are all present —
/// the writer is `None` under the operator kill switch, and the
/// per-user `memory_enabled` opt-in is re-checked inside
/// `persist_compaction` at write time (a missing preferences row
/// reads as off,  default).
fn compaction_digest_hooks<'a>(
    project_key: Option<&'a str>,
    writer: Option<&'a Arc<dyn crate::session_digests::SessionDigestWriter>>,
    db: Option<&'a nagent_db::Db>,
    user_id: uuid::Uuid,
) -> Option<crate::llm::compaction::CompactionDigestHooks<'a>> {
    if user_id == uuid::Uuid::nil() {
        return None;
    }
    let project_key = project_key?;
    let writer = writer?;
    let db = db?;
    Some(crate::llm::compaction::CompactionDigestHooks {
        user_id,
        project_key,
        writer: writer.as_ref(),
        db,
    })
}

/// One tool outcome awaiting persistence. `content_full` is what streamed
/// to the UI, `content_llm` is what entered the prompt. `decision` is
/// the N5 dropped-sibling marker: `None` for a call
/// that ran or was refused normally, `Some("dropped")` for a sibling
/// never dispatched because an earlier call in the round paused.
struct ToolEventDraft<'a> {
    tool_call_id: &'a str,
    name: &'a str,
    ok: bool,
    content_full: &'a str,
    content_llm: &'a str,
    duration_ms: Option<u64>,
    decision: Option<&'a str>,
}

/// Best-effort persistence of one tool result into `chat_tool_events`
///. Failures are logged, never fail the turn; without
/// a bound session the event is dropped (the UI still saw it live over
/// SSE).
async fn persist_tool_event(
    store: &Option<nagent_db::chat_tool_events::ScopedChatToolEvents>,
    chat_session_id: Option<uuid::Uuid>,
    draft: ToolEventDraft<'_>,
) {
    let (Some(store), Some(sid)) = (store, chat_session_id) else {
        return;
    };
    let ev = nagent_db::chat_tool_events::NewToolEvent {
        id: uuid::Uuid::new_v4(),
        tool_call_id: draft.tool_call_id.to_string(),
        name: draft.name.to_string(),
        ok: draft.ok,
        content_full: draft.content_full.to_string(),
        content_llm: draft.content_llm.to_string(),
        duration_ms: draft.duration_ms.map(|ms| ms as i64),
        decision: draft.decision.map(|d| d.to_string()),
    };
    if let Err(e) = store.append(sid, ev).await {
        warn!(error = %e, "tool loop: failed to persist tool event");
    }
}

fn body_messages(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// the result of one concurrent
/// dispatch task. The `payload` is the full tool output (`[error] …`
/// on failure) — the same string the sequential loop streamed and
/// persisted.
struct DispatchOutcome {
    ok: bool,
    payload: String,
    duration_ms: u64,
}

/// One classified call of a round. Phase A (sequential, in the
/// model's call order) decides the kind and spawns the dispatches;
/// phase B/C consume the entries in that same order so the upstream
/// sees the identical `assistant{tool_calls} + tool{results}`
/// sequence and the reload replay stays deterministic.
struct RoundCall {
    /// The `tool_call` id every result frame / persisted row keys on.
    id: String,
    kind: RoundCallKind,
    /// The spawn handle for a `Dispatch` kind (`None` otherwise).
    handle: Option<tokio::task::JoinHandle<DispatchOutcome>>,
}

enum RoundCallKind {
    /// A synthetic error answered without dispatching an agent. The
    /// `tool_call` frame was already emitted during classification
    /// for the kinds that get one (search-loop block, unknown agent);
    /// the name-less and plan-mode refusals answer with the result
    /// frame alone, mirroring the pre-P1-1 wire shape.
    Immediate {
        name: String,
        payload: String,
        /// Debug-log extras emitted with the result frame.
        debug: Option<ImmediateDebug>,
    },
    /// Dispatchable: the agent ran concurrently with the round's
    /// other independent calls.
    Dispatch {
        name: String,
        /// `search_tools` arguments captured before the task moved
        /// them, for the result debug event.
        search_query: Option<Value>,
        search_top_k: Option<Value>,
    },
    /// The first call that needs confirmation: the round parks here
    /// and the calls after it are dropped (N5), never dispatched.
    Gate {
        name: String,
        args: Value,
        reason: String,
        /// `agent.allow_permanent_override()` — whether the approval
        /// card offers the "Toujours autoriser" button.
        permanent_allowed: bool,
    },
}

/// Debug-log extras for an [`RoundCallKind::Immediate`] call.
enum ImmediateDebug {
    /// The search-loop hard block (`search_tools` dispatched past
    /// `MAX_CONSECUTIVE_SEARCH_ROUNDS`).
    SearchBlocked { query: Value, top_k: Value },
    /// A stale / unknown tool name — the suggestions sent back to the
    /// model so it can self-correct.
    UnknownAgent { suggestions: Vec<String> },
    /// Argument validation failed before dispatch (plan P1-7). The
    /// summary is the bounded, redacted message sent back to the
    /// model — no raw argument values or schema dumps (AGENTS.md §6).
    InvalidArgs { summary: String },
}

/// Bundled inputs for [`run_tool_loop`]. The tool loop used to take ~29
/// positional parameters, which made the single call site
/// (`llm::proxy::chat_completions`) easy to mis-order and hard to
/// read. Grouping them into one documented struct keeps the call site
/// self-describing; [`run_tool_loop`] destructures it back into the
/// same local names on entry, so the loop body is unchanged.
#[allow(clippy::struct_field_names)]
pub(crate) struct ToolLoopCtx {
    /// Shared upstream HTTP client (connection pool reused across
    /// rounds).
    pub http: reqwest::Client,
    /// Upstream auth headers forwarded on every round.
    pub headers: reqwest::header::HeaderMap,
    /// Upstream `/v1/chat/completions` URL.
    pub url: String,
    /// The request body as adapted for round 0.
    pub initial_body: Value,
    /// Resolved `[llm]` config — the loop re-applies
    /// `provider::adapt_request_body` on the outgoing body before every
    /// round it opens itself, so round 1+ carry the same provider-shaped
    /// body as round 0 (which the proxy already adapted).
    pub llm_cfg: Arc<LlmConfig>,
    /// The agent registry; `None`/empty falls back to an empty registry.
    pub agents: Option<AgentRegistry>,
    /// Hard cap on tool rounds.
    pub max_rounds: u32,
    /// Hard cap on auto-continues.
    pub max_auto_continues: u32,
    /// Per-round idle timeout.
    pub idle_timeout: Duration,
    /// SSE frame sink for the streaming response.
    pub tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    /// The round-0 upstream byte stream (already opened by the proxy).
    pub first_stream: UpstreamByteStream,
    /// Chat-session id when the request is session-bound.
    pub chat_session_id: Option<uuid::Uuid>,
    /// Calling user.
    pub user_id: uuid::Uuid,
    /// Per-user credential resolver for the per-round `UserContext`.
    pub resolver: Option<Arc<dyn SecretSource>>,
    /// Per-user long-term memory source.
    pub memory_source: Option<Arc<dyn MemorySource>>,
    /// Per-project learned-memory source + the resolved `project_key`,
    /// attached to every per-round
    /// `UserContext` so the `project_memory_*` / `project_recall` agents
    /// can run. `None` source = killed; `None` key = no sandbox attached
    /// / memory off — the agents then fail closed.
    pub project_memory_source: Option<Arc<dyn nagent_agents::agents::ProjectMemorySource>>,
    pub project_key: Option<String>,
    /// PM2 session-digest writer port (plan 1797586592010 §5.1): the
    /// compaction funnels upsert the session's automatic digest through
    /// it after a summary persists. `None` under the same kill-switch
    /// gating as `project_memory_source` — the funnels then skip the
    /// digest write (fail-open).
    pub session_digest_writer: Option<Arc<dyn crate::session_digests::SessionDigestWriter>>,
    /// Per-user skills source.
    pub skill_source: Option<Arc<dyn nagent_agents::agents::SkillSource>>,
    /// Persistent reminder store + in-memory timer source, attached to
    /// every per-round `UserContext` so the
    /// `reminder_*` / `timer_*` agents can run. `None` when
    /// `[reminders].enabled = false` or no auth DB — the agents then
    /// fail closed.
    pub reminder_source: Option<Arc<dyn nagent_agents::agents::ReminderSource>>,
    pub timer_source: Option<Arc<dyn nagent_agents::agents::TimerSource>>,
    /// Per-request subtask LLM runner: the `task_spawn` agent's nested loop completes
    /// against the caller's resolved upstream. Attached to every
    /// per-round `UserContext`; `None` would make the agent fail
    /// closed (never expected on this path — the proxy always builds
    /// one after provider resolution).
    pub subtask_llm: Option<Arc<dyn nagent_agents::agents::SubtaskLlmSource>>,
    /// Per-spawn subtask model resolver (selection ladder + operator
    /// allowlist), attached to every per-round `UserContext` next to
    /// the parent runner.
    pub subtask_resolver: Option<Arc<dyn nagent_agents::agents::SubtaskLlmResolver>>,
    /// Process-shared in-memory todo store. Read after every compaction funnel to
    /// re-inject the session's current checklist (the model's
    /// bounded "where was I" signal); the `todo_write` agent holds
    /// the same `Arc`.
    pub todo_store: Option<Arc<TodoStore>>,
    /// In-memory permission/confirmation store for the approval flow.
    pub permission_store: PermissionStore,
    /// Auth DB for permanent tool grants; `None` on the trust boundary.
    pub tool_perms: Option<nagent_db::Db>,
    /// BM25 tool router for per-round pre-selection.
    pub tools_router: Option<Arc<ToolsRouter>>,
    /// Per-session discovered-tools store.
    pub discovered_tools: Option<DiscoveredTools>,
    /// Active dev sandbox for this request (resolved server-side).
    pub sandbox: Option<SandboxAttachment>,
    /// the `[sandboxes]` verify
    /// command run after a write round in a sandbox session, fed back
    /// as a bounded observation (max 1 auto-run per turn). `None` when
    /// the hook is off or no sandbox is attached.
    pub verify_command: Option<String>,
    /// Chat-session worktree lifecycle for the `local_git_worktree`
    /// tool. `None` when `[sandboxes]`
    /// is off or no auth DB is wired — the tool then fails closed.
    pub chat_worktrees: Option<Arc<dyn nagent_agents::agents::ChatWorktreeSource>>,
    /// Spec-first-loop document source for the `spec_write` tool.
    /// `None` when `[specs]` is off or the
    /// sandboxes/auth subsystems are off — the tool fails closed.
    pub specs: Option<Arc<dyn nagent_agents::agents::SpecSource>>,
    /// Plan/Act mode: when true the tool
    /// surface is filtered to `PLAN_MODE_TOOLS` on every round and
    /// dispatch rejects anything outside that set with a tool error.
    pub plan_mode: bool,
    /// Sandbox root whose chat worktree (of `chat_session_id`) is
    /// checkpointed before each write round.
    /// `None` when the session owns no worktree or no sandbox is
    /// attached — no checkpoints, no restore points.
    pub checkpoint_root: Option<std::path::PathBuf>,
    /// Optional JSONL tool-call debug log sink.
    pub tool_debug_log: Option<Arc<ToolDebugLog>>,
    /// Scoped chat-messages writer for turn persistence.
    pub chat_messages: Option<nagent_db::chat_messages::ScopedChatMessages>,
    /// Scoped chat-tool-events writer for the persisted tool trace.
    pub chat_tool_events: Option<nagent_db::chat_tool_events::ScopedChatToolEvents>,
    /// Scoped compaction-summary store. Every compaction funnel persists its raw
    /// summary + covered-through marker here so the next turn's
    /// rebuild starts from the summary instead of re-summarizing the
    /// ever-growing older set from raw. `None` when no auth DB is
    /// wired — the funnels then stay wire-only (the pre-P0-1
    /// behaviour).
    pub chat_compactions: Option<nagent_db::chat_compactions::ScopedChatCompactions>,
    /// Scoped turn-timeline blocks (chat turn timeline UI, phase 4,
    ///). The loop writes the ordered
    /// `reasoning` / `text` / `tool` sequence of the final assistant
    /// message after persisting it, so a reload renders the
    /// inter-tool narration exactly as the live stream showed it.
    /// `None` when no auth DB is wired — the turn then lives in the
    /// legacy `content` / `reasoning` columns only.
    pub chat_blocks: Option<nagent_db::chat_message_blocks::ScopedChatMessageBlocks>,
    /// One-shot history-compaction request set.
    pub compact_requests: crate::state::CompactRequests,
}

/// Exponential backoff for the round-open retry loop (AR2): retry
/// `attempt` (1-based) waits `base_ms * 2^(attempt-1)` — 500, 1000,
/// 2000, … for the default base. Saturating so a misconfigured base
/// can never overflow.
fn retry_backoff_for(base_ms: u64, attempt: u32) -> u64 {
    base_ms.saturating_mul(2u64.saturating_pow(attempt.saturating_sub(1)))
}

/// POST the round body to the upstream `/v1/chat/completions`,
/// retrying retryable round-open failures with exponential backoff
/// (AR2 graceful degradation).
///
/// A failure is retryable when the round never produced a token:
/// connection-level errors (refused / timeout / DNS) and 5xx / 429
/// responses. 4xx responses (except 429) are the upstream rejecting
/// the request itself — retrying would just burn the quota — and
/// mid-stream failures are handled by the round's stream drain, not
/// here. When the attempts run out the last outcome is returned
/// verbatim so the existing error paths (debug event + SSE error
/// frame) stay in charge.
async fn post_round_with_retry(
    http: &reqwest::Client,
    url: &str,
    headers: &reqwest::header::HeaderMap,
    body: &str,
    max_retries: u32,
    retry_backoff_ms: u64,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut attempt: u32 = 0;
    loop {
        let result = http
            .post(url)
            .headers(headers.clone())
            .body(body.to_string())
            .send()
            .await;
        match result {
            Ok(resp) => {
                let status = resp.status().as_u16();
                // Retryable: 5xx, 429. Not retryable: 4xx (except 429).
                let retryable = status >= 500 || status == 429;
                if retryable && attempt < max_retries {
                    attempt += 1;
                    let backoff = retry_backoff_for(retry_backoff_ms, attempt);
                    warn!(
                        status,
                        attempt,
                        max_retries,
                        backoff_ms = backoff,
                        "upstream retryable error, backing off before retry"
                    );
                    tokio::time::sleep(Duration::from_millis(backoff)).await;
                    continue;
                }
                return Ok(resp);
            }
            Err(e) => {
                // Connection-level errors are retryable.
                if attempt < max_retries {
                    attempt += 1;
                    let backoff = retry_backoff_for(retry_backoff_ms, attempt);
                    warn!(
                        error = %e,
                        attempt,
                        max_retries,
                        backoff_ms = backoff,
                        "upstream connect error, backing off before retry"
                    );
                    tokio::time::sleep(Duration::from_millis(backoff)).await;
                    continue;
                }
                return Err(e);
            }
        }
    }
}

pub(crate) async fn run_tool_loop(ctx: ToolLoopCtx) {
    let ToolLoopCtx {
        http,
        headers,
        url,
        initial_body,
        llm_cfg,
        agents,
        max_rounds,
        max_auto_continues,
        idle_timeout,
        tx,
        first_stream,
        chat_session_id,
        user_id,
        resolver,
        memory_source,
        project_memory_source,
        project_key,
        session_digest_writer,
        skill_source,
        reminder_source,
        timer_source,
        subtask_llm,
        subtask_resolver,
        todo_store,
        permission_store,
        tool_perms,
        tools_router,
        discovered_tools,
        sandbox,
        verify_command,
        chat_worktrees,
        specs,
        plan_mode,
        checkpoint_root,
        tool_debug_log,
        chat_messages,
        chat_tool_events,
        chat_compactions,
        chat_blocks,
        compact_requests,
    } = ctx;
    let agents = agents.unwrap_or_else(AgentRegistry::empty);
    let permanent_grants: std::collections::HashSet<String> = match &tool_perms {
        Some(db) if user_id != uuid::Uuid::nil() => db
            .for_user(user_id)
            .tool_permissions()
            .list()
            .await
            .map(|rows| rows.into_iter().map(|r| r.tool_name).collect())
            .unwrap_or_else(|e| {
                warn!(error = %e, "tool loop: permanent tool permissions load failed; treating as empty");
                std::collections::HashSet::new()
            }),
        _ => std::collections::HashSet::new(),
    };
    let pinned: &[&str] = if sandbox.is_some() {
        SANDBOX_PINNED_LOCAL_TOOLS
    } else {
        &[]
    };
    let mut body = initial_body;
    // Provider-aware body adaptation (ollama `options.*` vs. generic
    // `max_tokens` + `options` stripping). The proxy already ran this
    // on round 0's body; re-applying here is idempotent and keeps the
    // loop correct even when a future caller hands it an unadapted
    // body.
    adapt_request_body(&mut body, &llm_cfg);
    // Plan/Act mode: round 0's body arrives
    // already filtered by the proxy; rounds 1+ are filtered right
    // after the rebuild below.
    if plan_mode {
        filter_tools_for_plan_mode(&mut body);
    }
    let mut tool_round: u32 = 0;
    let mut auto_continue_count: u32 = 0;
    let mut search_only_streak: u32 = 0;
    let mut search_blocked = false;
    // the post-write verify hook
    // auto-runs at most once per turn (the "write batch" budget) so a
    // looping write never spawns an endless verify cascade.
    let mut verify_auto_run = false;
    let mut current_stream: Option<UpstreamByteStream> = Some(first_stream);
    // Context-window management. The window is resolved once per
    // request: it cannot change mid-conversation, and probing costs an
    // HTTP round-trip. `None` disables both the compaction heuristic
    // and the `pct` field of the usage event.
    let context_window = if llm_cfg.auto_compact || llm_cfg.context_usage_in_ui {
        resolve_context_window(
            body.get("model").and_then(Value::as_str).unwrap_or(""),
            &llm_cfg,
            &http,
        )
        .await
    } else {
        None
    };
    let budget = Budget {
        keep_last: llm_cfg.context_keep_last_messages as usize,
    };
    let mut compactions_this_turn: u32 = 0;
    let mut context_retries_left: u32 = llm_cfg.max_context_retries;
    // Visible text of every round of THIS turn, concatenated in order —
    // exactly what the browser bubble accumulates from the SSE deltas.
    // Persisted as the assistant message; using only the last round's
    // text truncated the beginning of multi-round answers on reload.
    let mut turn_assistant_text = String::new();
    let mut round_texts: Vec<String> = Vec::new();
    // Tool-call ids dispatched per round — parallel to `round_texts`.
    // The persisted turn timeline interleaves a `tool` block after
    // the text block of the round that dispatched the call.
    let mut round_tool_calls: Vec<Vec<String>> = Vec::new();
    // `delta.reasoning` trace of every round of this turn, in order —
    // persisted with the assistant message so a reload keeps the
    // reasoning pill for reasoning-channel models. Narration-in-content models fill the same column from
    // `round_texts`; the two are concatenated when both exist.
    let mut reasoning_trace = String::new();
    info!(
        "tool loop: starting (max_rounds={max_rounds}, \
         max_auto_continues={max_auto_continues})"
    );
    loop {
        // Wall-clock start of this round (plan P2-1 X9): the latency
        // meter the chat UI renders next to the context pill. Covers
        // the outgoing request + the upstream generation of this round;
        // tool dispatch of the PREVIOUS round already finished before
        // this iteration began.
        let round_started = std::time::Instant::now();
        let stream = match current_stream.take() {
            Some(s) => s,
            _ => {
                // before the next round's
                // outgoing body leaves the proxy, rebuild `tools=[]`
                // so the router pre-selection + the discovered
                // schema list stay authoritative. We fold in the
                // names of tools the LLM has invoked earlier in the
                // conversation (`messages[*].tool_calls[*]`) as a
                // safety net for the round-after-discovery gap: the
                // store records the name AFTER dispatch, so the
                // `tool_calls[]` history carries the same
                // information for free. The rebuild is a no-op when
                // the router is `None` (agents disabled) or when
                // the body does not carry a `tools` field yet.
                rebuild_tools_for_next_round(
                    &mut body,
                    Some(&agents),
                    tools_router.as_deref(),
                    discovered_tools.as_ref(),
                    chat_session_id,
                    search_blocked,
                    pinned,
                );
                // Plan/Act mode: the rebuild
                // may re-admit write tools (history names, client
                // tools) — re-apply the read-only filter every round.
                if plan_mode {
                    filter_tools_for_plan_mode(&mut body);
                }

                // anthropic providers need the
                // OpenAI-shaped body translated to `/v1/messages` on every
                // round the loop opens itself. The round keeps its
                // request-scoped url/headers; only the translation is
                // shared.
                let wire_body = crate::llm::send::translate(&llm_cfg, &body);
                let upstream = match post_round_with_retry(
                    &http,
                    &url,
                    &headers,
                    &wire_body.to_string(),
                    llm_cfg.max_retries,
                    llm_cfg.retry_backoff_ms,
                )
                .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        if let Some(dbg) = &tool_debug_log {
                            dbg.event(
                                chat_session_id,
                                user_id,
                                Some(tool_round + 1),
                                "request_end",
                                dbg_obj(vec![
                                    ("outcome", json!("upstream_connect_error")),
                                    ("error", json!(format!("{e}"))),
                                ]),
                            );
                        }
                        let _ = tx
                            .send(Err(std::io::Error::other(format!(
                                "upstream connect failed: {e}"
                            ))))
                            .await;
                        return;
                    }
                };
                if !upstream.status().is_success() {
                    let status = StatusCode::from_u16(upstream.status().as_u16())
                        .unwrap_or(StatusCode::BAD_GATEWAY);
                    let error_body = upstream.text().await.unwrap_or_default();
                    warn!(%status, "upstream chat completion failed");
                    if let Some(dbg) = &tool_debug_log {
                        dbg.event(
                            chat_session_id,
                            user_id,
                            Some(tool_round + 1),
                            "request_end",
                            dbg_obj(vec![
                                ("outcome", json!("upstream_http_error")),
                                ("status", json!(status.as_u16())),
                                ("body", json!(&error_body)),
                            ]),
                        );
                    }
                    // The bloat that overflowed the window in rounds 1+
                    // is our own tool output, so we can recover: compact
                    // once, then shrink-drop, then give up with the
                    // typed error. The raw upstream body never reaches
                    // the client (AGENTS.md §6) — only the extracted
                    // message does.
                    if let Some(upstream_message) =
                        crate::llm::client::detect_context_exceeded(status, &error_body)
                    {
                        if context_retries_left > 0 {
                            context_retries_left -= 1;
                            let messages = body_messages(&body);
                            let before_units = split_units(&messages).1.len();
                            let mut recovered = false;
                            if llm_cfg.auto_compact
                                && compactions_this_turn < llm_cfg.max_compactions_per_turn
                                && let Some(to_summarize) = messages_to_summarize(&messages, budget)
                                && let Some(summary) =
                                    summarize_history(&http, &body, &llm_cfg, &to_summarize).await
                                && let Some(rewritten) = compacted_messages(
                                    &messages,
                                    budget,
                                    //
                                    // re-inject the session's todo
                                    // list into the summary so the
                                    // model never loses its working
                                    // plan across compaction.
                                    &summary_with_todos(
                                        summary.clone(),
                                        &messages,
                                        todo_reinjection_block(
                                            todo_store.as_ref(),
                                            user_id,
                                            chat_session_id,
                                        ),
                                    ),
                                )
                            {
                                body["messages"] = Value::Array(rewritten);
                                compactions_this_turn += 1;
                                // persist
                                // the raw summary + covered-through marker
                                // so the next turn's rebuild starts from
                                // the summary. Best effort — a failure
                                // leaves the wire-only compaction of this
                                // turn intact.
                                if let (Some(sid), Some(msgs), Some(events), Some(comps)) = (
                                    chat_session_id,
                                    chat_messages.as_ref(),
                                    chat_tool_events.as_ref(),
                                    chat_compactions.as_ref(),
                                ) {
                                    persist_compaction(
                                        msgs,
                                        events,
                                        comps,
                                        sid,
                                        &messages,
                                        budget,
                                        &summary,
                                        compaction_digest_hooks(
                                            project_key.as_deref(),
                                            session_digest_writer.as_ref(),
                                            tool_perms.as_ref(),
                                            user_id,
                                        ),
                                    )
                                    .await;
                                }
                                recovered = true;
                                let after_units = split_units(&body_messages(&body)).1.len();
                                info!(
                                    before_units,
                                    after_units, "tool loop: reactive compaction after 400"
                                );
                                let _ = tx
                                    .send(Ok(Bytes::from(sse_context_compacted_event(
                                        before_units,
                                        after_units,
                                        None,
                                        context_window,
                                        true,
                                    ))))
                                    .await;
                            }
                            if !recovered {
                                recovered = shrink_history(&mut body, budget);
                                info!(
                                    before_units,
                                    recovered, "tool loop: reactive shrink after 400"
                                );
                            }
                            if recovered {
                                // Reopen the round with the rewritten
                                // history: the next iteration sees
                                // `current_stream == None`.
                                continue;
                            }
                        }
                        let _ = tx
                            .send(Ok(Bytes::from(sse_context_exceeded_event(
                                &upstream_message,
                                CONTEXT_EXCEEDED_HINTS,
                            ))))
                            .await;
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                        return;
                    }
                    let _ = tx
                        .send(Ok(Bytes::from(sse_error_event(
                            "upstream error",
                            &format!("status {status}: {error_body}"),
                        ))))
                        .await;
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    return;
                }
                crate::llm::anthropic::wrap_stream(
                    Box::pin(upstream.bytes_stream()),
                    &llm_cfg,
                    body.get("model").and_then(|m| m.as_str()).unwrap_or(""),
                )
            }
        };

        // per-round debug event — the exact
        // `tools=[]` names sent upstream on this round plus the BM25
        // pre-selection with scores. This is the primary signal for
        // "was the tool even offered to the model" analysis.
        if let Some(dbg) = &tool_debug_log {
            let preselect: Vec<Value> = tools_router
                .as_deref()
                .map(|r| {
                    r.pre_select_scored(&latest_user_message_text(body.get("messages")), 5)
                        .into_iter()
                        .map(|(n, s)| dbg_obj(vec![("name", json!(&n)), ("score", json!(s))]))
                        .collect()
                })
                .unwrap_or_default();
            dbg.event(
                chat_session_id,
                user_id,
                Some(tool_round + 1),
                "round_begin",
                dbg_obj(vec![
                    (
                        "tools",
                        json!(tool_names(body.get("tools").unwrap_or(&Value::Null))),
                    ),
                    ("preselect", json!(preselect)),
                    ("search_only_streak", json!(search_only_streak)),
                    ("search_blocked", json!(search_blocked)),
                ]),
            );
        }

        let outcome = drain_upstream_round(stream, idle_timeout, &tx).await;

        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                if let Some(dbg) = &tool_debug_log {
                    dbg.event(
                        chat_session_id,
                        user_id,
                        Some(tool_round + 1),
                        "request_end",
                        dbg_obj(vec![
                            ("outcome", json!("upstream_read_error")),
                            ("error", json!(format!("{e}"))),
                        ]),
                    );
                }
                let _ = tx
                    .send(Err(std::io::Error::other(format!(
                        "upstream read failed: {e}"
                    ))))
                    .await;
                return;
            }
        };
        turn_assistant_text.push_str(&outcome.assistant_text);
        round_texts.push(outcome.assistant_text.clone());
        round_tool_calls.push(outcome.tool_calls.iter().map(|tc| tc.id.clone()).collect());
        reasoning_trace.push_str(&outcome.reasoning_text);

        // Chat turn timeline UI phase 5: the round-boundary frames —
        // the server's authoritative per-round text, emitted in
        // addition to the streamed deltas. The live bubble commits
        // its text blocks from these, so what it renders and what
        // the persisted `chat_message_blocks` rows carry are the same
        // strings by construction. The `index` is 1-based and matches
        // the `round` field the `tool_call` frames carry. Empty
        // rounds emit nothing (the client keeps its block for the
        // previous round open until a non-empty frame arrives).
        let round_index = round_texts.len() as u32;
        let round_ms = round_started.elapsed().as_millis() as u64;
        if !outcome.reasoning_text.trim().is_empty() {
            let _ = tx
                .send(Ok(Bytes::from(sse_round_event(
                    round_index,
                    "reasoning",
                    &outcome.reasoning_text,
                    round_ms,
                ))))
                .await;
        }
        if !outcome.assistant_text.trim().is_empty() {
            let _ = tx
                .send(Ok(Bytes::from(sse_round_event(
                    round_index,
                    "text",
                    &outcome.assistant_text,
                    round_ms,
                ))))
                .await;
        }

        // what the upstream produced this round —
        // finish_reason, reasoning size, assistant text and every
        // tool_call with its (redacted) arguments.
        if let Some(dbg) = &tool_debug_log {
            dbg.event(
                chat_session_id,
                user_id,
                Some(tool_round + 1),
                "upstream_round_end",
                dbg_obj(vec![
                    ("finish_reason", json!(&outcome.finish_reason)),
                    ("reasoning_chars", json!(outcome.reasoning_chars)),
                    ("assistant_text", json!(&outcome.assistant_text)),
                    (
                        "tool_calls",
                        json!(
                            outcome
                                .tool_calls
                                .iter()
                                .map(|tc| dbg_obj(vec![
                                    ("id", json!(&tc.id)),
                                    ("name", json!(&tc.name)),
                                    ("arguments", json!(&tc.arguments)),
                                ]))
                                .collect::<Vec<_>>()
                        ),
                    ),
                ]),
            );
        }

        // Context-usage indicator. The upstream's own count is
        // authoritative; when it reports none we fall back to a
        // `chars / 4` estimate and flag it so the UI renders "~".
        let (prompt_tokens, estimated) = match outcome.prompt_tokens {
            Some(t) => (t, false),
            None => (estimate_prompt_tokens(&body["messages"]), true),
        };
        if llm_cfg.context_usage_in_ui {
            let _ = tx
                .send(Ok(Bytes::from(sse_context_usage_event(
                    prompt_tokens,
                    outcome.completion_tokens,
                    context_window,
                    estimated,
                    llm_cfg.context_warn_pct,
                ))))
                .await;
        }

        // Proactive compaction: the NEXT round would land at or above
        // the configured share of the window, so summarize the older
        // units now instead of waiting for the upstream to reject it.
        // A session flagged by `POST …/compact` forces one compaction
        // regardless of the ratio (the context pill's one-click action).
        let force_compact = chat_session_id.is_some_and(|sid| {
            compact_requests
                .lock()
                .map(|mut set| set.remove(&sid))
                .unwrap_or(false)
        });
        if llm_cfg.auto_compact
            && compactions_this_turn < llm_cfg.max_compactions_per_turn
            && let Some(window) = context_window
            && window > 0
            && (force_compact
                || (!estimated
                    && prompt_tokens * 100 >= (llm_cfg.auto_compact_threshold_pct as u64) * window))
        {
            let messages = body_messages(&body);
            let before_units = split_units(&messages).1.len();
            if let Some(to_summarize) = messages_to_summarize(&messages, budget)
                && let Some(summary) =
                    summarize_history(&http, &body, &llm_cfg, &to_summarize).await
                && let Some(rewritten) = compacted_messages(
                    &messages,
                    budget,
                    // re-inject the
                    // session's todo list into the summary (this also
                    // covers the manual `/compact` path — the session
                    // flag forces the compaction through this same
                    // funnel).
                    &summary_with_todos(
                        summary.clone(),
                        &messages,
                        todo_reinjection_block(todo_store.as_ref(), user_id, chat_session_id),
                    ),
                )
            {
                body["messages"] = Value::Array(rewritten);
                compactions_this_turn += 1;
                // persist the raw
                // summary + covered-through marker so
                // the next turn's rebuild starts from the summary —
                // the per-turn summarize cost stops growing with the
                // session length. Best effort: a failure leaves the
                // wire-only compaction of this turn intact.
                if let (Some(sid), Some(msgs), Some(events), Some(comps)) = (
                    chat_session_id,
                    chat_messages.as_ref(),
                    chat_tool_events.as_ref(),
                    chat_compactions.as_ref(),
                ) {
                    persist_compaction(
                        msgs,
                        events,
                        comps,
                        sid,
                        &messages,
                        budget,
                        &summary,
                        compaction_digest_hooks(
                            project_key.as_deref(),
                            session_digest_writer.as_ref(),
                            tool_perms.as_ref(),
                            user_id,
                        ),
                    )
                    .await;
                }
                let after_units = split_units(&body_messages(&body)).1.len();
                info!(
                    before_units,
                    after_units,
                    prompt_tokens,
                    window,
                    "tool loop: proactive compaction at threshold"
                );
                let _ = tx
                    .send(Ok(Bytes::from(sse_context_compacted_event(
                        before_units,
                        after_units,
                        Some(prompt_tokens),
                        context_window,
                        true,
                    ))))
                    .await;
            } else {
                debug!(
                    before_units,
                    prompt_tokens, window, "tool loop: proactive compaction skipped"
                );
            }
        }

        if outcome.tool_calls.is_empty() {
            // Diagnostic snapshot of the round's outcome. Helps
            // operators tell apart "model is actively reasoning and
            // hits the token cap" (large `reasoning_chars`, empty
            // `assistant_text_len`, `finish_reason=length`) from
            // "model finished cleanly" (`finish_reason=stop`,
            // visible text) and from "model produced some visible
            // text and ran out of tokens mid-sentence" (non-zero
            // `assistant_text_len`, `finish_reason=length`). The
            // first pattern is the auto-continue trigger; the others
            // are clean exits.
            let assistant_text_len = outcome.assistant_text.chars().count();
            let sample: String = outcome.assistant_text.chars().take(200).collect();
            let fr = outcome.finish_reason.as_deref().unwrap_or("none");
            info!(
                tool_round,
                auto_continue_count,
                finish_reason = fr,
                assistant_text_len,
                reasoning_chars = outcome.reasoning_chars,
                "tool loop: round outcome (no tool_calls)"
            );
            if !sample.is_empty() {
                tracing::debug!(
                    tool_round,
                    auto_continue_count,
                    assistant_text_sample = %sample,
                    "tool loop: round outcome assistant_text sample"
                );
            }
            // Reasoning-only truncation auto-continue. Reasoning
            // models (qwen3.5 with reasoning on, DeepSeek-R1,
            // o1/o3, …) stream `delta.reasoning` first and can
            // hit the upstream's per-request token cap before
            // emitting any `delta.content`. The upstream surfaces
            // this as `finish_reason: "length"` with an empty
            // `delta.content`. Without intervention, the user
            // would see an empty assistant turn despite the
            // model having thought for thousands of tokens. We
            // detect the pattern
            //   `finish_reason == "length"`
            //       && `assistant_text.is_empty()`
            // and append a "please continue" user message to the
            // conversation; the new round asks the model to
            // finish the answer without re-emitting the prior
            // reasoning (already streamed verbatim to the
            // client). The upstream's per-request cap is the
            // real bound on how much the model can produce in
            // one round — see `docs/llm-configuration.md` for
            // how to bump `num_ctx` (Ollama) or `-c` (llama-
            // server) so this fallback rarely fires in practice.
            let is_reasoning_truncation = outcome.finish_reason.as_deref() == Some("length")
                && outcome.assistant_text.is_empty();
            if is_reasoning_truncation && max_auto_continues > 0 {
                if auto_continue_count >= max_auto_continues {
                    // We tried to auto-continue up to the cap and the
                    // model still came back with reasoning-only
                    // truncation. The reasoning text already
                    // streamed to the client stays visible in the
                    // chat UI's `<details>` block; surface a clear
                    // SSE `error` event so the chat UI can render a
                    // friendly bubble instead of leaving the user
                    // waiting on an empty assistant turn.
                    warn!(
                        auto_continue_count,
                        max_auto_continues,
                        reasoning_chars = outcome.reasoning_chars,
                        "tool loop: max auto-continues reached on reasoning truncation; \
                         surfacing error to client"
                    );
                    let _ = tx
                        .send(Ok(Bytes::from(sse_error_event(
                            "thinking truncated",
                            &format!(
                                "the model kept reasoning after {max_auto_continues} \
                                 auto-continues without producing an answer; \
                                 try a shorter question or a different model"
                            ),
                        ))))
                        .await;
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    return;
                }
                auto_continue_count += 1;
                info!(
                    auto_continue_count,
                    max_auto_continues,
                    reasoning_chars = outcome.reasoning_chars,
                    "tool loop: length-truncated with reasoning only; auto-continuing",
                );
                // Append the partial assistant turn + a "continue"
                // user message. We deliberately do NOT preserve the
                // reasoning text in the assistant message — most
                // models repeat it verbatim if we do, doubling the
                // token cost of the next round. The reasoning stays
                // visible to the user via the `<details>` block in
                // the chat UI; the LLM does not need it back.
                let assistant_partial = json!({
                    "role": "assistant",
                    "content": "",
                });
                let continue_user = json!({
                    "role": "user",
                    "content":
                        "Your previous response was cut off while you were still \
                         reasoning (no answer reached the user). Please continue \
                         from where you left off and produce the visible answer now. \
                         Do not repeat the reasoning you already did; just finish the \
                         response."
                });
                if let Some(messages) = body
                    .as_object_mut()
                    .and_then(|o| o.get_mut("messages"))
                    .and_then(|m| m.as_array_mut())
                {
                    messages.push(assistant_partial);
                    messages.push(continue_user);
                }
                current_stream = None;
                continue;
            }
            info!(
                tool_round,
                auto_continue_count,
                finish_reason = outcome.finish_reason.as_deref().unwrap_or("none"),
                assistant_text_len,
                reasoning_chars = outcome.reasoning_chars,
                "tool loop: conversation complete (no tool_calls)"
            );
            if let Some(dbg) = &tool_debug_log {
                dbg.event(
                    chat_session_id,
                    user_id,
                    Some(tool_round),
                    "request_end",
                    dbg_obj(vec![
                        ("outcome", json!("complete")),
                        ("tool_rounds", json!(tool_round)),
                        ("auto_continues", json!(auto_continue_count)),
                        ("finish_reason", json!(&outcome.finish_reason)),
                    ]),
                );
            }
            // persist the final
            // assistant message server-side before closing the
            // stream. The loop runs in a detached task, so this
            // write lands even if the browser already disconnected.
            if let (Some(sid), Some(scoped)) = (chat_session_id, chat_messages.as_ref()) {
                let model = body
                    .get("model")
                    .and_then(|m| m.as_str())
                    .map(str::to_string);
                let (content, reasoning) =
                    split_persisted_turn(&round_texts, &turn_assistant_text, &reasoning_trace);
                let msg = nagent_db::chat_messages::NewMessage {
                    id: uuid::Uuid::new_v4(),
                    role: "assistant".to_string(),
                    content,
                    model,
                    reasoning,
                    tool_calls: None,
                };
                match scoped.append_or_get(sid, msg).await {
                    Ok(rec) => {
                        // Chat turn timeline UI phase 4: persist the
                        // ordered block timeline of this turn.
                        // Best effort — a failure leaves the legacy
                        // `content` / `reasoning` columns as the
                        // reload source (the client synthesises).
                        if let Some(blocks_store) = chat_blocks.as_ref() {
                            let blocks = build_turn_blocks(
                                &reasoning_trace,
                                &round_texts,
                                &round_tool_calls,
                            );
                            if !blocks.is_empty()
                                && let Err(e) =
                                    blocks_store.replace_for_message(sid, rec.id, &blocks).await
                            {
                                warn!(
                                    error = %e,
                                    "tool loop: failed to persist turn blocks"
                                );
                            }
                        }
                        let _ = tx
                            .send(Ok(Bytes::from(sse_message_saved_event(
                                &rec.id.to_string(),
                            ))))
                            .await;
                    }
                    Err(e) => {
                        warn!(error = %e, "tool loop: failed to persist assistant message");
                    }
                }
            }
            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
            return;
        }
        tool_round += 1;
        if tool_round > max_rounds {
            if let Some(dbg) = &tool_debug_log {
                dbg.event(
                    chat_session_id,
                    user_id,
                    Some(tool_round),
                    "request_end",
                    dbg_obj(vec![
                        ("outcome", json!("max_rounds_exceeded")),
                        ("max_rounds", json!(max_rounds)),
                    ]),
                );
            }
            let _ = tx
                .send(Ok(Bytes::from(sse_error_event(
                    "agent loop exceeded",
                    &format!("max tool rounds ({max_rounds}) reached"),
                ))))
                .await;
            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
            return;
        }
        let round_tool_names: Vec<Option<String>> = outcome
            .tool_calls
            .iter()
            .map(|tc| tc.name.clone())
            .collect();
        if round_is_search_only(&round_tool_names) {
            search_only_streak += 1;
        } else {
            search_only_streak = 0;
        }
        search_blocked = search_only_streak >= MAX_CONSECUTIVE_SEARCH_ROUNDS;
        if let Some(dbg) = &tool_debug_log
            && search_blocked
        {
            dbg.event(
                chat_session_id,
                user_id,
                Some(tool_round),
                "guard",
                dbg_obj(vec![
                    ("kind", json!("search_tools_hard_block")),
                    ("search_only_streak", json!(search_only_streak)),
                ]),
            );
        }
        info!(
            tool_round,
            search_only_streak,
            tools = %crate::llm::sse::tool_call_names_pub(&outcome.tool_calls),
            "tool loop: dispatching agents"
        );

        let messages = match body
            .as_object_mut()
            .and_then(|o| o.get_mut("messages"))
            .and_then(|m| m.as_array_mut())
        {
            Some(m) => m,
            None => {
                let _ = tx
                    .send(Err(std::io::Error::other(
                        "internal: body has no messages array",
                    )))
                    .await;
                return;
            }
        };

        let assistant_entry = json!({
            "role": "assistant",
            "content": outcome.assistant_text,
            "tool_calls": outcome.tool_calls.iter().map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            }).collect::<Vec<_>>(),
        });
        // capture this round's
        // tool_calls + narration BEFORE `assistant_entry` is moved into
        // `messages`, so the persistence below writes them next to the
        // results (`chat_tool_events`). A server-side rebuild can then
        // replay the exact `assistant{tool_calls} + tool{result}` units
        // instead of losing the arguments on a reload.
        let persisted_tool_calls = serde_json::to_string(&assistant_entry["tool_calls"]).ok();
        let persisted_content = assistant_entry
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        messages.push(assistant_entry);

        // Best effort: a failed write logs and the round proceeds — the
        // client body still carries this turn's conversation. Only
        // tool-carrying rounds persist here (this branch runs when
        // `tool_calls` is non-empty); the final answer is written once
        // at turn end with `tool_calls` NULL, so there is no duplicate.
        if let (Some(sid), Some(scoped)) = (chat_session_id, chat_messages.as_ref()) {
            let row = nagent_db::chat_messages::NewMessage {
                id: uuid::Uuid::new_v4(),
                role: "assistant".to_string(),
                content: persisted_content,
                model: None,
                reasoning: None,
                tool_calls: persisted_tool_calls,
            };
            if let Err(e) = scoped.append(sid, row).await {
                warn!(error = %e, "tool loop: failed to persist assistant tool_calls");
            }
        }

        // checkpoint the chat worktree before
        // each round that dispatches a write tool, so the session
        // always keeps a known-good restore point (the Sandboxes tab
        // lists + restores them). Best effort: a failed checkpoint
        // logs and the round proceeds — losing a restore point must
        // never lose the work itself.
        if let (Some(root), Some(sid)) = (&checkpoint_root, chat_session_id)
            && outcome.tool_calls.iter().any(|tc| {
                tc.name
                    .as_deref()
                    .map(|n| crate::sandboxes::checkpoints::WRITE_TOOLS.contains(&n))
                    .unwrap_or(false)
            })
        {
            let wt = crate::sandboxes::worktree::chat_worktree_path(root, sid);
            match crate::sandboxes::checkpoints::checkpoint_worktree(&wt, tool_round).await {
                Ok(Some(sha)) => {
                    debug!(
                        session_id = %sid,
                        sha = %sha,
                        round = tool_round,
                        "tool loop: chat worktree checkpoint committed"
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(
                        error = %e,
                        round = tool_round,
                        "tool loop: chat worktree checkpoint failed"
                    );
                }
            }
        }

        // track whether a write
        // tool actually ran AND succeeded this round, so the
        // post-dispatch verify hook fires only on a real write — a
        // gated / refused / errored write does not trigger it.
        let mut write_ran = false;

        // a round's independent tool
        // calls run CONCURRENTLY. Classification stays sequential and
        // in the model's call order — it preserves the permission
        // ladder (the first gated call parks the round; N5: every call
        // after it is dropped) and keeps the `tool_call` frame
        // emission + the cheap synthetic-error paths exactly where the
        // pre-P1-1 sequential loop put them. The dispatches move behind
        // `tokio::spawn`: an N-tool round costs max(t_i) instead of
        // sum(t_i) of wall-clock, and a panicking agent degrades to a
        // tool error instead of aborting the stream.
        //
        // Per-tool-round `UserContext` factory. Carries the
        // authenticated `user_id` (SEV 2 fix) AND the per-user
        // credential `resolver` so agents like
        // `caldav_list_events` / `x_timeline` that read
        // `ctx.secret(...)` actually hit the vault. Without
        // the resolver, every per-user secret lookup would
        // short-circuit to `CredentialsMissing` regardless of
        // whether the user has configured the integration.
        // `resolver` is `None` on the `auth.enabled = false`
        // trust boundary; in that mode per-user agents surface
        // a clear tool error instead of panicking.
        //
        // When `chat_session_id` is set (browser sent
        // `X-Chat-Session-Id`), use `for_chat_session` so
        // agents like `read_document` can scope their queries
        // to the right session. Otherwise fall back to
        // `for_tests` and let the session-scoped agents
        // surface a clear tool error.
        //
        // The `memory_source`  is
        // attached via `for_chat_session_with_memories` whenever
        // the operator compiled the `memory-agent` feature AND
        // `LLM_ALLOW_USER_MEMORY=true`. When the source is
        // absent, the four `memory_*` agents fail closed with
        // `AgentError::AgentFailed("memory: source not wired
        // in this context")` — the chat UI shows a clear
        // "memory subsystem disabled" error rather than a
        // confusing 500.
        let build_round_ctx = || {
            let services = nagent_agents::ServiceRegistry::empty().into_arc();
            let resolver = resolver.clone();
            let memory_source = memory_source.clone();
            let skill_source = skill_source.clone();
            let mut ctx = match (chat_session_id, memory_source.clone()) {
                (Some(sid), Some(mem)) => UserContext::for_chat_session_with_memories(
                    user_id, services, resolver, None, mem, sid,
                ),
                (Some(sid), None) => {
                    UserContext::for_chat_session(user_id, services, resolver, None, sid)
                }
                (None, _) => UserContext::for_tests(user_id, services),
            };
            // attach the per-user skills
            // source (same pattern as `set_sandbox` below).
            ctx.set_skills(skill_source.clone());
            // attach the per-project
            // learned-memory source + the resolved `project_key` (same
            // pattern as `set_skills`). `None` / `None` when the
            // subsystem is killed or no sandbox is attached — the
            // project-memory agents then fail closed.
            ctx.set_project_memories(project_memory_source.clone(), project_key.clone());
            // attach the reminder / timer
            // sources (same pattern as `set_skills`). `None` when the
            // subsystem is off — the `reminder_*` / `timer_*` agents
            // then fail closed.
            ctx.set_reminders(reminder_source.clone());
            ctx.set_timers(timer_source.clone());
            // attach the
            // subtask LLM runner so a dispatched `task_spawn` can run
            // its nested loop against the caller's resolved upstream.
            ctx.set_subtask_llm(subtask_llm.clone());
            ctx.set_subtask_resolver(subtask_resolver.clone());
            // attach the active dev sandbox (if
            // any) so the `local_*` tools confine to it and apply
            // the write/exec capability + quota gates.
            if let Some(sb) = &sandbox {
                ctx.set_sandbox(sb.root.clone(), sb.write, sb.exec_, sb.quota.clone());
            }
            // attach the chat-session
            // worktree lifecycle (if wired) so `local_git_worktree`
            // can create / list / remove the session's worktree
            // through the server-side service.
            ctx.set_chat_worktrees(chat_worktrees.clone());
            // attach the spec-first-loop
            // source (if wired) so `spec_write` writes the session's
            // spec document through the server-side service.
            ctx.set_specs(specs.clone());
            ctx
        };
        // Phase A output: one classified entry per call up to (and
        // including) the round's first gate. The calls after a gate
        // are never classified — the gate flow drops them from
        // `outcome.tool_calls` directly (N5 / P0-1: they are marked
        // `decision: "dropped"` instead of vanishing silently).
        let mut calls: Vec<RoundCall> = Vec::with_capacity(outcome.tool_calls.len());
        for tc in outcome.tool_calls.iter() {
            // The model is required to set `function.name` before
            // emitting `finish_reason: "tool_calls"`. Defensively
            // fall back to a synthetic error if it didn't so the LLM
            // round can recover on the next iteration.
            let name = match &tc.name {
                Some(n) => n.clone(),
                None => {
                    calls.push(RoundCall {
                        id: tc.id.clone(),
                        kind: RoundCallKind::Immediate {
                            name: "<unknown>".to_string(),
                            payload: "[error] tool call arrived without a function name"
                                .to_string(),
                            debug: None,
                        },
                        handle: None,
                    });
                    continue;
                }
            };
            // Plan/Act mode: Plan mode is
            // read-only — a call outside the read-only set is answered
            // with a tool error so the model can recover (keep
            // planning, or ask the user to switch to Act) instead of
            // dispatching a mutation. The `tools` filter already keeps
            // these off the wire; this gate catches hallucinated calls.
            if plan_mode && !crate::llm::prompt::PLAN_MODE_TOOLS.contains(&name.as_str()) {
                calls.push(RoundCall {
                    id: tc.id.clone(),
                    kind: RoundCallKind::Immediate {
                        name: name.clone(),
                        payload: format!(
                            "[error] Plan mode is active: /{name} is disabled — this session is \
                             read-only. Use the read-only tools, or ask the user to switch the \
                             session to Act mode."
                        ),
                        debug: None,
                    },
                    handle: None,
                });
                continue;
            }
            let display_args = mask_sandbox_root_for_display(&tc.arguments, sandbox.as_ref());
            let _ = tx
                .send(Ok(Bytes::from(sse_tool_call_event(
                    &tc.id,
                    &name,
                    &display_args,
                    tool_round,
                ))))
                .await;

            // Plan P1-7 step 1: malformed JSON is an argument error,
            // never silently converted to `Value::Null` (which would
            // dispatch `null` to the agent). The serde error text can
            // echo model-supplied fragments, so the refusal carries a
            // fixed message (AGENTS.md §6).
            let args_value: Value = match serde_json::from_str(&tc.arguments) {
                Ok(v) => v,
                Err(_) => {
                    let summary = "malformed JSON arguments".to_string();
                    calls.push(RoundCall {
                        id: tc.id.clone(),
                        kind: RoundCallKind::Immediate {
                            name: name.clone(),
                            payload: "[error] tool arguments are not valid JSON — send a single \
                                      JSON object matching the tool's parameters"
                                .to_string(),
                            debug: Some(ImmediateDebug::InvalidArgs { summary }),
                        },
                        handle: None,
                    });
                    continue;
                }
            };

            // one `tool_dispatch` event per call the
            // LLM emitted (arguments redacted + truncated by the sink).
            if let Some(dbg) = &tool_debug_log {
                dbg.event(
                    chat_session_id,
                    user_id,
                    Some(tool_round),
                    "tool_dispatch",
                    dbg_obj(vec![
                        ("id", json!(&tc.id)),
                        ("name", json!(&name)),
                        ("arguments", json!(&args_value)),
                    ]),
                );
            }
            // Captured before `args_value` is moved into `invoke` below so
            // the `search_tools` result event can carry them.
            let (search_query, search_top_k) = if name == SEARCH_TOOLS_NAME {
                (
                    args_value.get("query").cloned(),
                    args_value.get("top_k").cloned(),
                )
            } else {
                (None, None)
            };

            if name == SEARCH_TOOLS_NAME && search_only_streak >= MAX_CONSECUTIVE_SEARCH_ROUNDS {
                let payload = search_loop_stop_message(search_only_streak);
                warn!(
                    streak = search_only_streak,
                    id = %tc.id,
                    "tool loop: blocking repeated search_tools dispatch"
                );
                calls.push(RoundCall {
                    id: tc.id.clone(),
                    kind: RoundCallKind::Immediate {
                        name: name.clone(),
                        payload,
                        debug: Some(ImmediateDebug::SearchBlocked {
                            query: args_value.get("query").cloned().unwrap_or(Value::Null),
                            top_k: args_value.get("top_k").cloned().unwrap_or(Value::Null),
                        }),
                    },
                    handle: None,
                });
                continue;
            }

            // Per-tool-round `UserContext` (factory above): built here
            // for the confirmation check, then moved into the dispatch
            // task when the call is dispatchable. `record_invocation`
            // fires inside that task — it must only fire when the tool
            // is actually dispatched, so cross-tool gates
            // (`web_fetch` after `read_document`) see the right
            // history and refused calls don't pollute it. The previous
            // same-tool `was_invoked(self.name())` shortcut used by the
            // two-step pattern is gone.
            let ctx = build_round_ctx();

            let agent = agents.get(&name);

            // Plan P1-7: central schema validation runs before any
            // permission override, `requires_confirmation` or dispatch
            // — invalid arguments never reach the confirmation logic,
            // the approval store or `Agent::invoke`.
            if let Some(agent) = &agent
                && let Err(e) = nagent_agents::validate_agent_args(agent.as_ref(), &args_value)
            {
                let summary = e.to_string();
                calls.push(RoundCall {
                    id: tc.id.clone(),
                    kind: RoundCallKind::Immediate {
                        name: name.clone(),
                        payload: format!("[error] {summary}"),
                        debug: Some(ImmediateDebug::InvalidArgs { summary }),
                    },
                    handle: None,
                });
                continue;
            }

            // Session-wide override short-circuit: if the user
            // clicked "Toujours pour cette session" earlier in the
            // session for this tool, skip `requires_confirmation`
            // entirely. The agent's `requires_confirmation` impl is
            // untouched — the bypass happens at this call site only,
            // which keeps the trait contract clean and the tool
            // loop the single enforcement point (no invoke route
            // exists in any build, AGENTS.md §9).
            //
            // The agent can opt out of the bypass via
            // [`Agent::allow_session_override`] (default `true`).
            // `email_send` overrides to `false` so the always-ask
            // pin survives a session-wide "Toujours pour cette
            // session" click.
            //
            // the persisted "Toujours autoriser"
            // grant is a second, independent bypass source. It is
            // gated by [`Agent::allow_permanent_override`] (default
            // `true`; `email_send` and destructive MCP tools opt
            // out) so a pinned tool can never be permanently
            // allowed, even by a forged sentinel.
            let session_override = chat_session_id
                .map(|sid| permission_store.has_override(sid, &name))
                .unwrap_or(false);
            let permanent_override = permanent_grants.contains(&name);
            let (allows_session, allows_permanent) = match &agent {
                Some(a) => (a.allow_session_override(), a.allow_permanent_override()),
                None => (true, true),
            };
            let force_allow =
                (session_override && allows_session) || (permanent_override && allows_permanent);

            match agent {
                Some(agent) => {
                    if !force_allow {
                        let decision = agent.requires_confirmation(&ctx, &args_value);
                        if let nagent_agents::ConfirmationDecision::NeedsConfirmation { reason } =
                            decision
                        {
                            // The round parks on this call — the
                            // calls before it already ran concurrently
                            // (their results are emitted, in order, by
                            // phase B/C before the approval card) and
                            // every call after it is dropped (N5 /
                            // `decision: "dropped"` rows + the
                            // dropped list on the card, plan
                            // 1791834996882). The park itself — pending
                            // entry, approval card, `round_paused`,
                            // `[DONE]` — runs in phase B/C so the wire
                            // order matches the pre-P1-1 sequential
                            // loop.
                            calls.push(RoundCall {
                                id: tc.id.clone(),
                                kind: RoundCallKind::Gate {
                                    name: name.clone(),
                                    args: args_value,
                                    reason,
                                    // whether the
                                    // "Toujours autoriser" button is
                                    // available for this tool (pinned
                                    // tools like `email_send` opt out
                                    // via the trait flag).
                                    permanent_allowed: agent.allow_permanent_override(),
                                },
                                handle: None,
                            });
                            break;
                        }
                    }
                    // The dispatch runs concurrently with the
                    // round's other independent calls. The task owns
                    // the context + the args; the result is collected
                    // in call order by phase B/C. A panicking agent
                    // degrades to a tool error through the JoinError
                    // path instead of taking the whole stream down.
                    let task_name = name.clone();
                    let handle = tokio::spawn(async move {
                        // `record_invocation` takes `&mut self`; the
                        // context was captured by value, so shadow it
                        // with a mutable binding for the task.
                        let mut ctx = ctx;
                        let dispatch_started = std::time::Instant::now();
                        let result = agent.invoke(&ctx, args_value).await;
                        let dispatch_ms = dispatch_started.elapsed().as_millis() as u64;
                        // record the invocation only when we
                        // actually dispatch — the per-task context
                        // carries the audit trail (cross-tool gates
                        // inspect `ctx.was_invoked(...)`). Refused
                        // calls do not pollute the history (plan
                        // 1791834996882).
                        ctx.record_invocation(&task_name);
                        // AR3: per-agent Prometheus counter — the
                        // dispatch latency lands in the same bucket
                        // as the outcome.
                        crate::observability::AGENT_METRICS.note_invocation(
                            &task_name,
                            if result.is_ok() { "ok" } else { "error" },
                            dispatch_ms,
                        );
                        match result {
                            Ok(payload) => DispatchOutcome {
                                ok: true,
                                payload,
                                duration_ms: dispatch_ms,
                            },
                            Err(e) => {
                                warn!(
                                    agent = %task_name,
                                    error = %e,
                                    "tool loop: agent invocation failed"
                                );
                                DispatchOutcome {
                                    ok: false,
                                    payload: format!("[error] {e}"),
                                    duration_ms: dispatch_ms,
                                }
                            }
                        }
                    });
                    calls.push(RoundCall {
                        id: tc.id.clone(),
                        kind: RoundCallKind::Dispatch {
                            name: name.clone(),
                            search_query,
                            search_top_k,
                        },
                        handle: Some(handle),
                    });
                }
                _ => {
                    // The LLM sometimes calls a stale name (e.g. an old
                    // `shortcut_list_stories` from a pre-MCP session when
                    // only `mcp_shortcut_list_stories` is registered).
                    // Suggest the closest registered names so the model
                    // can self-correct on the next round instead of
                    // dead-ending on "unknown agent".
                    let suggestions = suggest_similar_tool_names(&agents, &name);
                    let payload = if suggestions.is_empty() {
                        format!(
                            "unknown agent: `{name}` — no tool is registered under that name and \
                             no registered tool is similar. This usually means the tool belongs to \
                             an MCP server that is not currently registered (disabled or \
                             unreachable), or a stale name from an old conversation. Do NOT retry \
                             `{name}` and do NOT search for it again: call one of your available \
                             tools or answer the user directly."
                        )
                    } else {
                        format!(
                            "unknown agent: `{name}` — no tool registered under that name. \
                         Similar registered tools: {}. Call one of those exact names.",
                            suggestions.join(", ")
                        )
                    };
                    calls.push(RoundCall {
                        id: tc.id.clone(),
                        kind: RoundCallKind::Immediate {
                            name: name.clone(),
                            payload,
                            debug: Some(ImmediateDebug::UnknownAgent { suggestions }),
                        },
                        handle: None,
                    });
                }
            }
        }

        // Phase B/C: collect the concurrent dispatches, then emit
        // every wire frame, persisted row and conversation message in
        // the model's ORIGINAL call order — the upstream sees the same
        // `assistant{tool_calls} + tool{results}` sequence as the
        // pre-P1-1 sequential loop, and the reload replay stays
        // deterministic (the UI resolves tool bubbles by
        // `tool_call_id` regardless of frame order).
        for (call_idx, mut call) in calls.into_iter().enumerate() {
            match &call.kind {
                RoundCallKind::Immediate {
                    name,
                    payload,
                    debug,
                } => {
                    // the debug events of the immediate-error paths
                    // (search-loop block, stale name, invalid args),
                    // emitted alongside the result frame.
                    match debug {
                        Some(ImmediateDebug::SearchBlocked { query, top_k }) => {
                            if let Some(dbg) = &tool_debug_log {
                                dbg.event(
                                    chat_session_id,
                                    user_id,
                                    Some(tool_round),
                                    "search_tools",
                                    dbg_obj(vec![
                                        ("id", json!(&call.id)),
                                        ("blocked", json!(true)),
                                        ("search_only_streak", json!(search_only_streak)),
                                        ("query", query.clone()),
                                        ("top_k", top_k.clone()),
                                        ("result", json!(payload)),
                                    ]),
                                );
                            }
                        }
                        Some(ImmediateDebug::UnknownAgent { suggestions }) => {
                            // the stale-name case is
                            // one of the key routing symptoms — log the
                            // called name and the suggestions sent back.
                            if let Some(dbg) = &tool_debug_log {
                                dbg.event(
                                    chat_session_id,
                                    user_id,
                                    Some(tool_round),
                                    "unknown_agent",
                                    dbg_obj(vec![
                                        ("id", json!(&call.id)),
                                        ("name", json!(name)),
                                        ("suggestions", json!(suggestions)),
                                        ("result", json!(payload)),
                                    ]),
                                );
                            }
                        }
                        Some(ImmediateDebug::InvalidArgs { summary }) => {
                            if let Some(dbg) = &tool_debug_log {
                                dbg.event(
                                    chat_session_id,
                                    user_id,
                                    Some(tool_round),
                                    "invalid_args",
                                    dbg_obj(vec![
                                        ("id", json!(&call.id)),
                                        ("name", json!(name)),
                                        ("summary", json!(summary)),
                                    ]),
                                );
                            }
                        }
                        None => {}
                    }
                    let _ = tx
                        .send(Ok(Bytes::from(sse_tool_result_event(
                            &call.id, name, false, payload, None,
                        ))))
                        .await;
                    let llm_content = llm_visible_tool_content(name, payload, &llm_cfg);
                    persist_tool_event(
                        &chat_tool_events,
                        chat_session_id,
                        ToolEventDraft {
                            tool_call_id: &call.id,
                            name,
                            ok: false,
                            content_full: payload,
                            content_llm: &llm_content,
                            duration_ms: None,
                            decision: None,
                        },
                    )
                    .await;
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "content": llm_content,
                    }));
                }
                RoundCallKind::Dispatch {
                    name,
                    search_query,
                    search_top_k,
                } => {
                    // A panicking dispatch task degrades to a
                    // tool error — the round continues with the other
                    // results instead of aborting the stream (the task
                    // boundary is the isolation point).
                    let DispatchOutcome {
                        ok,
                        payload,
                        duration_ms,
                    } = match call
                        .handle
                        .as_mut()
                        .expect("a Dispatch call always carries its handle")
                        .await
                    {
                        Ok(o) => o,
                        Err(e) => {
                            error!(
                                agent = %name,
                                error = %e,
                                "tool loop: dispatch task failed; surfacing a tool error"
                            );
                            DispatchOutcome {
                                ok: false,
                                payload: "[error] the tool crashed before producing a result"
                                    .to_string(),
                                duration_ms: 0,
                            }
                        }
                    };
                    // `tool_result` (ok, duration,
                    // redacted payload) plus a dedicated `search_tools`
                    // event carrying the query, top_k and returned hits.
                    if let Some(dbg) = &tool_debug_log {
                        dbg.event(
                            chat_session_id,
                            user_id,
                            Some(tool_round),
                            "tool_result",
                            dbg_obj(vec![
                                ("id", json!(&call.id)),
                                ("name", json!(name)),
                                ("ok", json!(ok)),
                                ("duration_ms", json!(duration_ms)),
                                ("result", json!(&payload)),
                            ]),
                        );
                        if ok && name == SEARCH_TOOLS_NAME {
                            let mut hits: Vec<String> = Vec::new();
                            if let Ok(v) = serde_json::from_str::<Value>(&payload)
                                && let Some(results) =
                                    v.pointer("/data/results").and_then(|r| r.as_array())
                            {
                                for hit in results {
                                    if let Some(hit_name) = hit.get("name").and_then(|n| n.as_str())
                                    {
                                        hits.push(hit_name.to_string());
                                    }
                                }
                            }
                            dbg.event(
                                chat_session_id,
                                user_id,
                                Some(tool_round),
                                "search_tools",
                                dbg_obj(vec![
                                    ("id", json!(&call.id)),
                                    ("blocked", json!(false)),
                                    ("query", search_query.clone().unwrap_or(Value::Null)),
                                    ("top_k", search_top_k.clone().unwrap_or(Value::Null)),
                                    ("hits", json!(hits)),
                                ]),
                            );
                        }
                    }
                    let _ = tx
                        .send(Ok(Bytes::from(sse_tool_result_event(
                            &call.id,
                            name,
                            ok,
                            &payload,
                            Some(duration_ms),
                        ))))
                        .await;
                    let llm_content = llm_visible_tool_content(name, &payload, &llm_cfg);
                    persist_tool_event(
                        &chat_tool_events,
                        chat_session_id,
                        ToolEventDraft {
                            tool_call_id: &call.id,
                            name,
                            ok,
                            content_full: &payload,
                            content_llm: &llm_content,
                            duration_ms: Some(duration_ms),
                            decision: None,
                        },
                    )
                    .await;
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "content": llm_content,
                    }));
                    // A write tool that actually ran +
                    // succeeded marks the round as a write batch, which
                    // arms the post-dispatch verify hook below.
                    if ok && crate::sandboxes::checkpoints::WRITE_TOOLS.contains(&name.as_str()) {
                        write_ran = true;
                    }
                    // record every successfully
                    // dispatched agent into the per-session discovered
                    // store so the next round's `tools=[]` keeps the
                    // schema live. The meta-agent (`search_tools`)
                    // records itself too — every tool name the LLM
                    // has touched stays at the same wire slot on the
                    // following rounds.
                    if let (Some(sid), Some(store)) = (chat_session_id, discovered_tools.as_ref()) {
                        store.add(sid, name);
                        // A successful `search_tools` also records every
                        // tool it RETURNED: those names are now known to
                        // the model and must be present in the next
                        // round's `tools=[]` so constrained-decoding
                        // backends can actually emit the call. Without
                        // this, the model sees the names but cannot
                        // call them and loops on `search_tools`.
                        if ok
                            && name == SEARCH_TOOLS_NAME
                            && let Ok(v) = serde_json::from_str::<Value>(&payload)
                            && let Some(results) =
                                v.pointer("/data/results").and_then(|r| r.as_array())
                        {
                            for hit in results {
                                if let Some(hit_name) = hit.get("name").and_then(|n| n.as_str()) {
                                    store.add(sid, hit_name);
                                }
                            }
                        }
                    }
                }
                RoundCallKind::Gate {
                    name,
                    args,
                    reason,
                    permanent_allowed,
                } => {
                    // The round parks on this call. Record the pending
                    // entry so the [APPROVE:…] / [DENY:…] sentinel on
                    // the next user turn can resolve it; emit the
                    // enriched SSE frame so the chat UI renders the
                    // inline approval card; emit the `round_paused`
                    // marker so the UI knows the round is over and the
                    // input must be disabled until the user decides;
                    // then leave the tool_call loop and the outer
                    // tool_loop — the LLM does NOT get a continuation
                    // round.
                    //
                    // N5 (P0-1): the sibling tool_calls after this
                    // gated one are NOT dispatched (P1-1 never spawns
                    // them — phase A stopped the classification here).
                    // Mark each one `decision: "dropped"` in
                    // `chat_tool_events` so the UI re-renders them on
                    // reload, and surface the list on the approval card
                    // so the user knows they did not run (no longer
                    // dropped silently).
                    warn!(
                        agent = %name,
                        id = %call.id,
                        "tool loop: refusing {} without confirmation",
                        name
                    );
                    let prompt = approval_prompt(name, args);
                    let siblings = &outcome.tool_calls[call_idx + 1..];
                    let dropped: Vec<Value> = siblings
                        .iter()
                        .map(|s| {
                            json!({
                                "id": s.id,
                                "name": s.name.clone().unwrap_or_else(|| "<unknown>".to_string()),
                            })
                        })
                        .collect();
                    let dropped_json = (!dropped.is_empty()).then(|| json!(dropped));
                    if let Some(sid) = chat_session_id {
                        permission_store.set_pending(
                            sid,
                            call.id.clone(),
                            name.clone(),
                            args.clone(),
                        );
                    }
                    let wait_message = refusal_message_for_llm(name, reason);
                    if let Some(dbg) = &tool_debug_log {
                        dbg.event(
                            chat_session_id,
                            user_id,
                            Some(tool_round),
                            "approval_pause",
                            dbg_obj(vec![
                                ("id", json!(&call.id)),
                                ("name", json!(name)),
                                ("reason", json!(reason)),
                            ]),
                        );
                        dbg.event(
                            chat_session_id,
                            user_id,
                            Some(tool_round),
                            "request_end",
                            dbg_obj(vec![("outcome", json!("paused_for_approval"))]),
                        );
                    }
                    let _ = tx
                        .send(Ok(Bytes::from(sse_tool_result_needs_approval(
                            &call.id,
                            name,
                            &wait_message,
                            approval_prompt_json(
                                &prompt,
                                *permanent_allowed,
                                dropped_json.as_ref(),
                            ),
                        ))))
                        .await;
                    let _ = tx
                        .send(Ok(Bytes::from(sse_round_paused(&call.id, name, reason))))
                        .await;
                    let llm_content = llm_visible_tool_content(name, &wait_message, &llm_cfg);
                    persist_tool_event(
                        &chat_tool_events,
                        chat_session_id,
                        ToolEventDraft {
                            tool_call_id: &call.id,
                            name,
                            ok: false,
                            content_full: &wait_message,
                            content_llm: &llm_content,
                            duration_ms: None,
                            decision: None,
                        },
                    )
                    .await;
                    // N5 (P0-1): one `decision: "dropped"` row per
                    // sibling, ordered after the gated row.
                    for sibling in siblings {
                        let sib_name = sibling.name.as_deref().unwrap_or("<unknown>");
                        persist_tool_event(
                            &chat_tool_events,
                            chat_session_id,
                            ToolEventDraft {
                                tool_call_id: &sibling.id,
                                name: sib_name,
                                ok: false,
                                content_full: DROPPED_SIBLING_MESSAGE,
                                content_llm: DROPPED_SIBLING_MESSAGE,
                                duration_ms: None,
                                decision: Some("dropped"),
                            },
                        )
                        .await;
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "content": llm_content,
                    }));
                    // Break the tool_call loop AND the
                    // outer tool_loop — no Ollama re-call,
                    // no further tool_calls dispatched. The
                    // SSE sink closes when this function
                    // returns.
                    let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                    return;
                }
            }
        }

        // after a round that
        // actually wrote, run the configured `[sandboxes]` verify
        // command at most once per turn and feed the result back as a
        // bounded observation so the model can self-correct. The run
        // goes through `local_exec` — allowlist-gated, sandbox-
        // confined, env-scrubbed, output-capped — never a bare shell.
        // A refused argv (argv[0] not allowlisted) or a locked exec
        // capability makes `invoke` Err: log and skip, never fail the
        // turn.
        if write_ran
            && !verify_auto_run
            && let Some(vc) = verify_command.as_deref()
            && let Some(sb) = sandbox.as_ref()
            && let Some(exec) = agents.get("local_exec")
        {
            let argv: Vec<String> = vc.split_whitespace().map(str::to_string).collect();
            if !argv.is_empty() {
                // Budget spent on the attempt, not the outcome — a
                // refused / failed verify still counts as the one
                // auto-run for this turn (no retry cascade).
                verify_auto_run = true;
                let services = nagent_agents::ServiceRegistry::empty().into_arc();
                let mut vctx = UserContext::for_tests(user_id, services);
                vctx.set_sandbox(sb.root.clone(), sb.write, sb.exec_, sb.quota.clone());
                let verify_args = json!({ "argv": argv });
                // Plan P1-7: the constructed arguments go through the
                // same central validator as model-supplied ones — the
                // argv comes from operator config, so a mismatch means
                // a schema/config drift; log and skip, never fail the
                // turn.
                if let Err(e) = nagent_agents::validate_agent_args(exec.as_ref(), &verify_args) {
                    warn!(
                        error = %e,
                        "tool loop: post-write verify hook skipped (constructed arguments invalid)"
                    );
                } else {
                    match exec.invoke(&vctx, verify_args).await {
                        Ok(payload) => {
                            let observation = format_verify_observation(&payload, vc, &llm_cfg);
                            messages.push(json!({
                                "role": "user",
                                "content": observation,
                            }));
                        }
                        Err(e) => {
                            warn!(
                                error = %e,
                                "tool loop: post-write verify hook skipped (command refused or failed)"
                            );
                        }
                    }
                }
            }
        }
    }
}

// Per-round `tools=[]` rebuild.
//
// Runs immediately before every tool-loop round that opens a
// fresh upstream connection. The proxy's round-0 injection
// (see [`crate::llm::proxy::chat_completions`]) already shipped
// `search_tools` + the static projection; this helper keeps the
// dynamic surfaces live for round 1+. The round-0 path on the
// proxy side stays unchanged.
//
// Order:
// 1. Router pre-selection over the latest user message.
// 2. Per-session discovered set.
// 3. Union with the `tool_calls` history already on the body
//    (covers the round-after-discovery gap: the store records
//    the name AFTER dispatch, so this round's history is the
//    only authoritative signal that the LLM has touched the
//    tool).
// 4. De-duplicate by name (the helper does it internally too,
//    but the round-level rebuild also keeps client-supplied
//    tools verbatim).
//
// No-op when:
// - `tools_router == None` (agents disabled or feature off);
// - `body["tools"]` is missing (the LLM never asked for any
//   tool surface — leave it alone so a `curl` caller that
//   omitted the field stays a passthrough).
/// Plan-mode enforcement: keep only the
/// read-only tools of [`crate::llm::prompt::PLAN_MODE_TOOLS`] in the
/// request's `tools` array. Client-supplied tools are dropped too —
/// Plan mode is read-only by definition. Tools without a function name
/// are dropped as well (they can never be dispatched meaningfully).
pub(crate) fn filter_tools_for_plan_mode(body: &mut Value) {
    if let Some(tools) = body.get_mut("tools").and_then(|v| v.as_array_mut()) {
        tools.retain(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(|n| crate::llm::prompt::PLAN_MODE_TOOLS.contains(&n))
                .unwrap_or(false)
        });
    }
}

/// Format the `local_exec` verify envelope into a bounded,
/// LLM-facing observation. Pulls the exit code + stdout/stderr out of
/// the structured envelope; falls back to the raw (already capped)
/// payload when it cannot be parsed. The result runs through
/// `llm_visible_tool_content` so an oversized verify log is summarized
/// exactly like any other tool output.
fn format_verify_observation(payload: &str, command: &str, cfg: &LlmConfig) -> String {
    let Ok(v) = serde_json::from_str::<Value>(payload) else {
        return llm_visible_tool_content("local_exec", payload, cfg);
    };
    let exit = v.get("exit_code").and_then(Value::as_i64).unwrap_or(-1);
    let timed_out = v.get("timed_out").and_then(Value::as_bool).unwrap_or(false);
    let mut out = format!(
        "Automated project check after your write — `{command}` exited with code {exit}{}.",
        if timed_out { " (timed out)" } else { "" }
    );
    let stderr = v.get("stderr").and_then(Value::as_str).unwrap_or("");
    let stdout = v.get("stdout").and_then(Value::as_str).unwrap_or("");
    if !stderr.trim().is_empty() {
        out.push_str("\n--- stderr ---\n");
        out.push_str(stderr.trim_end());
    }
    if !stdout.trim().is_empty() {
        out.push_str("\n--- stdout ---\n");
        out.push_str(stdout.trim_end());
    }
    out.push_str(if exit == 0 {
        "\nThe check passed; continue with the task."
    } else {
        "\nThe check failed; fix the issue, then continue."
    });
    llm_visible_tool_content("local_exec", &out, cfg)
}

fn rebuild_tools_for_next_round(
    body: &mut Value,
    agents: Option<&AgentRegistry>,
    tools_router: Option<&ToolsRouter>,
    discovered_tools: Option<&DiscoveredTools>,
    chat_session_id: Option<uuid::Uuid>,
    search_blocked: bool,
    pinned: &[&str],
) {
    if tools_router.is_none() && discovered_tools.is_none() {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    // Preserve client-supplied tools verbatim — same shape as
    // the round-0 merge in `proxy/mod.rs::chat_completions`. When the
    // anti search-loop guard is active, `search_tools` is filtered
    // out of the carried-over array too: the previous rounds' server
    // tools ride along in `body["tools"]`, so without this the hard
    // block would be undone by the merge.
    let mut client_tools = obj
        .get("tools")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if search_blocked {
        client_tools.retain(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                != Some(SEARCH_TOOLS_NAME)
        });
    }
    let latest_user_msg = latest_user_message_text(obj.get("messages"));
    let discovered_ref = discovered_tools.cloned().unwrap_or_default();
    let mut rebuilt = build_tools_for_round_opts(
        agents,
        tools_router,
        &discovered_ref,
        chat_session_id,
        &latest_user_msg,
        pinned,
        !search_blocked,
    );
    // Fold in the names the LLM has already invoked earlier in
    // the conversation. `build_tools_for_round` only ships the
    // agent's schema when the registry actually has an agent by
    // that name, so unknown / deprecated tool calls are
    // silently skipped here (the loop's dispatch site already
    // surfaces the "unknown agent" tool error).
    let history_names = history_tool_call_names(obj.get("messages"));
    for name in history_names {
        if rebuilt.iter().any(|tool| {
            tool.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                == Some(name.as_str())
        }) {
            continue;
        }
        if let Some(registry) = agents
            && let Some(agent) = registry.get(&name)
        {
            rebuilt.push(json!({
                "type": "function",
                "function": {
                    "name": agent.name(),
                    "description": agent.description(),
                    "parameters": agent.parameters_schema(),
                },
            }));
        }
    }
    rebuilt.extend(client_tools);
    obj.insert("tools".into(), Value::Array(rebuilt));
}

fn latest_user_message_text(messages: Option<&Value>) -> String {
    let Some(arr) = messages.and_then(|m| m.as_array()) else {
        return String::new();
    };
    let mut out = String::new();
    for msg in arr.iter().rev() {
        if msg.get("role").and_then(|r| r.as_str()) != Some("user") {
            continue;
        }
        match msg.get("content") {
            Some(Value::String(s)) => {
                out = s.clone();
                break;
            }
            Some(Value::Array(parts)) => {
                // OpenAI's `content` can be an array of typed
                // parts; take the first text part the LLM sent.
                for p in parts {
                    if p.get("type").and_then(|t| t.as_str()) == Some("text")
                        && let Some(s) = p.get("text").and_then(|t| t.as_str())
                    {
                        out = s.to_string();
                        break;
                    }
                }
                if !out.is_empty() {
                    break;
                }
            }
            _ => {}
        }
    }
    out
}

/// Suggest registered tool names similar to an unknown one the LLM
/// called — typically a stale name from an old conversation (e.g.
/// `shortcut_list_stories` before the MCP switch, when only
/// `mcp_shortcut_list_stories` is registered). Suffix match first
/// (`mcp_<server>_<tool>` ends with `_<tool>`), then substring,
/// capped at 3 suggestions.
fn suggest_similar_tool_names(agents: &AgentRegistry, name: &str) -> Vec<String> {
    if name.is_empty() {
        return Vec::new();
    }
    let all: Vec<String> = agents.iter().iter().map(|a| a.name().to_string()).collect();
    let suffix = format!("_{name}");
    let mut out: Vec<String> = all
        .iter()
        .filter(|n| n.ends_with(&suffix))
        .cloned()
        .collect();
    if out.is_empty() {
        out = all
            .into_iter()
            .filter(|n| n.contains(name))
            .take(3)
            .collect();
    }
    out.truncate(3);
    out
}

/// Text persisted for the assistant turn: the concatenation of every
/// round's visible text accumulated during the loop (what the browser
/// bubble shows), falling back to the final round when nothing was
/// accumulated. Persisting only the last round truncated the beginning
/// of answers that had tool rounds with visible text, so a page reload
/// showed a message starting mid-sentence.
/// Bundled inputs for [`pre_send_shrink`] (the pre-send context
/// gate). Grouped into one struct because the gate needs the
/// summarizer plumbing (http) plus the persistence handles (P0-1) on
/// top of the original config + todo-store args — a positional list
/// of twelve parameters would be mis-orderable.
pub(crate) struct PreSendGateCtx<'a> {
    /// Resolved `[llm]` config (thresholds, keep-last, summary cap).
    pub cfg: &'a LlmConfig,
    /// Shared upstream HTTP client (the summarizer is a non-streaming
    /// chat completion on the same upstream).
    pub http: &'a reqwest::Client,
    /// Process-shared todo store for the re-injection block.
    pub todo_store: Option<&'a Arc<TodoStore>>,
    /// Calling user.
    pub user_id: uuid::Uuid,
    /// Chat-session id when the request is session-bound.
    pub chat_session_id: Option<uuid::Uuid>,
    /// Scoped message store — the compaction marker aligns the kept
    /// tail against the persisted replay.
    pub chat_messages: Option<&'a nagent_db::chat_messages::ScopedChatMessages>,
    /// Scoped tool-event store (the replay pairs rows with results).
    pub chat_tool_events: Option<&'a nagent_db::chat_tool_events::ScopedChatToolEvents>,
    /// Scoped compaction-summary store (P0-1 persistence target).
    pub chat_compactions: Option<&'a nagent_db::chat_compactions::ScopedChatCompactions>,
    /// PM2 digest hook pieces (plan 1797586592010 §5.2): the resolved
    /// project key, the writer port, and the auth DB. `None` writer =
    /// killed subsystem — the gate then skips the digest write.
    pub project_key: Option<&'a str>,
    pub session_digest_writer: Option<&'a Arc<dyn crate::session_digests::SessionDigestWriter>>,
    pub digest_db: Option<&'a nagent_db::Db>,
}

/// Outcome of the pre-send context gate. The before/after unit counts
/// plus the estimate and window feed the `context_compacted` SSE
/// event; `summarized` words it honestly — `true` when the older
/// units became a summary, `false` when the gate fell back to the
/// shrink-drop.
pub(crate) struct PreSendCompaction {
    pub before_units: usize,
    pub after_units: usize,
    pub estimated: u64,
    pub window: u64,
    pub summarized: bool,
}

/// Pre-send gate: the client-sent history can already sit at or above
/// the proactive share of the window before round 0 — the cap covers
/// tool content, not the whole history. The gate now summarizes through
/// the
/// same funnel as the in-loop compactions and persists the summary +
/// covered-through marker; the shrink-drop (which silently amnesias
/// the dropped units for the turn) stays the fallback when the
/// summarizer fails or produces nothing usable. Returns the unit
/// counts so the caller can emit the compaction event.
pub(crate) async fn pre_send_shrink(
    body: &mut Value,
    gate: PreSendGateCtx<'_>,
) -> Option<PreSendCompaction> {
    if !gate.cfg.auto_compact {
        return None;
    }
    let window = resolve_context_window(
        body.get("model").and_then(Value::as_str).unwrap_or(""),
        gate.cfg,
        gate.http,
    )
    .await?;
    if window == 0 {
        return None;
    }
    let estimated = estimate_prompt_tokens(body);
    if estimated * 100 < (gate.cfg.auto_compact_threshold_pct as u64) * window {
        return None;
    }
    let budget = Budget {
        keep_last: gate.cfg.context_keep_last_messages as usize,
    };
    let messages = body_messages(body);
    let before = split_units(&messages).1.len();
    // Summarize funnel first (P0-1): the older units become a summary
    // instead of vanishing, and the summary persists so the next
    // turn's rebuild starts from it.
    if let Some(to_summarize) = messages_to_summarize(&messages, budget)
        && let Some(summary) = summarize_history(gate.http, body, gate.cfg, &to_summarize).await
        && let Some(rewritten) = compacted_messages(
            &messages,
            budget,
            &summary_with_todos(
                summary.clone(),
                &messages,
                todo_reinjection_block(gate.todo_store, gate.user_id, gate.chat_session_id),
            ),
        )
    {
        body["messages"] = Value::Array(rewritten);
        if let (Some(sid), Some(msgs), Some(events), Some(comps)) = (
            gate.chat_session_id,
            gate.chat_messages,
            gate.chat_tool_events,
            gate.chat_compactions,
        ) {
            persist_compaction(
                msgs,
                events,
                comps,
                sid,
                &messages,
                budget,
                &summary,
                compaction_digest_hooks(
                    gate.project_key,
                    gate.session_digest_writer,
                    gate.digest_db,
                    gate.user_id,
                ),
            )
            .await;
        }
        let after = split_units(&body_messages(body)).1.len();
        return Some(PreSendCompaction {
            before_units: before,
            after_units: after,
            estimated,
            window,
            summarized: true,
        });
    }
    // Fallback: the shrink-drop. The drop may have removed the region
    // that carried the last
    // `todo_write` result, and this path has no summary message to
    // append to — inject the session's current list as a standalone
    // system message in the head system region instead (it survives
    // later shrinks as a system message, and the L7 rebuild preserves
    // it with the other head blocks).
    if !shrink_history(body, budget) {
        return None;
    }
    if let Some(block) = todo_reinjection_block(gate.todo_store, gate.user_id, gate.chat_session_id)
    {
        inject_todo_block_after_head(body, &block);
    }
    let after = split_units(&body_messages(body)).1.len();
    Some(PreSendCompaction {
        before_units: before,
        after_units: after,
        estimated,
        window,
        summarized: false,
    })
}

/// Build the ordered block timeline of a persisted turn (chat turn
/// timeline UI, phase 4): the optional `reasoning` block (the real
/// `delta.reasoning` trace) first, then every round's visible text
/// (narration or the final answer) followed by the `tool` blocks of
/// the calls that round dispatched. Ordinals are contiguous from 0.
fn build_turn_blocks(
    reasoning_trace: &str,
    round_texts: &[String],
    round_tool_calls: &[Vec<String>],
) -> Vec<nagent_db::chat_message_blocks::NewBlock> {
    use nagent_db::chat_message_blocks::NewBlock;
    let mut blocks: Vec<NewBlock> = Vec::new();
    let mut ordinal = 0i64;
    if !reasoning_trace.trim().is_empty() {
        blocks.push(NewBlock::reasoning(ordinal, reasoning_trace));
        ordinal += 1;
    }
    for (i, text) in round_texts.iter().enumerate() {
        if !text.trim().is_empty() {
            blocks.push(NewBlock::text(ordinal, text));
            ordinal += 1;
        }
        if let Some(ids) = round_tool_calls.get(i) {
            for id in ids {
                blocks.push(NewBlock::tool(ordinal, id));
                ordinal += 1;
            }
        }
    }
    blocks
}

/// Split a finished turn into the persisted visible answer and the
/// persisted reasoning trace. The answer is the last round's text
/// (the L7 wire rebuild and old clients read `chat_messages.content`
/// only). The reasoning column carries **only** the real
/// `delta.reasoning` trace: inter-tool narration used to be lumped
/// in here and rendered as a collapsed pill, which swallowed the
/// model's visible working text (chat turn timeline UI, phase 2) —
/// narration now stays a first-class text block client-side and gets
/// its own persisted block (phase 4, `chat_message_blocks`).
fn split_persisted_turn(
    round_texts: &[String],
    turn_text: &str,
    reasoning_trace: &str,
) -> (String, Option<String>) {
    let trace = if reasoning_trace.trim().is_empty() {
        None
    } else {
        Some(reasoning_trace.to_string())
    };
    let Some(answer) = round_texts.last() else {
        return (turn_text.to_string(), trace);
    };
    if answer.trim().is_empty() {
        return (turn_text.to_string(), trace);
    }
    (answer.clone(), trace)
}

fn history_tool_call_names(messages: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = messages.and_then(|m| m.as_array()) else {
        return out;
    };
    for msg in arr {
        let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };
        for tc in tcs {
            if let Some(name) = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                && !out.iter().any(|existing| existing == name)
            {
                out.push(name.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use nagent_agents::AgentRegistry;
    use nagent_agents::agents::{Agent, AgentError};

    fn attachment(root: &str) -> SandboxAttachment {
        SandboxAttachment {
            root: std::path::PathBuf::from(root),
            write: true,
            exec_: true,
            quota: None,
        }
    }

    #[test]
    fn display_mask_rewrites_the_sandbox_root_only() {
        let sb = attachment("/srv/sandboxes/u/s");
        let args = r#"{"root":"/srv/sandboxes/u/s","path":"src/main.rs"}"#;
        assert_eq!(
            mask_sandbox_root_for_display(args, Some(&sb)),
            r#"{"root":"<sandbox>","path":"src/main.rs"}"#
        );
        // Sub-paths keep their relative tail.
        let args = r#"{"path":"/srv/sandboxes/u/s/worktrees/abc/x.rs"}"#;
        assert_eq!(
            mask_sandbox_root_for_display(args, Some(&sb)),
            r#"{"path":"<sandbox>/worktrees/abc/x.rs"}"#
        );
        // Free-form fields are masked too.
        let args = r#"{"command":"cd /srv/sandboxes/u/s && cargo test"}"#;
        assert_eq!(
            mask_sandbox_root_for_display(args, Some(&sb)),
            r#"{"command":"cd <sandbox> && cargo test"}"#
        );
        // No sandbox attached: nothing changes.
        assert_eq!(mask_sandbox_root_for_display(args, None), args);
    }

    #[test]
    fn display_mask_never_mangles_longer_components() {
        let sb = attachment("/srv/sandboxes/u/s");
        // Sibling sharing the root's name prefix.
        let args = r#"{"path":"/srv/sandboxes/u/s2/x.rs"}"#;
        assert_eq!(mask_sandbox_root_for_display(args, Some(&sb)), args);
        // Mid-component occurrence.
        let args = r#"{"path":"x/srv/sandboxes/u/s"}"#;
        assert_eq!(mask_sandbox_root_for_display(args, Some(&sb)), args);
        // Several occurrences in one payload.
        let args = r#"{"a":"/srv/sandboxes/u/s","b":"/srv/sandboxes/u/s/y"}"#;
        assert_eq!(
            mask_sandbox_root_for_display(args, Some(&sb)),
            r#"{"a":"<sandbox>","b":"<sandbox>/y"}"#
        );
        // Trailing slash on the configured root is normalized.
        let sb_slash = attachment("/srv/sandboxes/u/s/");
        let args = r#"{"root":"/srv/sandboxes/u/s"}"#;
        assert_eq!(
            mask_sandbox_root_for_display(args, Some(&sb_slash)),
            r#"{"root":"<sandbox>"}"#
        );
    }

    #[test]
    fn split_persisted_turn_keeps_only_the_real_trace_in_reasoning() {
        let rounds = vec![
            "Je lis les fichiers clés.".to_string(),
            "J'ai toute la structure.".to_string(),
            "Voici une recette de tarte aux poires 🍐".to_string(),
        ];
        let (content, reasoning) = split_persisted_turn(&rounds, &rounds.concat(), "");
        assert_eq!(content, "Voici une recette de tarte aux poires 🍐");
        assert_eq!(
            reasoning, None,
            "narration must not be lumped into the reasoning column any more"
        );
        let (content, reasoning) =
            split_persisted_turn(&rounds, &rounds.concat(), "delta.reasoning trace");
        assert_eq!(content, "Voici une recette de tarte aux poires 🍐");
        assert_eq!(reasoning.as_deref(), Some("delta.reasoning trace"));
    }

    #[test]
    fn format_verify_observation_extracts_exit_and_output() {
        let cfg = LlmConfig::default();
        let payload = json!({
            "exit_code": 0,
            "timed_out": false,
            "stdout": "test result: ok. 42 passed",
            "stderr": "",
        })
        .to_string();
        let out = format_verify_observation(&payload, "cargo test", &cfg);
        assert!(out.contains("cargo test"));
        assert!(out.contains("exited with code 0"));
        assert!(out.contains("42 passed"));
        assert!(out.contains("check passed"));
    }

    #[test]
    fn format_verify_observation_flags_failure_with_stderr() {
        let cfg = LlmConfig::default();
        let payload = json!({
            "exit_code": 101,
            "timed_out": false,
            "stdout": "",
            "stderr": "assertion failed: left != right",
        })
        .to_string();
        let out = format_verify_observation(&payload, "cargo test", &cfg);
        assert!(out.contains("exited with code 101"));
        assert!(out.contains("assertion failed"));
        assert!(out.contains("check failed"));
    }

    #[test]
    fn format_verify_observation_falls_back_on_unparseable_payload() {
        let cfg = LlmConfig::default();
        let out = format_verify_observation("raw not-json output", "make test", &cfg);
        assert!(out.contains("raw not-json output"));
    }

    #[test]
    fn plan_mode_filter_keeps_only_readonly_tools() {
        let mut body = json!({
            "tools": [
                {"type": "function", "function": {"name": "local_read_file", "parameters": {}}},
                {"type": "function", "function": {"name": "local_grep", "parameters": {}}},
                {"type": "function", "function": {"name": "local_write_file", "parameters": {}}},
                {"type": "function", "function": {"name": "search_tools", "parameters": {}}},
                // The session checklist survives the plan-mode filter.
                {"type": "function", "function": {"name": "todo_write", "parameters": {}}},
                {"type": "function", "function": {"parameters": {}}},
            ]
        });
        filter_tools_for_plan_mode(&mut body);
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert_eq!(names, vec!["local_read_file", "local_grep", "todo_write"]);
    }

    #[test]
    fn plan_mode_filter_leaves_bodies_without_tools_alone() {
        let mut body = json!({"messages": []});
        filter_tools_for_plan_mode(&mut body);
        assert_eq!(body, json!({"messages": []}));
    }

    fn todo(store_items: Vec<(&str, TodoStatus)>) -> Arc<TodoStore> {
        let store = Arc::new(TodoStore::new());
        let items: Vec<nagent_agents::agents::todo_store::TodoItem> = store_items
            .into_iter()
            .enumerate()
            .map(
                |(i, (content, status))| nagent_agents::agents::todo_store::TodoItem {
                    content: format!("{content} {i}"),
                    status,
                    priority: nagent_agents::agents::todo_store::TodoPriority::High,
                },
            )
            .collect();
        store.write(uuid::Uuid::nil(), uuid::Uuid::nil(), items);
        store
    }

    #[test]
    fn todo_block_shape_and_progress() {
        use TodoStatus as S;
        let store = todo(vec![
            ("clone the repo", S::Completed),
            ("run the test suite", S::InProgress),
            ("fix the flaky fixture", S::Pending),
        ]);
        let block =
            todo_reinjection_block(Some(&store), uuid::Uuid::nil(), Some(uuid::Uuid::nil()))
                .unwrap();
        assert!(block.starts_with("<todo_list source=\"todo_write\">"));
        assert!(block.ends_with("</todo_list>"));
        // Original (model-written) order preserved under the cap.
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines[1], "- [completed] clone the repo 0");
        assert_eq!(lines[2], "- [in_progress] run the test suite 1");
        assert_eq!(lines[3], "- [pending] fix the flaky fixture 2");
        assert_eq!(lines[4], "Progress: 1/3 completed");
    }

    #[test]
    fn todo_block_truncates_past_ten_by_rank() {
        use TodoStatus as S;
        let mut spec = vec![("c", S::Completed); 7];
        spec.extend(vec![("p", S::Pending); 4]);
        spec.push(("i", S::InProgress));
        let store = todo(spec);
        let block =
            todo_reinjection_block(Some(&store), uuid::Uuid::nil(), Some(uuid::Uuid::nil()))
                .unwrap();
        let lines: Vec<&str> = block.lines().collect();
        // 1 in_progress + 4 pending + 5 completed shown; 2 completed hidden.
        assert_eq!(lines[1], "- [in_progress] i 11");
        assert!(lines[2].starts_with("- [pending] p"));
        assert!(lines[10].starts_with("- [completed] c"));
        assert_eq!(lines[11], "… 2 more");
        assert_eq!(lines[12], "Progress: 7/12 completed");
    }

    #[test]
    fn todo_block_absent_without_a_list() {
        use TodoStatus as S;
        // No store wired.
        assert!(todo_reinjection_block(None, uuid::Uuid::nil(), Some(uuid::Uuid::nil())).is_none());
        // No session bound.
        let store = todo(vec![("a", S::Pending)]);
        assert!(todo_reinjection_block(Some(&store), uuid::Uuid::nil(), None).is_none());
        // Session with no list.
        assert!(
            todo_reinjection_block(Some(&store), uuid::Uuid::nil(), Some(uuid::Uuid::new_v4()))
                .is_none()
        );
        // Cleared list (empty write).
        let cleared = Arc::new(TodoStore::new());
        cleared.write(uuid::Uuid::nil(), uuid::Uuid::nil(), vec![]);
        assert!(
            todo_reinjection_block(Some(&cleared), uuid::Uuid::nil(), Some(uuid::Uuid::nil()))
                .is_none()
        );
        // A different user replaying the same session header sees
        // nothing (the key carries the authenticated user).
        let other_user = uuid::Uuid::new_v4();
        assert!(
            todo_reinjection_block(Some(&store), other_user, Some(uuid::Uuid::nil())).is_none()
        );
    }

    #[test]
    fn summary_with_todos_appends_unless_already_injected() {
        let store = todo(vec![("a", TodoStatus::Pending)]);
        let block =
            todo_reinjection_block(Some(&store), uuid::Uuid::nil(), Some(uuid::Uuid::nil()))
                .unwrap();

        let messages = json!([{"role": "user", "content": "hi"}]);
        let messages: Vec<Value> = messages.as_array().unwrap().clone();
        let out = summary_with_todos("summary".to_string(), &messages, Some(block.clone()));
        assert!(out.starts_with("summary\n\n"));
        assert!(out.contains(&block));

        // The head already carries the block (pre-send shrink path):
        // no second copy.
        let with_block = vec![json!({"role": "system", "content": block})];
        let out = summary_with_todos("summary".to_string(), &with_block, Some(block));
        assert_eq!(out, "summary");

        // No block at all: the summary passes through.
        let out = summary_with_todos("summary".to_string(), &messages, None);
        assert_eq!(out, "summary");
    }

    #[test]
    fn inject_todo_block_lands_in_the_head_system_region() {
        let mut body = json!({
            "messages": [
                {"role": "system", "content": "admin"},
                {"role": "user", "content": "one"},
                {"role": "assistant", "content": "two"},
            ]
        });
        inject_todo_block_after_head(&mut body, "<todo_list source=\"todo_write\">x</todo_list>");
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["content"], "admin");
        assert!(msgs[1]["content"].as_str().unwrap().contains("<todo_list"));
        assert_eq!(msgs[2]["content"], "one");
        // The injected message counts as a system message for every
        // later split_units (never dropped by a subsequent shrink).
        let (system_count, _) = split_units(&body_messages(&body));
        assert_eq!(system_count, 2);
    }

    #[test]
    fn split_persisted_turn_keeps_a_single_round_answer_clean() {
        let rounds = vec!["Réponse finale".to_string()];
        let (content, reasoning) = split_persisted_turn(&rounds, "Réponse finale", "");
        assert_eq!(content, "Réponse finale");
        assert_eq!(reasoning, None);
    }

    #[test]
    fn split_persisted_turn_falls_back_to_the_whole_turn() {
        assert_eq!(
            split_persisted_turn(&[], "texte du tour", ""),
            ("texte du tour".to_string(), None)
        );
        let rounds = vec!["narration".to_string(), String::new()];
        assert_eq!(
            split_persisted_turn(&rounds, "narration", ""),
            ("narration".to_string(), None)
        );
    }

    #[test]
    fn split_persisted_turn_persists_the_reasoning_channel_trace() {
        let rounds = vec!["Réponse finale".to_string()];
        let (content, reasoning) =
            split_persisted_turn(&rounds, "Réponse finale", "Hmm, je vérifie d'abord.");
        assert_eq!(content, "Réponse finale");
        assert_eq!(reasoning.as_deref(), Some("Hmm, je vérifie d'abord."));
    }

    #[test]
    fn split_persisted_turn_excludes_narration_from_reasoning() {
        let rounds = vec![
            "Je lis les fichiers.".to_string(),
            "Voici la réponse.".to_string(),
        ];
        let (content, reasoning) =
            split_persisted_turn(&rounds, &rounds.concat(), "Je pense d'abord.");
        assert_eq!(content, "Voici la réponse.");
        assert_eq!(
            reasoning.as_deref(),
            Some("Je pense d'abord."),
            "the real trace persists; the narration round does not"
        );
    }

    #[test]
    fn build_turn_blocks_orders_reasoning_text_and_tools() {
        let rounds = vec![
            "Je lis les fichiers.".to_string(),
            "".to_string(),
            "Voici la réponse.".to_string(),
        ];
        let calls = vec![
            vec!["call_1".to_string(), "call_2".to_string()],
            vec!["call_3".to_string()],
            vec![],
        ];
        let blocks = build_turn_blocks("trace", &rounds, &calls);
        let kinds: Vec<&str> = blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["reasoning", "text", "tool", "tool", "tool", "text"],
            "the empty narration round contributes no text block"
        );
        let ordinals: Vec<i64> = blocks.iter().map(|b| b.ordinal).collect();
        assert_eq!(ordinals, (0..blocks.len() as i64).collect::<Vec<_>>());
        assert_eq!(blocks[0].payload, "trace");
        assert_eq!(blocks[1].payload, "Je lis les fichiers.");
        assert_eq!(blocks[2].payload, r#"{"tool_call_id":"call_1"}"#);
        assert_eq!(blocks[5].payload, "Voici la réponse.");
    }

    #[test]
    fn build_turn_blocks_skips_empty_reasoning_and_single_round() {
        let rounds = vec!["Seule réponse.".to_string()];
        let calls: Vec<Vec<String>> = vec![vec![]];
        let blocks = build_turn_blocks("   ", &rounds, &calls);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, "text");
        assert_eq!(blocks[0].payload, "Seule réponse.");
    }

    struct StubAgent {
        name: &'static str,
    }

    #[async_trait]
    impl Agent for StubAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters_schema(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }
        async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
            Ok("{}".to_string())
        }
    }

    fn registry_with(names: &[&'static str]) -> AgentRegistry {
        let mut reg = AgentRegistry::empty();
        for n in names {
            reg.push_agent(StubAgent { name: n });
        }
        reg
    }

    #[test]
    fn suggest_similar_matches_mcp_prefixed_stale_name() {
        let reg = registry_with(&[
            "get_weather",
            "mcp_shortcut_list_stories",
            "mcp_shortcut_get_story",
            "mcp_github_list_repos",
        ]);
        let s = suggest_similar_tool_names(&reg, "shortcut_list_stories");
        assert_eq!(s, vec!["mcp_shortcut_list_stories".to_string()]);
    }

    #[test]
    fn rebuild_drops_search_tools_when_blocked() {
        let reg = registry_with(&[SEARCH_TOOLS_NAME, "get_weather"]);
        let router = ToolsRouter::from_registry(&reg);
        let discovered = DiscoveredTools::new();
        let mut body = json!({
            "messages": [{"role": "user", "content": "weather"}],
            "tools": [{"type": "function", "function": {"name": SEARCH_TOOLS_NAME}}],
        });
        rebuild_tools_for_next_round(
            &mut body,
            Some(&reg),
            Some(&router),
            Some(&discovered),
            None,
            false,
            &[],
        );
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools[0]["function"]["name"], SEARCH_TOOLS_NAME);
        rebuild_tools_for_next_round(
            &mut body,
            Some(&reg),
            Some(&router),
            Some(&discovered),
            None,
            true,
            &[],
        );
        let tools = body["tools"].as_array().unwrap();
        assert!(
            tools
                .iter()
                .all(|t| t["function"]["name"] != SEARCH_TOOLS_NAME),
            "blocked rebuild must not carry search_tools, got {tools:?}"
        );
        assert!(tools.iter().any(|t| t["function"]["name"] == "get_weather"));
    }

    #[test]
    fn rebuild_keeps_pinned_tools_and_dedups_them() {
        let reg = registry_with(&[SEARCH_TOOLS_NAME, "local_grep"]);
        let router = ToolsRouter::from_registry(&reg);
        let discovered = DiscoveredTools::new();
        let mut body = json!({
            "messages": [
                {"role": "user", "content": "local_grep"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "t1", "type": "function", "function": {"name": "local_grep", "arguments": "{}"}}
                ]},
            ],
            "tools": [{"type": "function", "function": {"name": SEARCH_TOOLS_NAME}}],
        });
        rebuild_tools_for_next_round(
            &mut body,
            Some(&reg),
            Some(&router),
            Some(&discovered),
            None,
            false,
            &["local_grep"],
        );
        let tools = body["tools"].as_array().unwrap();
        let grep_count = tools
            .iter()
            .filter(|t| t["function"]["name"] == "local_grep")
            .count();
        assert_eq!(
            grep_count, 1,
            "pinned local_grep must appear exactly once despite router hit + history, got {tools:?}"
        );
    }

    #[test]
    fn search_only_round_detection() {
        let s = Some(SEARCH_TOOLS_NAME.to_string());
        let other = Some("get_weather".to_string());
        assert!(round_is_search_only(std::slice::from_ref(&s)));
        assert!(round_is_search_only(&[s.clone(), s.clone()]));
        assert!(!round_is_search_only(&[s.clone(), other.clone()]));
        assert!(!round_is_search_only(&[other]));
        assert!(!round_is_search_only(&[None]));
        assert!(!round_is_search_only(&[]));
    }

    #[test]
    fn search_loop_stop_message_is_unambiguous() {
        let msg = search_loop_stop_message(3);
        assert!(msg.contains("[stop]"));
        assert!(msg.contains("3"));
        assert!(msg.contains("Do NOT call `search_tools` again"));
        assert!(msg.contains("exact `name`"));
    }

    #[test]
    fn suggest_similar_falls_back_to_substring_and_caps() {
        let reg = registry_with(&["weather_forecast", "forecast_weather_city", "calculate"]);
        let s = suggest_similar_tool_names(&reg, "weather");
        assert!(s.contains(&"weather_forecast".to_string()));
        assert!(s.len() <= 3);
        assert!(suggest_similar_tool_names(&reg, "zzzz").is_empty());
        assert!(suggest_similar_tool_names(&reg, "").is_empty());
    }

    // ----------------------------------------------------------------
    // AR2 — round-open retry with exponential backoff
    // ----------------------------------------------------------------

    #[test]
    fn retry_backoff_doubles_per_attempt() {
        assert_eq!(retry_backoff_for(500, 1), 500);
        assert_eq!(retry_backoff_for(500, 2), 1_000);
        assert_eq!(retry_backoff_for(500, 3), 2_000);
        assert_eq!(retry_backoff_for(500, 4), 4_000);
        // Saturating: an oversized base cannot overflow the schedule.
        assert_eq!(retry_backoff_for(u64::MAX, 2), u64::MAX);
    }

    #[tokio::test]
    async fn post_round_with_retry_retries_5xx_then_succeeds() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let attempts = Arc::new(AtomicU32::new(0));
        let counter = attempts.clone();
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let counter = counter.clone();
                async move {
                    let n = counter.fetch_add(1, Ordering::Relaxed);
                    if n < 2 {
                        (StatusCode::SERVICE_UNAVAILABLE, "upstream busy")
                    } else {
                        (StatusCode::OK, "data: [DONE]\n\n")
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}/v1/chat/completions");
        let http = reqwest::Client::new();
        // The config floor keeps the backoff (100 ms base) cheap; the
        // two failed attempts add ~300 ms to the test.
        let resp = post_round_with_retry(
            &http,
            &url,
            &reqwest::header::HeaderMap::new(),
            "{}",
            2,
            100,
        )
        .await
        .expect("the third attempt must succeed");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(attempts.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn post_round_with_retry_gives_up_after_max_retries() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let attempts = Arc::new(AtomicU32::new(0));
        let counter = attempts.clone();
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::Relaxed);
                    (StatusCode::SERVICE_UNAVAILABLE, "always busy")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}/v1/chat/completions");
        let http = reqwest::Client::new();
        // max_retries = 1 → one initial attempt + one retry = 2 total;
        // the last 503 response surfaces to the existing error path.
        let resp = post_round_with_retry(
            &http,
            &url,
            &reqwest::header::HeaderMap::new(),
            "{}",
            1,
            100,
        )
        .await
        .expect("the response itself is not an error");
        assert_eq!(resp.status().as_u16(), 503);
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn post_round_with_retry_does_not_retry_4xx() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let attempts = Arc::new(AtomicU32::new(0));
        let counter = attempts.clone();
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::Relaxed);
                    (StatusCode::BAD_REQUEST, "bad model")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}/v1/chat/completions");
        let http = reqwest::Client::new();
        // 400 is the upstream rejecting the request — retrying would
        // just burn quota, so exactly one attempt is made.
        let resp = post_round_with_retry(
            &http,
            &url,
            &reqwest::header::HeaderMap::new(),
            "{}",
            3,
            100,
        )
        .await
        .expect("the response itself is not an error");
        assert_eq!(resp.status().as_u16(), 400);
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn post_round_with_retry_retries_connection_errors() {
        // Nothing listens on port 1 — every attempt fails at the
        // connect level. max_retries = 1 → 2 attempts, then the error
        // surfaces.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let err = post_round_with_retry(
            &http,
            "http://127.0.0.1:1/v1/chat/completions",
            &reqwest::header::HeaderMap::new(),
            "{}",
            1,
            100,
        )
        .await
        .unwrap_err();
        assert!(
            err.is_connect(),
            "expected a connect-level error, got {err:?}"
        );
    }
}

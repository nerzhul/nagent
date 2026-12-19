//! `llm::proxy` — the top-level HTTP handlers for `/v1/*`.
//!
//! - [`chat_completions`] is the streaming OpenAI-compatible proxy;
//!   it owns the SSE response body and hands the upstream byte
//!   stream to [`crate::llm::tool_loop::run_tool_loop`].
//! - [`models_list`] proxies the upstream's `/v1/models` list (or
//!   returns a single fallback when the upstream is unreachable).
//! - [`agents_list`] is the read-only agent list, re-exported from
//!   [`crate::agents::routes`]. There is no direct-invoke route in any
//!   build (AGENTS.md §9); agents are invoked in-process by the tool
//!   loop and the blueprint runtime.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::agents::{AgentRegistryNewtype, ResolverSecretSource, SubtaskLlmSource};
use crate::config::ReasoningDefaultLevel;
use crate::llm::client::{LlmError, parse_chat_session_header};
use crate::llm::debug_log::{ToolDebugLog, obj as dbg_obj, tool_names};
use crate::llm::discovered_tools::DiscoveredTools;
use crate::llm::permission::run_permission_intercept;
use crate::llm::prompt::{
    SANDBOX_PINNED_LOCAL_TOOLS, inject_default_system_prompt, inject_plan_mode_block,
};
use crate::llm::provider::adapt_request_body;
use crate::llm::sse::sse_context_compacted_event;
use crate::llm::tool_loop::{
    PreSendGateCtx, ToolLoopCtx, filter_tools_for_plan_mode, pre_send_shrink, run_tool_loop,
};
use crate::state::AppState;
use crate::state::ArcDiscoveredToolsStore;
use crate::state::ArcPermissionStore;
use crate::state::{
    ArcAgentsConfig, ArcLlmState, ArcServices, OptArcAgentRegistry, OptArcAuthState,
};

/// Subset of the OpenAI chat request we care about.
///
/// We do **not** proxy the full schema; the few fields we don't
/// understand (e.g. `tools`, `functions`, `logit_bias`) are simply
/// ignored by the upstream and don't need validation here.
#[derive(Debug, Deserialize)]
#[allow(dead_code)] // `messages` is read implicitly via re-serialisation below.
struct ChatRequest {
    #[serde(default)]
    messages: Vec<serde_json::Value>,
    #[serde(default)]
    stream: Option<bool>,
    #[serde(default)]
    model: Option<String>,
}

mod persistence;
/// Round-level `tools=[]` builder + its tests.
/// Extracted in the P1-5 decomposition; re-exported here so the
/// `crate::llm::proxy::build_tools_for_round*` paths stay stable.
mod round_zero;

mod user_blocks;

mod sandbox;

/// @-mention context injection.
mod mentions;

/// X14 multimodal image-marker injection (`[image:<uuid>]` →
/// `image_url` content parts). Runs after the store rebuild.
mod images;

mod tools;
pub(crate) use tools::{build_tools_for_round, build_tools_for_round_opts};

/// `POST /v1/chat/completions` — OpenAI-compatible streaming proxy.
///
/// Only `stream=true` is supported (the proxy exists to stream).
/// The `model` field is honoured when present; otherwise the
/// server-configured default model is used. `auth_user` is
/// threaded into the tool loop for per-user agents
/// (`read_document`, `caldav_*`, `x_timeline`, …) — see
/// [`run_tool_loop`] for the user-scoping consequences.
///
/// `auth_user` is `None` on the `auth.enabled = false` trust boundary
/// or in direct integration tests; the per-round `UserContext` then
/// uses `Uuid::nil()` (per-user agents surface a clear tool error —
/// see [`run_tool_loop`]).
// Axum handler: each `State`/extractor is its own parameter, so the
// 10-argument signature is imposed by the framework's extractor
// stack, not by a design smell.
#[allow(clippy::too_many_arguments)]
pub async fn chat_completions(
    State(app): State<std::sync::Arc<AppState>>,
    State(llm_state): State<ArcLlmState>,
    State(agents): State<OptArcAgentRegistry>,
    State(agents_cfg): State<ArcAgentsConfig>,
    State(services): State<ArcServices>,
    State(auth_state): State<OptArcAuthState>,
    State(permission_store): State<ArcPermissionStore>,
    State(discovered_tools): State<ArcDiscoveredToolsStore>,
    auth_user: Option<axum::Extension<crate::auth::session::AuthUser>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LlmError> {
    let llm = &llm_state.client;

    let req: ChatRequest = serde_json::from_slice(&body)
        .map_err(|e| LlmError::BadRequest(format!("invalid json body: {e}")))?;

    match req.stream {
        Some(true) => {}
        Some(false) => {
            return Err(LlmError::BadRequest(
                "stream must be true; this proxy only supports streaming responses".into(),
            ));
        }
        None => {
            return Err(LlmError::BadRequest(
                "missing `stream` field; this proxy only supports streaming responses".into(),
            ));
        }
    }

    // Read the chat-session id from the dedicated header (set by
    // `chat.js` on every `/v1/*` request). When present, thread
    // it into the per-tool-round `UserContext` so agents like
    // `read_document` can scope their queries to the right
    // session. A missing / malformed header is non-fatal — the
    // session-scoped agents will then return a tool error and
    // the LLM can recover.
    let chat_session_id = parse_chat_session_header(&headers);

    // resolve the upstream provider for
    // this request — the `x-llm-provider` header wins, then a
    // `provider/model` full id in the body's `model` field, else the
    // `internal` instance provider. The resolved config drives the
    // upstream URL, the outbound Authorization header and the
    // request-body adaptation below.
    let resolved = crate::llm::resolve::resolve_upstream(
        app.llm.as_ref(),
        auth_state.0.as_deref(),
        auth_user.as_ref().map(|axum::Extension(u)| u.id),
        &headers,
        req.model.clone(),
    )
    .await?;
    let cfg = resolved.cfg.clone();
    let model = resolved.model.clone();
    // Persist the selection on the chat session (best-effort, so a
    // reopened session resumes on the same provider). `None` clears
    // back to `internal`.
    if let (Some(axum::Extension(user)), Some(auth), Some(sid)) =
        (auth_user.as_ref(), auth_state.0.as_ref(), chat_session_id)
    {
        let provider = (resolved.provider_id != crate::llm::providers::INTERNAL_PROVIDER_ID)
            .then(|| resolved.provider_id.clone());
        if let Err(e) = auth
            .store
            .for_user(user.id)
            .chat_sessions()
            .set_llm_provider(&sid.to_string(), provider.as_deref())
            .await
        {
            warn!(error = %e, "failed to persist chat session llm_provider; continuing");
        }
    }

    let mut forward_body = serde_json::from_slice::<Value>(&body)
        .map_err(|e| LlmError::BadRequest(format!("invalid json body: {e}")))?;
    if let Some(obj) = forward_body.as_object_mut() {
        obj.insert("model".into(), json!(model));
        obj.insert("stream".into(), json!(true));
    }
    // Drop the `services` shadow so the parameter is used.
    let _ = services;

    // Plan/Act mode: `body.plan_mode` is a
    // server-side-only switch — the key is removed here so it never
    // reaches the upstream; the tool loop filters the tool surface to
    // the read-only set and gates dispatch on it. The prompt block
    // tells the model the same contract so it plans instead of
    // attempting mutations.
    let plan_mode = forward_body
        .as_object_mut()
        .and_then(|obj| obj.remove("plan_mode"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if plan_mode {
        // the read-only surface named in the
        // block is the INTERSECTION of the static plan-mode set and the
        // registered agents (an unregistered `spec_write` must not be
        // dangled to the model), and the spec-first routing only fires
        // when the loop is actually available — tool registered AND
        // its source wired.
        let registered: Vec<String> = agents
            .0
            .as_ref()
            .map(|arc| {
                arc.iter()
                    .into_iter()
                    .map(|a| a.name().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let surface: Vec<&str> = crate::llm::prompt::PLAN_MODE_TOOLS
            .iter()
            .copied()
            .filter(|t| registered.iter().any(|r| r.as_str() == *t))
            .collect();
        let spec_first = app.specs.is_some() && registered.iter().any(|r| r == "spec_write");
        inject_plan_mode_block(&mut forward_body, &surface, spec_first);
    }

    // Prepend the admin-configured system prompt (env `LLM_SYSTEM_PROMPT`
    // or TOML `[llm].system_prompt`) as `messages[0]`. The browser's
    // "Additional instructions" textarea is appended *after* this by
    // `chat.js`, so the admin's prompt stays authoritative. Done once
    // here; the tool loop below reuses the same `forward_body` for
    // every round, so the prepend propagates automatically.
    inject_default_system_prompt(&mut forward_body, cfg.system_prompt.as_deref());
    // Server-side default reasoning level:
    // injected exactly as the client would send it, then gated by the
    // capability map like any client-supplied choice.
    if forward_body.get("reasoning").is_none()
        && !matches!(cfg.reasoning_default, ReasoningDefaultLevel::Auto)
    {
        forward_body["reasoning"] = json!({ "level": cfg.reasoning_default.as_str() });
    }
    adapt_request_body(&mut forward_body, &cfg);

    // Stage 4 — per-user prompt blocks (reply language, memories,
    // skills, Shortcut story language) + the privacy kill-switch
    // strips (P1-5 extraction; every read is best-effort — a failed
    // lookup logs and skips, never fails the turn).
    user_blocks::inject_user_blocks(
        &mut forward_body,
        &cfg,
        &llm_state,
        &agents_cfg,
        auth_user.as_ref(),
        &auth_state,
    )
    .await;

    // Stage 5 — per-request dev sandbox resolution (P1-5
    // extraction): ownership-checked attach, the ephemeral hint,
    // project rules, the project-memory recall, the worktree
    // binding and the H7 verify command all live in `sandbox`.
    let sandbox_resolution = sandbox::resolve_sandbox(
        &mut forward_body,
        &app,
        auth_user.as_ref(),
        &auth_state,
        &agents,
        &llm_state,
        chat_session_id,
    )
    .await?;
    // resolve the `@file:` / `@folder:` /
    // `@url:` / `@diff` / `@doc:` mentions of the last user message
    // and inject their content as one fenced, untrusted-marked
    // ephemeral system block. Runs after the sandbox resolution (it
    // consumes the resolved root + worktree binding) and never fails
    // the turn — a bad mention becomes an error note in the block.
    mentions::resolve_and_inject(
        &mut forward_body,
        &app,
        &auth_state,
        &llm_state,
        auth_user.as_ref(),
        &sandbox_resolution,
        chat_session_id,
    )
    .await;
    let sandbox::SandboxResolution {
        attach: sandbox_attach,
        verify_command,
        chat_worktree_root,
        project_key,
        sandbox_id: _,
    } = sandbox_resolution;

    if let Some(obj) = forward_body.as_object_mut() {
        let pinned: &[&str] = if sandbox_attach.is_some() {
            SANDBOX_PINNED_LOCAL_TOOLS
        } else {
            &[]
        };
        let router_ref = llm_state.tools_router.as_deref();
        let initial_tools = build_tools_for_round(
            agents.0.as_ref().map(|arc| arc.as_ref()),
            router_ref,
            &DiscoveredTools::new(),
            None,
            "",
            pinned,
        );
        if !initial_tools.is_empty() {
            let client_tools = obj
                .get("tools")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut merged = initial_tools;
            // Append client tools verbatim — server tools take
            // precedence on name collisions to keep the wire-format
            // consistent for the LLM.
            merged.extend(client_tools);
            obj.insert("tools".into(), Value::Array(merged));
        }
    }
    // Plan/Act mode: round 0 ships the
    // read-only surface only; rounds 1+ re-apply the filter in the
    // tool loop after every rebuild.
    if plan_mode {
        filter_tools_for_plan_mode(&mut forward_body);
    }

    // Forward a few well-known request headers. `Authorization` is
    // handled separately so we never leak the server-side key when it
    // is unset.
    let mut fwd = reqwest::header::HeaderMap::new();
    if let Some(ct) = headers.get(header::CONTENT_TYPE) {
        fwd.insert(header::CONTENT_TYPE, ct.clone());
    } else {
        fwd.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    // Outbound auth header from the *resolved* provider's key
    // (internal or user). Anthropic uses `x-api-key`; every other
    // provider uses `Authorization: Bearer`. The key itself never
    // enters a log or error string (AGENTS.md §6).
    for (name, value) in crate::llm::anthropic::auth_headers(&cfg) {
        fwd.insert(name, value);
    }

    // anthropic providers speak
    // `/v1/messages`, not `/v1/chat/completions`.
    let upstream_url = crate::llm::anthropic::request_url(&cfg);

    let timeout = cfg.request_timeout;
    let max_rounds = llm_state.cfg.llm_max_tool_rounds;
    // Plan R8 follow-up: max number of auto-continue rounds when the
    // reasoning stream hits `finish_reason: "length"` mid-reasoning.
    // See `tool_loop::run_tool_loop` for the heuristic and
    // `docs/llm-configuration.md` for the full contract.
    let max_auto_continues = llm_state.cfg.llm_max_auto_continues;
    // Lazy re-registration of the caller's per-user MCP servers. A
    // server that was unreachable at boot contributes zero
    // `mcp_<name>_*` agents until retried; without this hook the
    // router / `search_tools` can never surface them and the LLM loops
    // on stale names ("router isn't listing the Shortcut tools").
    // Must run BEFORE the registry is cloned into the tool loop
    // below so the new agents are visible to this very request.
    // Best-effort: failures are logged and cooled down inside the
    // helper; the chat request is never blocked on them.
    #[cfg(feature = "mcp-agent")]
    {
        let uid = auth_user
            .as_ref()
            .map(|axum::Extension(u)| u.id)
            .unwrap_or_else(uuid::Uuid::nil);
        if uid != uuid::Uuid::nil()
            && let (Some(mcp), Some(auth)) = (app.mcp.as_ref(), auth_state.0.as_ref())
            && let Some(key) = auth.credentials_key.as_ref()
        {
            crate::mcp::ensure_user_servers_registered(
                mcp,
                &auth.store,
                key,
                uid,
                llm_state.tools_router.as_ref(),
            )
            .await;
        }
    }
    let agents = agents.0.clone().map(|arc| (*arc).clone());

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);

    let http = llm.http.clone();
    // SEV 2 fix: thread the authenticated user id into the tool
    // loop. `auth_user` is `None` on the `auth.enabled = false`
    // path (and the integration tests that don't mount the
    // RequireAuth middleware); fall back to `Uuid::nil()` so the
    // per-user agents surface a clear tool error instead of
    // panicking. Resolved before the pre-send gate below because the
    // todo re-injection keys its store on the authenticated
    // `(user, session)` pair.
    let user_id = auth_user
        .map(|axum::Extension(u)| u.id)
        .unwrap_or_else(uuid::Uuid::nil);
    // The pre-send context gate runs AFTER the store rebuild below
    // (P0-1): it then sees the authoritative conversation — the
    // persisted summary + the replayed tail when the session has a
    // compaction row — and its persisted marker aligns against the
    // same replay. See the `pre_send_shrink` call site after the
    // rebuild block.
    let headers_clone = fwd.clone();
    let url_clone = upstream_url.clone();
    // handle on the per-user permanent tool
    // grants table, gated by the operator kill-switch. `None` on the
    // `auth.enabled = false` trust boundary or when
    // `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false` — the tool loop
    // and the permission intercept then behave exactly as before.
    let tool_perms = if cfg.allow_permanent_tool_permissions {
        app.auth.as_ref().map(|a| a.store.clone())
    } else {
        None
    };
    // the chat-session worktree
    // lifecycle for the `local_git_worktree` tool. Wired when
    // `[sandboxes]` is enabled and the auth DB is reachable — the
    // service resolves the sandbox from the session's own binding,
    // so the LLM never sends a sandbox id or a worktree path.
    let chat_worktrees: Option<std::sync::Arc<dyn nagent_agents::agents::ChatWorktreeSource>> =
        match (app.sandboxes.as_ref(), app.auth.as_ref()) {
            (Some(sb), Some(auth)) => Some(std::sync::Arc::new(
                crate::sandboxes::chat_worktree::ChatWorktreeService::new(
                    auth.store.clone(),
                    sb.clone(),
                ),
            )),
            _ => None,
        };
    // the spec-first-loop source for the
    // `spec_write` tool. Wired when `[specs]` is on (the state already
    // carries the store + sandboxes + hub); the service resolves the
    // session's worktree from the session binding, so the LLM never
    // sends a path, a sandbox id or a stage.
    let spec_source: Option<std::sync::Arc<dyn nagent_agents::agents::SpecSource>> =
        app.specs.as_ref().map(|sp| {
            std::sync::Arc::new(crate::specs::source::SpecWriteService::new(sp.clone()))
                as std::sync::Arc<dyn nagent_agents::agents::SpecSource>
        });
    // Wire the per-user credential resolver into the tool loop
    // so agents that read `ctx.secret(...)` (the caldav / email /
    // x integrations, the memory and skill sources, …) actually
    // hit the vault. The resolver lives on `AuthState` (built at boot
    // when `[auth.credentials].key` is configured); `None` on
    // the `auth.enabled = false` trust boundary and on the
    // integration tests that skip the credentials subsystem. The
    // adapter is `ResolverSecretSource`, the server-side
    // implementation of the agents crate's `SecretSource` trait.
    let resolver: Option<std::sync::Arc<dyn crate::agents::SecretSource>> = auth_state
        .0
        .as_ref()
        .and_then(|auth| auth.credential_resolver.clone())
        .map(|r| std::sync::Arc::new(ResolverSecretSource::new(r)) as _);
    // the per-user memory source is
    // wired into the LLM state at boot time
    // (`LlmState.memory_source`). The proxy threads it into the
    // per-tool-round `UserContext` so the four `memory_*` agents
    // can run; `None` here means the subsystem was killed
    // (`LLM_ALLOW_USER_MEMORY=false`) or the encryption key was
    // not loaded at boot, in which case the agents fail closed.
    let memory_source: Option<std::sync::Arc<dyn nagent_agents::agents::MemorySource>> =
        llm_state.memory_source.clone();
    // the per-project learned-memory source
    // + the resolved `project_key`, threaded into the tool loop so the
    // `project_memory_*` / `project_recall` agents can run. `None`
    // source = killed (`LLM_ALLOW_USER_MEMORY=false`); `None` key = no
    // sandbox attached or memory off — the agents then fail closed.
    let project_memory_source: Option<
        std::sync::Arc<dyn nagent_agents::agents::ProjectMemorySource>,
    > = llm_state.project_memory_source.clone();
    // `project_key` (resolved above) is moved into the tool loop below.
    // the tool loop is now generic over
    // `Agent::requires_confirmation`. The cross-agent rule (e.g.
    // "`read_document` → `web_fetch` needs confirmation") lives
    // entirely in the `web_fetch` agent's own impl + reads
    // `cfg.web_fetch.allowlist` directly via its captured
    // `WebFetchAgentConfig`. No allowlist needs to be threaded through
    // the tool loop here.

    // Permission intercept: drive any decision sentinel at the
    // start of the latest user message BEFORE the upstream round
    // begins. The helper pushes synthetic `tool_call` /
    // `tool_result` SSE frames into the response channel (so the
    // chat UI sees the approval outcome immediately) and returns
    // a new body with the sentinel stripped and the synthetic
    // tool round spliced in; `None` here is the fallback when no
    // sentinel was present. This MUST run before the first upstream
    // request below: round 0 is sent with `body_for_loop`, so the
    // model never sees the raw `[APPROVE:…]` sentinel and cannot
    // re-emit the just-approved tool call (which the loop would then
    // refuse again, since the intercept already consumed the pending
    // entry).
    // The client's last user message, extracted BEFORE the permission
    // intercept consumes `forward_body`: the persisted user message
    // must come from the original body (the intercept can strip the
    // approval sentinel and append a synthetic servable-tail nudge).
    let persist_last_user = forward_body
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|a| {
            a.iter()
                .rev()
                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                .cloned()
        });
    // The tool loop re-applies the provider adapter on the body before
    // every round it opens itself, so it needs the *resolved* config
    // (user providers included), not the internal one.
    let llm_cfg = std::sync::Arc::new(cfg.clone());
    // the subtask LLM runner for
    // the `task_spawn` agent's nested loop, bound to THIS request's
    // resolved upstream (same provider, model and key). Built once per
    // request: the in-loop dispatch attaches it to every per-round
    // `UserContext`, and the approval intercept below needs it too —
    // a parked `task_spawn` approval runs the same nested loop.
    let subtask_llm: Option<std::sync::Arc<dyn SubtaskLlmSource>> = Some(std::sync::Arc::new(
        crate::llm::subtask::UpstreamRunner::new(http.clone(), model.clone(), llm_cfg.clone()),
    ));
    // The per-spawn subtask model resolver: the selection ladder
    // (tool argument > per-user Settings preference > operator
    // default > this request's model) behind the operator allowlist,
    // resolved at spawn time against the caller's own catalog.
    let subtask_resolver: Option<std::sync::Arc<dyn nagent_agents::agents::SubtaskLlmResolver>> =
        subtask_llm.clone().map(|parent| {
            std::sync::Arc::new(crate::llm::subtask::ServerSubtaskResolver::new(
                http.clone(),
                app.clone(),
                Some(user_id),
                parent,
                format!("{}/{}", resolved.provider_id, model),
            )) as std::sync::Arc<dyn nagent_agents::agents::SubtaskLlmResolver>
        });
    let (mut body_for_loop, perm_pre_frames) = match run_permission_intercept(
        &forward_body,
        agents.as_ref(),
        chat_session_id,
        user_id,
        resolver.clone(),
        permission_store.0.clone(),
        tool_perms.clone(),
        cfg.allow_permanent_tool_permissions,
        // parked approvals on sandbox tools run
        // with the same confinement as in-loop dispatches.
        sandbox_attach.clone(),
        // so a parked `project_memory_forget`
        // approval re-invokes with the project-memory wiring.
        project_memory_source.clone(),
        project_key.clone(),
        // so a parked `task_spawn`
        // approval can run its nested loop.
        subtask_llm.clone(),
        // so a parked `task_spawn`
        // approval resolves its model through the same ladder.
        subtask_resolver.clone(),
    )
    .await
    {
        Some((new_body, frames)) => (new_body, frames),
        None => (forward_body, Vec::new()),
    };

    // Roadmap P0-1: the client re-sends the full history every turn,
    // including raw `role: "tool"` output; cap those messages server-side
    // (same summarizer as in-loop results) so a dev session with big
    // build logs does not blow the model's context window. Untrusted
    // input, same rules as in-loop results (AGENTS.md §6).
    let summarized_tools =
        crate::llm::tool_output::summarize_client_tool_history(&mut body_for_loop, &cfg);
    if summarized_tools > 0 {
        info!(
            summarized_tools,
            "chat: summarized oversized client-sent tool history before round 0"
        );
    }

    // Stages 11-12 — turn persistence + the L7 store rebuild (P1-5
    // extraction). The handles feed the pre-send gate below and the
    // tool-loop wiring further down.
    let persistence::ChatStoreHandles {
        chat_messages,
        chat_tool_events,
        chat_compactions,
        chat_blocks,
    } = persistence::chat_store_handles(&app, user_id);
    persistence::persist_turn_user_message(
        &app,
        chat_session_id,
        user_id,
        persist_last_user.as_ref(),
        chat_messages.as_ref(),
    )
    .await;
    persistence::strip_client_message_ids(&mut body_for_loop);
    persistence::rebuild_conversation_in_body(
        &mut body_for_loop,
        chat_session_id,
        &chat_messages,
        &chat_tool_events,
        &chat_compactions,
    )
    .await;

    // Pre-send gate: the rebuilt history can already sit at or above the
    // proactive share of the window before round 0 — P0-1 caps tool
    // content, not the whole history. The gate runs AFTER the rebuild
    // on purpose: it then sees the authoritative conversation
    // (summary + replayed tail when a compaction row exists), and its
    // persisted marker aligns against the same replay. It summarizes
    // through the same funnel as the in-loop compactions and falls
    // back to the shrink-drop when the summarizer fails.
    if let Some(compacted) = pre_send_shrink(
        &mut body_for_loop,
        PreSendGateCtx {
            cfg: &cfg,
            http: &http,
            todo_store: llm_state.todo_store.as_ref(),
            user_id,
            chat_session_id,
            chat_messages: chat_messages.as_ref(),
            chat_tool_events: chat_tool_events.as_ref(),
            chat_compactions: chat_compactions.as_ref(),
            // PM2 digest hook pieces (plan 1797586592010 §5.2): the
            // resolved project key, the writer port, and the auth DB
            // (for the per-user `memory_enabled` opt-in re-check).
            project_key: project_key.as_deref(),
            session_digest_writer: llm_state.session_digest_writer.as_ref(),
            digest_db: auth_state.0.as_ref().map(|a| &a.store),
        },
    )
    .await
    {
        let _ = tx
            .send(Ok(Bytes::from(sse_context_compacted_event(
                compacted.before_units,
                compacted.after_units,
                Some(compacted.estimated),
                Some(compacted.window),
                compacted.summarized,
            ))))
            .await;
    }

    let (tx_perm, rx_perm) =
        tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(perm_pre_frames.len().max(1));
    for frame in perm_pre_frames {
        let _ = tx_perm.send(Ok(frame)).await;
    }
    drop(tx_perm);

    // X14 — multimodal image markers. Runs AFTER the store rebuild
    // (the rebuild would otherwise overwrite the injection with the
    // text-only replay) and AFTER the pre-send gate (the gate's unit
    // accounting must not see base64 payloads it cannot compact).
    // The persisted history keeps the raw `[image:<uuid>]` text; only
    // this wire body carries the data URLs.
    images::inject_image_parts(&mut body_for_loop, &app, user_id, chat_session_id).await;

    // Stage 14 — open round 0 eagerly so a non-2xx surfaces as its
    // original HTTP status. The wire translation, the upstream error
    // mapping (model-not-found fan-out, context-exceeded) and the
    // stream wrap live in `round_zero` (P1-5 decomposition).
    let first_stream =
        round_zero::open_round_zero(llm, &cfg, &model, &upstream_url, &fwd, &body_for_loop).await?;

    // `request_start` event for the tool-call
    // debug log — the initial `tools=[]` with full schemas is the
    // discriminating signal when analysing "was `mcp_shortcut_*` even
    // offered to the model on round 0". No-op when the log is off.
    if let Some(dbg) = llm_state.tool_debug_log.as_ref() {
        dbg.event(
            chat_session_id,
            user_id,
            None,
            "request_start",
            dbg_obj(vec![
                (
                    "model",
                    body_for_loop.get("model").cloned().unwrap_or(Value::Null),
                ),
                ("upstream_url", json!(upstream_url)),
                (
                    "tools",
                    json!(tool_names(
                        body_for_loop.get("tools").unwrap_or(&Value::Null)
                    )),
                ),
                (
                    "tools_full",
                    body_for_loop.get("tools").cloned().unwrap_or(Value::Null),
                ),
                (
                    "messages",
                    body_for_loop
                        .get("messages")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
            ]),
        );
    }
    let tool_debug_log: Option<std::sync::Arc<ToolDebugLog>> = llm_state.tool_debug_log.clone();
    tokio::spawn(async move {
        run_tool_loop(ToolLoopCtx {
            http,
            headers: headers_clone,
            url: url_clone,
            initial_body: body_for_loop,
            llm_cfg,
            agents,
            max_rounds,
            max_auto_continues,
            idle_timeout: timeout,
            tx,
            first_stream,
            chat_session_id,
            user_id,
            resolver,
            memory_source,
            // per-project learned-memory
            // source + the resolved `project_key`.
            project_memory_source,
            project_key,
            // PM2 session-digest writer port
            // (plan 1797586592010 §5.1).
            session_digest_writer: llm_state.session_digest_writer.clone(),
            // per-user skills source.
            skill_source: llm_state.skill_source.clone(),
            // reminder / timer agent
            // sources (`None` when the subsystem is off — the six
            // agents fail closed).
            reminder_source: llm_state.reminder_source.clone(),
            timer_source: llm_state.timer_source.clone(),
            // the `task_spawn`
            // nested-loop runner (built above, per request).
            subtask_llm,
            // the per-spawn subtask
            // model resolver (built above, per request).
            subtask_resolver,
            // the shared todo store for the
            // post-compaction re-injection.
            todo_store: llm_state.todo_store.clone(),
            permission_store: permission_store.0,
            // permanent tool grants (kill-switch
            // gated when `tool_perms` was built above).
            tool_perms,
            tools_router: llm_state.tools_router.clone(),
            // per-session discovered-tools store.
            discovered_tools: Some(discovered_tools.0.clone()),
            // active dev sandbox for this request.
            sandbox: sandbox_attach,
            // post-write verify
            // command, set only when a sandbox is attached.
            verify_command,
            // chat-session worktree
            // lifecycle for the `local_git_worktree` tool.
            chat_worktrees,
            // spec-first-loop source for
            // the `spec_write` tool.
            specs: spec_source,
            // Plan/Act mode.
            plan_mode,
            // chat worktree root to checkpoint.
            checkpoint_root: chat_worktree_root,
            // tool-call debug log sink.
            tool_debug_log,
            // persist the final assistant
            // message at turn end.
            chat_messages,
            // Migration 0032: persist every tool result.
            chat_tool_events,
            // persist the compaction
            // summaries the funnels produce (migration 0003).
            chat_compactions,
            // Chat turn timeline UI phase 4: persist the ordered
            // block timeline of the final assistant turn (migration
            // 0043).
            chat_blocks,
            compact_requests: llm_state.compact_requests.clone(),
        })
        .await;
    });

    // Drain the pre-frames (if any) BEFORE the tool-loop output
    // so the chat UI sees the approval outcome first, then the LLM
    // summary. We model this with a small `Either` style channel
    // wrapper below.
    let rx = merge_pre_then_loop(rx_perm, rx);

    let body_stream = stream::unfold(rx, |mut rx| async move {
        match rx.recv().await {
            Some(Ok(chunk)) => Some((
                Ok::<Bytes, Box<dyn std::error::Error + Send + Sync>>(chunk),
                rx,
            )),
            Some(Err(e)) => Some((
                Err(Box::new(e) as Box<dyn std::error::Error + Send + Sync>),
                rx,
            )),
            None => None,
        }
    });

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        // Defeat nginx-style buffering even though no reverse proxy is
        // documented; cheap and protects future deployments.
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(body_stream))
        .expect("static response builder is valid"))
}

fn merge_pre_then_loop(
    pre: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    main: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        let mut pre = pre;
        let mut main = main;
        while let Some(item) = pre.recv().await {
            if tx.send(item).await.is_err() {
                return;
            }
        }
        while let Some(item) = main.recv().await {
            if tx.send(item).await.is_err() {
                return;
            }
        }
    });
    rx
}

// Fetch the upstream `/v1/models` and return the parsed list of
// model ids. Used by `crate::http::features::Features::from_state`
// to populate the `llm_models` field of `GET /api/features` so the
// frontend can paint the Discussion-mode model dropdown without a
// dedicated `/v1/models` round-trip.
//
// The fetch is bounded by `UPSTREAM_MODELS_TIMEOUT` — `/api/features`
// is on every page-load hot path, so we refuse to block the response
// on a slow / unreachable upstream. On timeout, network error, non-2xx
// upstream status, or any other parse failure we fall back to a
// single-entry list built around the operator-configured
// `[llm].default_model`. The fallback keeps the dropdown usable; a
// user who wants more models just fixes the upstream.
//
// Returning `Vec<String>` (not the raw OpenAI JSON envelope) lets the
// features endpoint serialise it directly without re-shaping.

pub(crate) async fn fetch_upstream_model_list(
    client: &crate::llm::client::LlmClient,
) -> Vec<String> {
    fetch_upstream_model_cards(client)
        .await
        .into_iter()
        .map(|c| c.id)
        .collect()
}

/// Card-returning variant of [`fetch_upstream_model_list`]: the full
/// parsed `/v1/models` entries, so callers can annotate models with
/// their discovered capabilities (plan `1797532119304` §6). The fetch
/// also records the listing into the capabilities registry.
pub(crate) async fn fetch_upstream_model_cards(
    client: &crate::llm::client::LlmClient,
) -> Vec<crate::llm::capabilities::ModelCard> {
    let auth = client.auth_header().into_iter().collect::<Vec<_>>();
    fetch_model_cards_for(
        &client.http,
        &client.cfg().base_url,
        &auth,
        &client.cfg().default_model,
    )
    .await
}

/// Strict `/v1/models` fetch: returns the upstream list verbatim
/// (possibly empty) on success, or an `Err` describing the failure on
/// transport error, non-2xx status, unreadable body, or timeout. The
/// `Err` string is safe to surface to the HTTP client: it carries only
/// the upstream status or a generic transport note — never the URL
/// (a user may embed a key in `base_url`) and never a request header
/// (AGENTS.md §6). Server-side logs keep the error kind only, for the
/// same reason.
/// Strict `/v1/models` fetch, card-returning core: the parsed
/// upstream entries on success, or an `Err` describing the failure on
/// transport error, non-2xx status, unreadable body, or timeout. The
/// `Err` string is safe to surface to the HTTP client: it carries only
/// the upstream status or a generic transport note — never the URL
/// (a user may embed a key in `base_url`) and never a request header
/// (AGENTS.md §6). Server-side logs keep the error kind only, for the
/// same reason.
///
/// A successful non-empty listing is recorded into the capabilities
/// registry ([`crate::llm::capabilities`]) under the normalized
/// `base_url` namespace — the single choke point through which every
/// fetch path (features, `/v1/models`, settings tests, blueprint
/// model lists) refreshes the discovered cards. Empty or failed
/// fetches record nothing, so a lenient fallback can never wipe a
/// good namespace.
pub(crate) async fn fetch_model_cards_for_strict(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
) -> Result<Vec<crate::llm::capabilities::ModelCard>, String> {
    let url = crate::llm::provider::upstream_url(base_url, "models");
    debug!(%url, "fetching upstream models");

    let mut req = http.get(&url);
    for (name, value) in auth_headers {
        req = req.header(name, value);
    }

    let send_result = req.send().await;
    let parse = async {
        let resp = send_result.map_err(|e| {
            warn!(
                connect = e.is_connect(),
                timeout = e.is_timeout(),
                "upstream models send failed"
            );
            "upstream unreachable".to_string()
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            warn!(status = %status, "upstream models failed");
            return Err(format!("upstream returned HTTP {status}"));
        }
        let body: Value = resp.json().await.map_err(|e| {
            warn!(
                parse_failed = e.is_decode() || e.is_body(),
                "upstream models body unreadable"
            );
            "upstream returned an unreadable body".to_string()
        })?;
        let cards = crate::llm::capabilities::parse_model_cards(&body);
        if !cards.is_empty() {
            crate::llm::capabilities::record_cards(
                &crate::llm::capabilities::upstream_key(base_url),
                &cards,
            );
        }
        Ok(cards)
    };

    match tokio::time::timeout(UPSTREAM_MODELS_TIMEOUT, parse).await {
        Ok(res) => res,
        Err(_) => {
            warn!("upstream models fetch timed out");
            Err(format!(
                "upstream models fetch timed out after {}s",
                UPSTREAM_MODELS_TIMEOUT.as_secs()
            ))
        }
    }
}

/// Id-returning wrapper over [`fetch_model_cards_for_strict`] — the
/// shape the settings-test endpoints and the legacy callers expect.
pub(crate) async fn fetch_models_for_strict(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
) -> Result<Vec<String>, String> {
    fetch_model_cards_for_strict(http, base_url, auth_headers)
        .await
        .map(|cards| cards.into_iter().map(|c| c.id).collect())
}

/// Lenient card-returning variant for page-load surfaces
/// (`/api/features`, `GET /v1/models`): bounded by
/// [`UPSTREAM_MODELS_TIMEOUT`]; on any failure — or an empty upstream
/// list — the result collapses to a bare `[default_model]` card so a
/// picker is never empty. Settings-UI endpoints that let the user
/// test a provider configuration must use
/// [`fetch_model_cards_for_strict`] instead, otherwise a wrong URL or
/// API key silently shows up as "1 model". The fallback card is never
/// recorded into the registry.
pub(crate) async fn fetch_model_cards_for(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
    default_model: &str,
) -> Vec<crate::llm::capabilities::ModelCard> {
    match fetch_model_cards_for_strict(http, base_url, auth_headers).await {
        Ok(cards) if !cards.is_empty() => cards,
        Ok(_) => {
            warn!("upstream models list empty; falling back to default_model");
            vec![crate::llm::capabilities::ModelCard::bare(default_model)]
        }
        Err(e) => {
            warn!(error = %e, "upstream models fetch failed; falling back to default_model");
            vec![crate::llm::capabilities::ModelCard::bare(default_model)]
        }
    }
}

/// Id-returning wrapper over [`fetch_model_cards_for`].
pub(crate) async fn fetch_models_for(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
    default_model: &str,
) -> Vec<String> {
    fetch_model_cards_for(http, base_url, auth_headers, default_model)
        .await
        .into_iter()
        .map(|c| c.id)
        .collect()
}

/// Hard ceiling on the upstream `/v1/models` fetch from inside
/// `GET /api/features`. The endpoint is fetched on every page load
/// (and on every `visibilitychange` from `chat.js`), so an unbounded
/// upstream connect timeout would degrade page-load latency for any
/// operator whose Ollama host happens to be down. 3 seconds is short
/// enough to fail fast on a typical LAN miss while still tolerating
/// a slow first-byte from a healthy Ollama under load.
pub(crate) const UPSTREAM_MODELS_TIMEOUT: Duration = Duration::from_secs(3);

/// `GET /v1/models` — proxies the upstream's model list verbatim.
///
/// When the upstream is unreachable we still return a JSON body with
/// `[{ "id": "<default_model>" }]` so the UI dropdown always has at
/// least one entry.
///
/// **Note**: this handler is kept for direct callers (`curl`, SDKs,
/// out-of-tree integrations). The browser UI no longer hits it — the
/// chat dropdown is populated from `GET /api/features`'s `llm_models`
/// field instead. The body shape is unchanged so the legacy callers
/// keep working without modification.
pub async fn models_list(State(llm_state): State<ArcLlmState>) -> Result<Response, LlmError> {
    let llm = &llm_state.client;
    let cfg = llm.cfg();
    let families = crate::llm::provider::ReasoningFamilySet::for_provider(cfg.provider);
    let upstream_key = crate::llm::capabilities::upstream_key(&cfg.base_url);
    let models = fetch_upstream_model_list(llm).await;
    let body = json!({
        "object": "list",
        "data": models
            .into_iter()
            .map(|id| {
                let mut entry = json!({ "id": id, "object": "model" });
                // reasoning capability hint —
                // present only when the model sits inside a known
                // family (built-in or operator map), so clients can
                // filter the Think selector without probing.
                if let Some(levels) = crate::llm::provider::reasoning_capability_hint(
                    &id,
                    cfg,
                    families,
                    &upstream_key,
                ) {
                    entry["reasoning"] = json!({ "levels": levels });
                }
                entry
            })
            .collect::<Vec<_>>()
    })
    .to_string();
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("static response builder is valid"))
}

/// `GET /v1/agents` — list every agent registered on this server.
///
/// Returns an empty array when agents are disabled (so the browser
/// can render the "no agents" hint without special-casing 404).
pub async fn agents_list(State(agents): State<AgentRegistryNewtype>) -> Result<Response, LlmError> {
    crate::agents::routes::agents_list(State(agents)).await
}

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
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::agents::{AgentRegistry, AgentRegistryNewtype, ResolverSecretSource};
use crate::config::{LlmConfig, LlmProvider, ReasoningDefaultLevel};
use crate::credentials::{EncryptedSecret, decrypt};
use crate::llm::client::{LlmError, parse_chat_session_header};
use crate::llm::debug_log::{ToolDebugLog, obj as dbg_obj, tool_names};
use crate::llm::discovered_tools::DiscoveredTools;
use crate::llm::permission::run_permission_intercept;
use crate::llm::privacy::{
    strip_project_memory_if_disabled, strip_user_location_if_disabled,
    strip_user_memories_if_disabled, strip_user_reply_language_if_disabled,
    strip_user_shortcut_language_if_disabled, strip_user_skills_if_disabled,
    strip_user_timezone_if_disabled,
};
use crate::llm::prompt::{
    SANDBOX_PINNED_LOCAL_TOOLS, build_memories_block, build_reply_language_block,
    build_sandbox_hint, build_shortcut_language_block, build_skills_block,
    inject_default_system_prompt, inject_memories_block, inject_plan_mode_block,
    inject_reply_language_block, inject_sandbox_hint, inject_shortcut_language_block,
    inject_skills_block,
};
use crate::llm::provider::adapt_request_body;
use crate::llm::sse::sse_context_compacted_event;
use crate::llm::tool_loop::{
    SandboxAttachment, ToolLoopCtx, filter_tools_for_plan_mode, pre_send_shrink, run_tool_loop,
};
use crate::state::AppState;
use crate::state::ArcDiscoveredToolsStore;
use crate::state::ArcPermissionStore;
use crate::state::{
    ArcAgentsConfig, ArcLlmState, ArcServices, OptArcAgentRegistry, OptArcAuthState,
};
use nagent_agents::ToolsRouter;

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

    // Plan 1796220971384 phase 2: resolve the upstream provider for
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

    // Plan/Act mode (plan 1797985400000 H4): `body.plan_mode` is a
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
        inject_plan_mode_block(&mut forward_body, crate::llm::prompt::PLAN_MODE_TOOLS);
    }

    // Prepend the admin-configured system prompt (env `LLM_SYSTEM_PROMPT`
    // or TOML `[llm].system_prompt`) as `messages[0]`. The browser's
    // "Additional instructions" textarea is appended *after* this by
    // `chat.js`, so the admin's prompt stays authoritative. Done once
    // here; the tool loop below reuses the same `forward_body` for
    // every round, so the prepend propagates automatically.
    inject_default_system_prompt(&mut forward_body, cfg.system_prompt.as_deref());
    // Server-side default reasoning level (plan 1797985400000 R1-b):
    // injected exactly as the client would send it, then gated by the
    // capability map like any client-supplied choice.
    if forward_body.get("reasoning").is_none()
        && !matches!(cfg.reasoning_default, ReasoningDefaultLevel::Auto)
    {
        forward_body["reasoning"] = json!({ "level": cfg.reasoning_default.as_str() });
    }
    adapt_request_body(&mut forward_body, &cfg);
    if let (Some(axum::Extension(user)), Some(auth_arc)) =
        (auth_user.as_ref(), auth_state.0.as_ref())
    {
        match auth_arc.store.for_user(user.id).preferences().get().await {
            Ok(prefs) => {
                if let Some(block) = build_reply_language_block(prefs.reply_language.as_deref()) {
                    inject_reply_language_block(&mut forward_body, &block);
                }
                // Plan 1791267136806 §1.5 + §7.7: when the user has
                // opted in (`memory_enabled = true`) AND the LLM
                // state has a wired `MemorySource`, decrypt the
                // top-N rows and inject the summary block. The
                // `MemorySource` is `None` when the subsystem was
                // killed (`LLM_ALLOW_USER_MEMORY=false`) so the
                // inject is skipped silently — the kill-switch
                // strip then runs for symmetry with the reply-
                // language block.
                if prefs.memory_enabled
                    && let Some(mem_src) = llm_state.memory_source.as_ref()
                {
                    let rows = mem_src.recall(user.id, None, None, None, 10).await;
                    match rows {
                        Ok(rows) => {
                            if let Some(block) = build_memories_block(&rows) {
                                inject_memories_block(&mut forward_body, &block);
                            }
                        }
                        Err(e) => {
                            warn!(
                                user_id = %user.id,
                                error = %e,
                                "failed to recall memories for short-term injection; skipping"
                            );
                        }
                    }
                }
            }
            Err(e) => {
                // A read failure on the per-user preferences row must
                // never break the chat: log and continue without the
                // hint. The default prompt-tail covers the case where the
                // user hasn't set a preference, so the LLM still gets
                // sensible guidance.
                warn!(
                    user_id = %user.id,
                    error = %e,
                    "failed to read user_preferences for reply-language injection; skipping"
                );
            }
        }
        // Plan 1796053196518 phase 2: per-user skills block, injected
        // right after the memories block (same `messages[1]`-stacking
        // discipline). The source is `None` when the subsystem is
        // killed, so the inject is skipped silently — the
        // kill-switch strip below then runs for symmetry.
        if let Some(skill_src) = llm_state.skill_source.as_ref() {
            match skill_src.list_enabled(user.id).await {
                Ok(metas) => {
                    let last_user_message = forward_body
                        .get("messages")
                        .and_then(|m| m.as_array())
                        .and_then(|msgs| {
                            msgs.iter()
                                .rev()
                                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                        })
                        .and_then(|m| m.get("content"))
                        .and_then(|c| c.as_str());
                    if let Some(block) = build_skills_block(
                        &metas,
                        last_user_message,
                        agents_cfg.skills.max_listed,
                        agents_cfg.skills.max_block_bytes,
                    ) {
                        inject_skills_block(&mut forward_body, &block);
                    }
                }
                Err(e) => {
                    warn!(
                        user_id = %user.id,
                        error = %e,
                        "failed to list skills for short-term injection; skipping"
                    );
                }
            }
        }
        // Per-user Shortcut story-writing language (the `language`
        // field of the `shortcut` integration, picked in Settings →
        // Integrations → Shortcut). Injected as a system block so the
        // LLM writes `shortcut_create_story`'s `name` / `description`
        // in that language even when the chat is in another language —
        // the tool description alone only says "the configured
        // language" without naming it, and the `data.language` echo in
        // the tool response arrives after the story is created. The
        // field is a non-secret Select, so it is read straight from
        // the vault the same way the integrations UI echoes it (no
        // `credential_access` audit row per chat request). Skipped
        // silently when unset / `auto` / undecryptable, and stripped
        // below when `LLM_ALLOW_USER_SHORTCUT_LANGUAGE=false`.
        if let Some(key) = auth_arc.credentials_key.as_ref() {
            match auth_arc
                .store
                .for_user(user.id)
                .credentials()
                .fetch("shortcut", "language")
                .await
            {
                Ok(Some(row)) => {
                    let sealed = EncryptedSecret::from(&row);
                    match decrypt(key.as_ref(), &sealed) {
                        Ok(secret) => {
                            if let Some(block) =
                                build_shortcut_language_block(Some(secret.expose_secret()))
                            {
                                inject_shortcut_language_block(&mut forward_body, &block);
                            }
                        }
                        Err(e) => {
                            warn!(
                                user_id = %user.id,
                                error = %e,
                                "failed to decrypt shortcut/language for the story-language block; skipping"
                            );
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(
                        user_id = %user.id,
                        error = %e,
                        "failed to read shortcut/language for the story-language block; skipping"
                    );
                }
            }
        }
    }
    strip_user_location_if_disabled(&mut forward_body, cfg.allow_user_location);
    strip_user_timezone_if_disabled(&mut forward_body, cfg.allow_user_timezone);
    strip_user_reply_language_if_disabled(&mut forward_body, cfg.allow_user_reply_language);
    strip_user_memories_if_disabled(&mut forward_body, cfg.allow_user_memory);
    // Consolidated plan §2.2 PM1: the per-project memory block shares
    // the `LLM_ALLOW_USER_MEMORY` kill-switch (defence-in-depth strip).
    strip_project_memory_if_disabled(&mut forward_body, cfg.allow_user_memory);
    strip_user_shortcut_language_if_disabled(&mut forward_body, cfg.allow_user_shortcut_language);
    // Plan 1796053196518 phase 2: the skills kill-switch. When
    // `LLM_ALLOW_USER_SKILLS=false`, strip the `USER_SKILLS_MARKER`-
    // prefixed system message before it reaches the upstream model.
    strip_user_skills_if_disabled(&mut forward_body, cfg.allow_user_skills);

    // Plan 1796759253278: optional per-request dev sandbox. The
    // client sends only the sandbox ID in `body.sandbox`; the key is
    // removed here so it never reaches the upstream, and the root is
    // resolved server-side with an ownership check (unknown/foreign
    // id → 400, no path leaked). When a sandbox resolves, an
    // ephemeral system hint tells the LLM the `local_*` tools default
    // to the sandbox root when `root` is omitted.
    let sandbox_value = forward_body
        .as_object_mut()
        .and_then(|obj| obj.remove("sandbox"));
    let mut sandbox_attach: Option<SandboxAttachment> = None;
    // H7 (consolidated plan §2.1 / P0-2): the `[sandboxes]` verify
    // command run after a write round in a sandbox session. Captured
    // only when a sandbox is actually attached (the hook is meaningless
    // without one); threaded into the tool loop.
    let mut verify_command: Option<String> = None;
    // Plan 1797985400000 H3: when the session owns a chat worktree and
    // a sandbox is attached, the tool loop checkpoints that worktree
    // before each write round. `None` otherwise.
    let mut chat_worktree_root: Option<std::path::PathBuf> = None;
    // The session's chat-worktree-bound clone `dest` (repo under
    // `<root>/git/`), used to disambiguate the project identity of a
    // multi-repo sandbox. `None` when the session has no worktree.
    let mut worktree_dest: Option<String> = None;
    // Consolidated plan §2.2 PM1: the resolved `project_key` of the
    // attached sandbox, threaded into the tool loop so the
    // `project_memory_*` / `project_recall` agents file under the right
    // project. `None` when no sandbox is attached or memory is off.
    let mut project_key: Option<String> = None;
    if let Some(sv) = sandbox_value
        && !sv.is_null()
    {
        let Some(axum::Extension(user)) = auth_user.as_ref() else {
            return Err(LlmError::BadRequest(
                "`sandbox` requires an authenticated session".into(),
            ));
        };
        let Some(sb_state) = app.sandboxes.as_ref() else {
            return Err(LlmError::BadRequest(
                "`sandbox` is set but [sandboxes] is disabled on this server".into(),
            ));
        };
        let Some(auth) = auth_state.0.as_ref() else {
            return Err(LlmError::BadRequest(
                "`sandbox` requires auth.enabled".into(),
            ));
        };
        let id_str = sv.as_str().ok_or_else(|| {
            LlmError::BadRequest("`sandbox` must be a sandbox id string or null".into())
        })?;
        let sid = uuid::Uuid::parse_str(id_str)
            .map_err(|_| LlmError::BadRequest("`sandbox` is not a valid sandbox id".into()))?;
        match crate::sandboxes::resolve_for_chat(sb_state, user.id, sid).await {
            Ok(Some(root)) => {
                // Effective capabilities: global lock ?? user
                // preference ?? default true (plan §1).
                let prefs = auth.store.for_user(user.id).preferences().get().await.ok();
                let write = sb_state
                    .cfg
                    .write_enabled
                    .or(prefs.as_ref().and_then(|p| p.sandbox_write))
                    .unwrap_or(true);
                let exec_ = sb_state
                    .cfg
                    .exec_enabled
                    .or(prefs.as_ref().and_then(|p| p.sandbox_exec))
                    .unwrap_or(true);
                let quota: Option<std::sync::Arc<dyn nagent_agents::agents::SandboxQuotaSource>> =
                    Some(std::sync::Arc::new(crate::sandboxes::QuotaSource {
                        state: sb_state.clone(),
                    }));
                let registered_names: Vec<String> = agents
                    .0
                    .as_ref()
                    .map(|arc| {
                        arc.iter()
                            .into_iter()
                            .map(|a| a.name().to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let hint = build_sandbox_hint(&root, &registered_names);
                // Plan 1797899000000 W1 phase 2: when the session
                // has a chat worktree, announce it in the same
                // ephemeral hint (never persisted — same rules as
                // the sandbox hint itself).
                let hint = if let Some(sid) = chat_session_id {
                    let worktree_raw = auth
                        .store
                        .for_user(user.id)
                        .chat_sessions()
                        .get_worktree(&sid.to_string())
                        .await
                        .ok()
                        .flatten();
                    let binding = worktree_raw
                        .as_deref()
                        .and_then(crate::sandboxes::chat_worktree::ChatWorktreeBinding::from_row);
                    if binding.is_some() {
                        chat_worktree_root = Some(root.clone());
                        worktree_dest = binding.as_ref().map(|b| b.dest.clone());
                        format!(
                            "{hint}\n{}",
                            crate::llm::prompt::chat_worktree_hint_line(
                                &crate::sandboxes::worktree::chat_worktree_rel(sid),
                                &crate::sandboxes::worktree::chat_branch(sid),
                            )
                        )
                    } else {
                        hint
                    }
                } else {
                    hint
                };
                inject_sandbox_hint(&mut forward_body, &hint);
                // Plan 1797985400000 H5: project rules — each clone's
                // `AGENTS.md`, fenced, injected as its own ephemeral
                // block. Per-sandbox opt-out lives on the row
                // (migration 0036).
                let rules_opt_out = match auth.store.for_user(user.id).sandboxes().get(sid).await {
                    Ok(Some(row)) => row.rules_opt_out,
                    _ => false,
                };
                let rules_block =
                    crate::sandboxes::rules::project_rules_block(&root, rules_opt_out).await;
                if !rules_block.is_empty() {
                    inject_sandbox_hint(
                        &mut forward_body,
                        &format!(
                            "Project rules from the attached sandbox repo — follow them unless \
                             the user overrides.\n{rules_block}"
                        ),
                    );
                }
                // Consolidated plan §2.2 PM1: per-project learned
                // memory. Resolved from the attached sandbox's repo (or
                // the session's worktree-bound repo), gated on the same
                // `memory_enabled` opt-in + `LLM_ALLOW_USER_MEMORY`
                // kill-switch as the per-user memory block (the source
                // is `None` when killed, so the inject is skipped).
                // Injected right after the H5 rules block.
                if let Some(pm_src) = llm_state.project_memory_source.as_ref()
                    && prefs.as_ref().map(|p| p.memory_enabled).unwrap_or(false)
                {
                    let key = crate::project_memories::identity::resolve_project_key(
                        &root,
                        worktree_dest.as_deref(),
                    )
                    .await;
                    if let Some(key) = key {
                        project_key = Some(key.clone());
                        match pm_src
                            .recall(
                                user.id,
                                &key,
                                None,
                                None,
                                crate::llm::prompt::PROJECT_MEMORY_INJECT_TOP_K,
                            )
                            .await
                        {
                            Ok(rows) => {
                                if let Some(block) =
                                    crate::llm::prompt::build_project_memory_block(&rows, &key)
                                {
                                    inject_sandbox_hint(&mut forward_body, &block);
                                }
                            }
                            Err(e) => {
                                warn!(
                                    user_id = %user.id,
                                    error = %e,
                                    "failed to recall project memories for injection; skipping"
                                );
                            }
                        }
                    }
                }
                sandbox_attach = Some(SandboxAttachment {
                    root,
                    write,
                    exec_,
                    quota,
                });
                // H7: capture the verify command only now that a sandbox
                // is actually attached (the hook runs inside it).
                verify_command = sb_state.cfg.verify_command.clone();
            }
            Ok(None) => {
                return Err(LlmError::BadRequest(
                    "unknown `sandbox` id (or it belongs to another user)".into(),
                ));
            }
            Err(e) => {
                return Err(LlmError::BadRequest(format!(
                    "sandbox could not be resolved: {e}"
                )));
            }
        }
    }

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
    // Plan/Act mode (plan 1797985400000 H4): round 0 ships the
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

    // Plan 1796220971384 phase 3: anthropic providers speak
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
    // `(user, session)` pair (plan 1797333400000).
    let user_id = auth_user
        .map(|axum::Extension(u)| u.id)
        .unwrap_or_else(uuid::Uuid::nil);
    // Pre-send gate (plan 1797985400000 H1): the client-sent history
    // can already sit at or above the proactive share of the window
    // before round 0 — P0-1 caps tool content, not the whole history.
    // Shrink the oldest non-tool units instead of letting the upstream
    // 400 on the first round.
    if let Some((before, after, estimated, window)) = pre_send_shrink(
        &mut forward_body,
        &cfg,
        &http,
        llm_state.todo_store.as_ref(),
        user_id,
        chat_session_id,
    )
    .await
    {
        let _ = tx
            .send(Ok(Bytes::from(sse_context_compacted_event(
                before,
                after,
                Some(estimated),
                Some(window),
                false,
            ))))
            .await;
    }
    let headers_clone = fwd.clone();
    let url_clone = upstream_url.clone();
    // Plan 1796470390095: handle on the per-user permanent tool
    // grants table, gated by the operator kill-switch. `None` on the
    // `auth.enabled = false` trust boundary or when
    // `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false` — the tool loop
    // and the permission intercept then behave exactly as before.
    let tool_perms = if cfg.allow_permanent_tool_permissions {
        app.auth.as_ref().map(|a| a.store.clone())
    } else {
        None
    };
    // Plan 1797899000000 W1 phase 2: the chat-session worktree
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
    // Wire the per-user credential resolver into the tool loop
    // so agents that read `ctx.secret(...)` (currently
    // `caldav_list_events` / `caldav_get_event` /
    // `caldav_create_event` and `x_timeline`) actually hit the
    // vault. The resolver lives on `AuthState` (built at boot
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
    // Plan 1791267136806 §7.6: the per-user memory source is
    // wired into the LLM state at boot time
    // (`LlmState.memory_source`). The proxy threads it into the
    // per-tool-round `UserContext` so the four `memory_*` agents
    // can run; `None` here means the subsystem was killed
    // (`LLM_ALLOW_USER_MEMORY=false`) or the encryption key was
    // not loaded at boot, in which case the agents fail closed.
    let memory_source: Option<std::sync::Arc<dyn nagent_agents::agents::MemorySource>> =
        llm_state.memory_source.clone();
    // Consolidated plan §2.2 PM1: the per-project learned-memory source
    // + the resolved `project_key`, threaded into the tool loop so the
    // `project_memory_*` / `project_recall` agents can run. `None`
    // source = killed (`LLM_ALLOW_USER_MEMORY=false`); `None` key = no
    // sandbox attached or memory off — the agents then fail closed.
    let project_memory_source: Option<
        std::sync::Arc<dyn nagent_agents::agents::ProjectMemorySource>,
    > = llm_state.project_memory_source.clone();
    // `project_key` (resolved above) is moved into the tool loop below.
    // Plan 4.C: the tool loop is now generic over
    // `Agent::requires_confirmation`. The cross-agent rule (e.g.
    // "`read_document` → `web_fetch` needs confirmation") lives
    // entirely in the `web_fetch` agent's own impl + reads
    // `cfg.web_fetch.allowlist` directly via its captured
    // `WebFetchConfig`. No allowlist needs to be threaded through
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
    let (mut body_for_loop, perm_pre_frames) = match run_permission_intercept(
        &forward_body,
        agents.as_ref(),
        chat_session_id,
        user_id,
        resolver.clone(),
        permission_store.0.clone(),
        tool_perms.clone(),
        cfg.allow_permanent_tool_permissions,
        // Plan 1796759253278: parked approvals on sandbox tools run
        // with the same confinement as in-loop dispatches.
        sandbox_attach.clone(),
        // Consolidated plan §2.2 PM1: so a parked `project_memory_forget`
        // approval re-invokes with the project-memory wiring.
        project_memory_source.clone(),
        project_key.clone(),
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

    // Plan 1796922474025 phase 1: server-side turn persistence. With
    // a bound chat session and the messages subsystem wired, upsert
    // the turn's user message now (idempotent on the client-minted
    // id when present); the tool loop persists the final assistant
    // message before `[DONE]`. Failures are logged, never fail the
    // turn.
    let chat_messages = if user_id != uuid::Uuid::nil() {
        app.chat_messages
            .as_ref()
            .map(|cm| cm.messages.for_user(user_id))
    } else {
        None
    };
    // Migration 0032: scoped tool-event trace, paired with the
    // messages handle so the tool loop can persist every tool result
    // under the same verified `(user, session)` binding.
    let chat_tool_events = if user_id != uuid::Uuid::nil() {
        app.chat_messages
            .as_ref()
            .map(|cm| cm.tool_events.for_user(user_id))
    } else {
        None
    };
    if let (Some(sid), Some(scoped)) = (chat_session_id, chat_messages.clone())
        && let Some(last_user) = persist_last_user
    {
        // Source the persisted user message from the ORIGINAL client
        // body, not `body_for_loop`: the permission intercept strips
        // the `[APPROVE:…]` / `[DENY:…]` sentinel and may append the
        // synthetic "Please continue." servable-tail nudge to the
        // wire body — persisting from the intercepted body would put
        // that nudge (or the raw sentinel) into the chat history as a
        // user message the user never typed. A sentinel with a
        // natural-language carry-over persists the carry-over (the
        // user's words); a pure sentinel persists nothing — an
        // approval decision is not a chat utterance, and the resumed
        // turn persists its own assistant message.
        let raw = last_user
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("");
        if let Some(content) = crate::llm::permission::persistable_user_message(raw) {
            let id = last_user
                .get("id")
                .and_then(|i| i.as_str())
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .unwrap_or_else(uuid::Uuid::new_v4);
            let msg = nagent_db::chat_messages::NewMessage {
                id,
                role: "user".to_string(),
                content: content.to_string(),
                model: None,
                reasoning: None,
                tool_calls: None,
            };
            if let Err(e) = scoped.append_or_get(sid, msg).await {
                warn!(error = %e, "chat: failed to persist user message");
            } else if let Some(sessions) = app.chat_sessions.as_ref() {
                // Migration 0028: derive the session title from the
                // first user message when it is still empty (the
                // browser no longer stores session metadata).
                let flat: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
                let derived = if flat.chars().count() > 60 {
                    let mut t: String = flat.chars().take(59).collect();
                    t.push('…');
                    t
                } else {
                    flat
                };
                if !derived.is_empty()
                    && let Err(e) = sessions
                        .sessions
                        .for_user(user_id)
                        .set_title_if_empty(&sid.to_string(), &derived)
                        .await
                {
                    warn!(error = %e, "chat: failed to derive session title");
                }
            }
        }
    }
    // The client-sent message `id` is only meaningful for the upsert
    // above; strip it so no upstream ever sees this internal field.
    if let Some(arr) = body_for_loop
        .get_mut("messages")
        .and_then(|m| m.as_array_mut())
    {
        for m in arr.iter_mut() {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("id");
            }
        }
    }

    // L7 step 2 (consolidated plan §1.3 / P1-4): rebuild the tool-loop
    // conversation from the server-side store instead of trusting the
    // client-sent history. Gated on a bound session + a non-empty,
    // self-consistent store; on any gap (no session, empty store, a
    // dangling `tool_call`, an unknown role) the client body is kept
    // verbatim — the fallback IS today's behaviour, so this is strictly
    // additive and never regresses a turn. The injected system blocks
    // (admin prompt, sandbox hint, rules, project memory, …) live at the
    // head of the array and are preserved; only the conversation tail is
    // replaced by the lossless store replay.
    if let (Some(sid), Some(msgs), Some(events)) = (
        chat_session_id,
        chat_messages.as_ref(),
        chat_tool_events.as_ref(),
    ) {
        let stored = msgs.list(sid).await.unwrap_or_default();
        let stored_events = events.list(sid).await.unwrap_or_default();
        if let Some(conversation) = rebuild_conversation_from_store(&stored, &stored_events)
            && let Some(arr) = body_for_loop
                .get_mut("messages")
                .and_then(|m| m.as_array_mut())
        {
            let sys = arr
                .iter()
                .take_while(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
                .count();
            let mut rebuilt: Vec<Value> = arr.drain(..sys).collect();
            rebuilt.extend(conversation);
            *arr = rebuilt;
        }
    }

    let (tx_perm, rx_perm) =
        tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(perm_pre_frames.len().max(1));
    for frame in perm_pre_frames {
        let _ = tx_perm.send(Ok(frame)).await;
    }
    drop(tx_perm);

    // Open the upstream connection eagerly so non-2xx responses
    // surface as their original HTTP status (the same way the
    // non-streaming proxy did). The streaming loop then owns the
    // body. We must NOT call `.error_for_status()` because a 4xx/5xx
    // body is still a valid SSE stream we want to forward verbatim.
    // Round 0 is sent with `body_for_loop` — the permission intercept
    // above already stripped any decision sentinel and spliced in the
    // synthetic tool round, so the upstream never sees the raw
    // sentinel.
    // Anthropic speaks a different request schema — translate the
    // OpenAI-shaped body once here; the tool loop re-translates on
    // every round it opens itself (it carries the resolved config).
    let wire_body = match crate::llm::anthropic::wire_format(&cfg) {
        crate::llm::anthropic::WireFormat::Anthropic => {
            crate::llm::anthropic::to_anthropic_body(&body_for_loop, &cfg)
        }
        crate::llm::anthropic::WireFormat::OpenAi => body_for_loop.clone(),
    };
    let first_upstream = llm
        .http
        .post(&upstream_url)
        .headers(fwd.clone())
        .body(wire_body.to_string())
        .send()
        .await
        .map_err(|e| LlmError::BadRequest(format!("upstream connect failed: {e}")))?;
    if !first_upstream.status().is_success() {
        let upstream_status = first_upstream.status();
        let status =
            StatusCode::from_u16(upstream_status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let body = first_upstream.text().await.unwrap_or_default();
        warn!(%status, "upstream chat completion failed");

        // Upstream rejected the request because the requested model
        // is unknown to it. Surface a structured, friendly error with
        // the upstream's model list so the chat UI can render a
        // picker instead of a wall of JSON. We also fan out a
        // follow-up `/v1/models` so the response includes the
        // available alternatives even when the upstream hides them
        // behind a 404. If that follow-up also fails (degraded
        // upstream), the response is still actionable — `available`
        // is `None` and the UI falls back to the raw message.
        if let Some((name, upstream_message)) =
            crate::llm::client::detect_model_not_found(status, &body)
        {
            let models_url = crate::llm::provider::upstream_url(&cfg.base_url, "models");
            let available = match llm.http.get(&models_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    match resp.json::<serde_json::Value>().await {
                        Ok(v) => v.get("data").and_then(|d| d.as_array()).map(|arr| {
                            arr.iter()
                                .filter_map(|m| {
                                    m.get("id").and_then(|id| id.as_str()).map(str::to_string)
                                })
                                .collect::<Vec<_>>()
                        }),
                        Err(_) => None,
                    }
                }
                _ => None,
            };
            return Err(LlmError::ModelNotFound {
                name,
                upstream_message,
                available,
            });
        }

        // The prompt does not fit the upstream window. Round 0 has no
        // history of our own to rewrite (the client sent it), so the
        // caller decides: we only turn the raw 400 into a structured
        // error carrying actionable hints.
        if let Some(upstream_message) = crate::llm::client::detect_context_exceeded(status, &body) {
            return Err(LlmError::ContextLengthExceeded {
                upstream_message: Some(upstream_message),
            });
        }

        return Err(LlmError::Upstream { status, body });
    }
    let first_stream: crate::llm::sse::UpstreamByteStream =
        crate::llm::anthropic::wrap_stream(Box::pin(first_upstream.bytes_stream()), &cfg, &model);

    // The tool loop re-applies the provider adapter on the body before
    // every round it opens itself, so it needs the *resolved* config
    // (user providers included), not the internal one.
    let llm_cfg = std::sync::Arc::new(cfg.clone());
    // Plan 1796156438437: `request_start` event for the tool-call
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
            // Consolidated plan §2.2 PM1: per-project learned-memory
            // source + the resolved `project_key`.
            project_memory_source,
            project_key,
            // Plan 1796053196518 phase 2: per-user skills source.
            skill_source: llm_state.skill_source.clone(),
            // Consolidated plan §3.1 L1: reminder / timer agent
            // sources (`None` when the subsystem is off — the six
            // agents fail closed).
            reminder_source: llm_state.reminder_source.clone(),
            timer_source: llm_state.timer_source.clone(),
            // Consolidated plan P1-8: the shared todo store for the
            // post-compaction re-injection.
            todo_store: llm_state.todo_store.clone(),
            permission_store: permission_store.0,
            // Plan 1796470390095: permanent tool grants (kill-switch
            // gated when `tool_perms` was built above).
            tool_perms,
            tools_router: llm_state.tools_router.clone(),
            // Plan 1791317253718: per-session discovered-tools store.
            discovered_tools: Some(discovered_tools.0.clone()),
            // Plan 1796759253278: active dev sandbox for this request.
            sandbox: sandbox_attach,
            // H7 (consolidated plan §2.1 / P0-2): post-write verify
            // command, set only when a sandbox is attached.
            verify_command,
            // Plan 1797899000000 W1 phase 2: chat-session worktree
            // lifecycle for the `local_git_worktree` tool.
            chat_worktrees,
            // Plan/Act mode (plan 1797985400000 H4).
            plan_mode,
            // Plan 1797985400000 H3: chat worktree root to checkpoint.
            checkpoint_root: chat_worktree_root,
            // Plan 1796156438437: tool-call debug log sink.
            tool_debug_log,
            // Plan 1796922474025 phase 1: persist the final assistant
            // message at turn end.
            chat_messages,
            // Migration 0032: persist every tool result.
            chat_tool_events,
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

/// Build the `tools=[]` array for a single chat-completions
/// round (plan 1791317253718). Composes four sources:
///
/// 1. The `search_tools` meta-agent (always present, first in
///    the list — some upstreams cache the schema by position
///    and `search_tools` must stay at the same slot).
/// 2. The pinned set (`pinned`) — e.g. the read-only `local_*` tools
///    while a dev sandbox is attached — declared on every round so a
///    system hint naming them stays truthful (the serving layer
///    rejects calls for names absent from `tools=[]`).
/// 3. The BM25 router's pre-selection over the user's most
///    recent message (`router` is `None` on round 0 or when
///    agents are off — empty contribution).
/// 4. The per-session discovered-tools store (every agent the
///    LLM has successfully called earlier in this
///    `chat_session_id`).
///
/// `history_names` is the set of tool names the LLM has
/// invoked earlier in the conversation (collected from the
/// `messages[*].tool_calls[*].function.name` entries already
/// on the outgoing body). Folded into the result so the round
/// the LLM was about to call a tool carries that tool's schema
/// even if neither the router nor the store has indexed it
/// yet.
///
/// `latest_user_msg` is the latest user message text — the
/// router scores against it. Empty when there is no recent user
/// turn (e.g. round 0 with no messages); the router returns
/// empty in that case.
///
/// Output order:
/// `[search_tools] + pinned + router hits + discovered + history_names`,
/// de-duplicated by name (first wins). The full agent
/// projection for each name comes from
/// `AgentRegistry::tools_schema()` so the wire format is
/// identical to the historical static merge.
///
/// `None` for `agents` → empty (the caller injects nothing). The
/// `search_tools` agent is excluded from the router hits
/// inside [`ToolsRouter::pre_select`]; the helper itself
/// prepends `search_tools` unconditionally so the caller does
/// not have to care about the feature flag.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tools_for_round(
    agents: Option<&AgentRegistry>,
    router: Option<&ToolsRouter>,
    discovered: &DiscoveredTools,
    chat_session_id: Option<uuid::Uuid>,
    latest_user_msg: &str,
    pinned: &[&str],
) -> Vec<Value> {
    build_tools_for_round_opts(
        agents,
        router,
        discovered,
        chat_session_id,
        latest_user_msg,
        pinned,
        true,
    )
}

/// Same as [`build_tools_for_round`] but `include_search_tools =
/// false` drops the meta-tool from the round's `tools=[]`. The tool
/// loop sets this once its anti search-loop guard trips
/// (3 consecutive search-only rounds): removing `search_tools` from
/// the outgoing array is the hard constraint — on constrained-
/// decoding backends the model physically cannot emit the call
/// anymore, which closes the loop for good instead of just
/// answering `[stop]` and hoping.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tools_for_round_opts(
    agents: Option<&AgentRegistry>,
    router: Option<&ToolsRouter>,
    discovered: &DiscoveredTools,
    chat_session_id: Option<uuid::Uuid>,
    latest_user_msg: &str,
    pinned: &[&str],
    include_search_tools: bool,
) -> Vec<Value> {
    let Some(registry) = agents else {
        return Vec::new();
    };

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<Value> = Vec::new();

    if include_search_tools && let Some(st) = registry.get(nagent_agents::SEARCH_TOOLS_NAME) {
        seen.insert(st.name().to_string());
        out.push(json!({
            "type": "function",
            "function": {
                "name": st.name(),
                "description": st.description(),
                "parameters": st.parameters_schema(),
            },
        }));
    }

    for name in pinned {
        if !seen.insert(name.to_string()) {
            continue;
        }
        if let Some(agent) = registry.get(name) {
            out.push(json!({
                "type": "function",
                "function": {
                    "name": agent.name(),
                    "description": agent.description(),
                    "parameters": agent.parameters_schema(),
                },
            }));
        }
    }

    if let Some(router) = router {
        let pre_selected = router.pre_select(latest_user_msg, 5);
        for name in pre_selected {
            if !seen.insert(name.to_string()) {
                continue;
            }
            if let Some(agent) = registry.get(&name) {
                out.push(json!({
                    "type": "function",
                    "function": {
                        "name": agent.name(),
                        "description": agent.description(),
                        "parameters": agent.parameters_schema(),
                    },
                }));
            }
        }
    }

    if let Some(sid) = chat_session_id {
        for name in discovered.snapshot(sid) {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(agent) = registry.get(&name) {
                out.push(json!({
                    "type": "function",
                    "function": {
                        "name": agent.name(),
                        "description": agent.description(),
                        "parameters": agent.parameters_schema(),
                    },
                }));
            }
        }
    }

    out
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

pub(crate) async fn fetch_upstream_model_list(
    client: &crate::llm::client::LlmClient,
) -> Vec<String> {
    let auth = client.auth_header().into_iter().collect::<Vec<_>>();
    fetch_models_for(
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
pub(crate) async fn fetch_models_for_strict(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
) -> Result<Vec<String>, String> {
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
        let arr = body.get("data").and_then(|d| d.as_array());
        let models = arr
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(|id| id.as_str()).map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(models)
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

/// Lenient variant for page-load surfaces (`/api/features`,
/// `GET /v1/models`): bounded by [`UPSTREAM_MODELS_TIMEOUT`]; on any
/// failure — or an empty upstream list — the result collapses to
/// `[default_model]` so a picker is never empty. Settings-UI endpoints
/// that let the user test a provider configuration must use
/// [`fetch_models_for_strict`] instead, otherwise a wrong URL or API
/// key silently shows up as "1 model".
pub(crate) async fn fetch_models_for(
    http: &reqwest::Client,
    base_url: &str,
    auth_headers: &[(axum::http::HeaderName, HeaderValue)],
    default_model: &str,
) -> Vec<String> {
    match fetch_models_for_strict(http, base_url, auth_headers).await {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            warn!("upstream models list empty; falling back to default_model");
            vec![default_model.to_string()]
        }
        Err(e) => {
            warn!(error = %e, "upstream models fetch failed; falling back to default_model");
            vec![default_model.to_string()]
        }
    }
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
    let anthropic = matches!(cfg.provider, LlmProvider::Anthropic);
    let models = fetch_upstream_model_list(llm).await;
    let body = json!({
        "object": "list",
        "data": models
            .into_iter()
            .map(|id| {
                let mut entry = json!({ "id": id, "object": "model" });
                // Plan 1797985400000 R1-e: reasoning capability hint —
                // present only when the model sits inside a known
                // family (built-in or operator map), so clients can
                // filter the Think selector without probing.
                if let Some(levels) =
                    crate::llm::provider::reasoning_capability_hint(&id, cfg, anthropic)
                {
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

// ---------------------------------------------------------------------------
// Agents HTTP surface — moved to `crate::agents::routes`. The
// `llm::agents_list` name is kept here as a thin re-export. There is
// no `agent_invoke` re-export: AGENTS.md §9 forbids any HTTP route
// that dispatches to an agent by name, in any build.
// ---------------------------------------------------------------------------

/// `GET /v1/agents` — list every agent registered on this server.
///
/// Returns an empty array when agents are disabled (so the browser
/// can render the "no agents" hint without special-casing 404).
pub async fn agents_list(State(agents): State<AgentRegistryNewtype>) -> Result<Response, LlmError> {
    crate::agents::routes::agents_list(State(agents)).await
}

#[allow(dead_code)]
fn _phantom(_: &LlmConfig, _: &AgentRegistry) {}

/// L7 step 2 (consolidated plan §1.3 / P1-4): rebuild the tool-loop
/// conversation from the persisted store. Returns `None` — the caller
/// then keeps the client-sent body verbatim — when the store is empty or
/// not self-consistent: an assistant `tool_call` with no matching
/// `chat_tool_events` row, or a message with an unrecognised role. Each
/// persisted assistant row carries its `tool_calls` (migration `0039`),
/// so the `assistant{tool_calls} + tool{result}` units replay losslessly
/// and the call arguments survive a reload (the client used to
/// synthesize `arguments:"{}"`).
fn rebuild_conversation_from_store(
    messages: &[nagent_db::chat_messages::MessageRecord],
    tool_events: &[nagent_db::chat_tool_events::ToolEventRecord],
) -> Option<Vec<Value>> {
    if messages.is_empty() {
        return None;
    }
    let mut events_by_id: std::collections::HashMap<
        &str,
        &nagent_db::chat_tool_events::ToolEventRecord,
    > = std::collections::HashMap::new();
    for ev in tool_events {
        events_by_id.insert(ev.tool_call_id.as_str(), ev);
    }
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        match m.role.as_str() {
            "user" => out.push(json!({ "role": "user", "content": m.content })),
            "assistant" => match m.tool_calls.as_deref() {
                Some(tc_json) => {
                    let tool_calls: Vec<Value> = serde_json::from_str(tc_json).ok()?;
                    out.push(json!({
                        "role": "assistant",
                        "content": m.content,
                        "tool_calls": tool_calls,
                    }));
                    for tc in &tool_calls {
                        let id = tc.get("id").and_then(|v| v.as_str())?;
                        let ev = *events_by_id.get(id)?;
                        out.push(json!({
                            "role": "tool",
                            "tool_call_id": id,
                            "content": ev.content_llm,
                        }));
                    }
                }
                None => out.push(json!({ "role": "assistant", "content": m.content })),
            },
            "system" => out.push(json!({ "role": "system", "content": m.content })),
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod rebuild_conversation_tests {
    use super::*;
    use chrono::Utc;
    use nagent_db::chat_messages::MessageRecord;
    use nagent_db::chat_tool_events::ToolEventRecord;

    fn msg(role: &str, content: &str, ordinal: i64, tool_calls: Option<&str>) -> MessageRecord {
        MessageRecord {
            id: uuid::Uuid::new_v4(),
            session_id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            role: role.into(),
            content: content.into(),
            model: None,
            reasoning: None,
            tool_calls: tool_calls.map(Into::into),
            ts: Utc::now(),
            ordinal,
            version: 1,
        }
    }

    fn tool_event(tool_call_id: &str, content_llm: &str, ordinal: i64) -> ToolEventRecord {
        ToolEventRecord {
            id: uuid::Uuid::new_v4(),
            session_id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            ordinal,
            tool_call_id: tool_call_id.into(),
            name: "local_write_file".into(),
            ok: true,
            content_full: "{}".into(),
            content_llm: content_llm.into(),
            duration_ms: None,
            decision: None,
            ts: Utc::now(),
        }
    }

    #[test]
    fn empty_store_falls_back() {
        assert!(rebuild_conversation_from_store(&[], &[]).is_none());
    }

    #[test]
    fn rebuilds_user_and_plain_assistant() {
        let msgs = vec![
            msg("user", "hi", 1, None),
            msg("assistant", "hello", 2, None),
        ];
        let out = rebuild_conversation_from_store(&msgs, &[]).expect("rebuild");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], json!({ "role": "user", "content": "hi" }));
        assert_eq!(out[1], json!({ "role": "assistant", "content": "hello" }));
    }

    #[test]
    fn replays_tool_calls_with_matching_results() {
        let tc = json!([{"id": "call_1", "type": "function",
                       "function": {"name": "local_write_file", "arguments": "{}"}}])
        .to_string();
        let msgs = vec![msg("assistant", "writing", 1, Some(&tc))];
        let events = vec![tool_event("call_1", "file written", 2)];
        let out = rebuild_conversation_from_store(&msgs, &events).expect("rebuild");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["role"], "assistant");
        assert_eq!(out[0]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            out[1],
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "file written" })
        );
    }

    #[test]
    fn dangling_tool_call_falls_back() {
        let tc = json!([{"id": "call_x", "type": "function",
                         "function": {"name": "x", "arguments": "{}"}}])
        .to_string();
        let msgs = vec![msg("assistant", "writing", 1, Some(&tc))];
        // No matching event → an incomplete store → fall back to the
        // client body rather than send a dangling tool_call upstream.
        assert!(rebuild_conversation_from_store(&msgs, &[]).is_none());
    }

    #[test]
    fn unknown_role_falls_back() {
        let msgs = vec![msg("tool", "orphan", 1, None)];
        assert!(rebuild_conversation_from_store(&msgs, &[]).is_none());
    }
}

#[cfg(test)]
mod build_tools_for_round_tests {
    //! Unit tests for the round-level `tools=[]` builder
    //! (plan 1791317253718). Composition order, de-duplication,
    //! and the empty-registry / no-router / no-discovered-set
    //! edges all live here so a future refactor that
    //! accidentally re-orders the three sources trips the
    //! guards.
    use super::*;
    use crate::llm::discovered_tools::DiscoveredTools;
    use async_trait::async_trait;
    use nagent_agents::UserContext;
    use nagent_agents::agents::Agent;
    use nagent_agents::agents::AgentError;
    use serde_json::{Value, json};
    use std::sync::Arc;

    struct StubAgent {
        name: &'static str,
        description: &'static str,
    }

    #[async_trait]
    impl Agent for StubAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            self.description
        }
        fn parameters_schema(&self) -> Value {
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false,
            })
        }
        async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
            Ok("{}".to_string())
        }
    }

    fn weather() -> StubAgent {
        StubAgent {
            name: "get_weather",
            description: "Current / forecast weather at a location.",
        }
    }
    fn calculate() -> StubAgent {
        StubAgent {
            name: "calculate",
            description: "Evaluate an arithmetic expression.",
        }
    }
    fn search_tools_agent() -> StubAgent {
        StubAgent {
            name: nagent_agents::SEARCH_TOOLS_NAME,
            description: "Discover the tools you have for a task.",
        }
    }

    fn names(tools: &[Value]) -> Vec<String> {
        tools
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .map(str::to_string)
            })
            .collect()
    }

    fn registry(agents: Vec<StubAgent>) -> AgentRegistry {
        let mut reg = AgentRegistry::empty();
        for a in agents {
            reg.push_agent(a);
        }
        reg
    }

    #[test]
    fn empty_registry_returns_empty() {
        let reg = AgentRegistry::empty();
        let out = build_tools_for_round(Some(&reg), None, &DiscoveredTools::new(), None, "", &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn none_registry_returns_empty() {
        let out = build_tools_for_round(None, None, &DiscoveredTools::new(), None, "", &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn search_tools_is_first_and_always_present() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert!(!n.is_empty(), "build must return at least search_tools");
        assert_eq!(
            n[0],
            nagent_agents::SEARCH_TOOLS_NAME,
            "search_tools must be the first entry"
        );
        assert!(n.contains(&"get_weather".to_string()));
    }

    #[test]
    fn router_hits_come_after_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather forecast today",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert_eq!(n[1], "get_weather");
    }

    #[test]
    fn discovered_set_lands_after_router_hits() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let sid = uuid::Uuid::new_v4();
        let discovered = DiscoveredTools::new();
        discovered.add(sid, "calculate");
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &discovered,
            Some(sid),
            "weather in Lyon",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert!(n.contains(&"get_weather".to_string()));
        assert!(n.contains(&"calculate".to_string()));
    }

    #[test]
    fn deduplication_keeps_first_occurrence() {
        let reg = registry(vec![search_tools_agent(), weather()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let sid = uuid::Uuid::new_v4();
        let discovered = DiscoveredTools::new();
        discovered.add(sid, "get_weather");
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &discovered,
            Some(sid),
            "weather today",
            &[],
        );
        let n = names(&out);
        let weather_occurrences = n.iter().filter(|s| *s == "get_weather").count();
        assert_eq!(
            weather_occurrences, 1,
            "duplicate get_weather must collapse"
        );
    }

    #[test]
    fn empty_query_yields_only_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "",
            &[],
        );
        let n = names(&out);
        assert_eq!(n, vec![nagent_agents::SEARCH_TOOLS_NAME.to_string()]);
    }

    #[test]
    fn no_router_falls_back_to_search_tools_only() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let out = build_tools_for_round(
            Some(&reg),
            None,
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert_eq!(n, vec![nagent_agents::SEARCH_TOOLS_NAME.to_string()]);
    }

    #[test]
    fn unknown_session_id_yields_only_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert!(n.contains(&"get_weather".to_string()));
        assert!(!n.contains(&"calculate".to_string()));
    }

    fn local_grep() -> StubAgent {
        StubAgent {
            name: "local_grep",
            description: "Search file contents for a literal substring.",
        }
    }

    #[test]
    fn pinned_tools_are_declared_even_without_router_hit() {
        let reg = registry(vec![search_tools_agent(), local_grep()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "",
            &["local_grep"],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert_eq!(n[1], "local_grep");
    }

    #[test]
    fn pinned_tools_dedup_and_unregistered_are_skipped() {
        let reg = registry(vec![search_tools_agent(), local_grep()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "local_grep",
            &["local_grep", "local_exec"],
        );
        let n = names(&out);
        assert_eq!(
            n.iter().filter(|s| *s == "local_grep").count(),
            1,
            "pinned + router hit must collapse to one entry"
        );
        assert!(!n.contains(&"local_exec".to_string()));
    }
}

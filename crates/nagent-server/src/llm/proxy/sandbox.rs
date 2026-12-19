//! Per-request dev-sandbox resolution (P1-5 stage extraction from the
//! `chat_completions` handler).
//!
//! The client sends only the sandbox ID in `body.sandbox`; this stage
//! removes the key (it never reaches the upstream), resolves the root
//! server-side with an ownership check (unknown / foreign id → 400,
//! no path leaked), and injects the ephemeral system hints: the
//! sandbox pin hint, the chat-worktree line, the project rules
//! (H5), and the per-project learned-memory block (PM1). It also
//! captures the artifacts the tool loop needs: the [`SandboxAttachment`],
//! the H7 verify command, the checkpoint root (worktree binding) and
//! the resolved `project_key`.
//!
//! Moved verbatim out of the handler in the P1-5 decomposition
//! no behaviour change.

use axum::Extension;
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;

use crate::auth::session::AuthUser;
use crate::llm::client::LlmError;
use crate::llm::prompt::{build_sandbox_hint, inject_sandbox_hint};
use crate::llm::tool_loop::SandboxAttachment;
use crate::state::{AppState, LlmState, OptArcAgentRegistry, OptArcAuthState};

/// What [`resolve_sandbox`] produced for the request (all `None` when
/// no sandbox is attached — the common case).
pub(super) struct SandboxResolution {
    /// The capability-checked attachment threaded into the tool loop.
    pub attach: Option<SandboxAttachment>,
    /// the post-write verify
    /// command, captured only when a sandbox is attached.
    pub verify_command: Option<String>,
    /// the worktree root to checkpoint before
    /// each write round (`None` when the session owns no worktree).
    pub chat_worktree_root: Option<std::path::PathBuf>,
    /// the resolved project key of the
    /// attached sandbox (`None` when no sandbox or memory is off).
    pub project_key: Option<String>,
    /// the ownership-checked sandbox id of
    /// the request (`None` when no sandbox is attached). Consumed by
    /// the `@diff` mention resolver, which passes it to
    /// `chat_worktree::diff` as the `expected_sandbox` guard.
    pub sandbox_id: Option<Uuid>,
}

/// Resolve the request's dev sandbox (if any) and inject its hints.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_sandbox(
    body: &mut Value,
    app: &AppState,
    auth_user: Option<&Extension<AuthUser>>,
    auth_state: &OptArcAuthState,
    agents: &OptArcAgentRegistry,
    llm_state: &LlmState,
    chat_session_id: Option<Uuid>,
) -> Result<SandboxResolution, LlmError> {
    // optional per-request dev sandbox. The
    // client sends only the sandbox ID in `body.sandbox`; the key is
    // removed here so it never reaches the upstream, and the root is
    // resolved server-side with an ownership check (unknown/foreign
    // id → 400, no path leaked). When a sandbox resolves, an
    // ephemeral system hint tells the LLM the `local_*` tools default
    // to the sandbox root when `root` is omitted.
    //
    // Effective-id resolution (fix for the "first turn outside the
    // sandbox" race): an explicit pin wins; an explicit `null` means
    // this request runs without a sandbox; an ABSENT key falls back
    // to the session's persisted binding — the attach PATCH
    // (`PATCH /v1/chat/session/{sid}`) is the durable intent, while
    // the client's per-request state is ephemeral (a stale tab, or a
    // send racing the attach PATCH, must not silently drop the
    // sandbox). The fallback only fires when every subsystem it needs
    // is wired, so a request from a build/config without sandboxes
    // behaves exactly as before.
    let sandbox_value = body.as_object_mut().and_then(|obj| obj.remove("sandbox"));
    let pinned_invalid = sandbox_value
        .as_ref()
        .map(|v| !v.is_null() && v.as_str().is_none())
        .unwrap_or(false);
    if pinned_invalid {
        return Err(LlmError::BadRequest(
            "`sandbox` must be a sandbox id string or null".into(),
        ));
    }
    let mut effective_sandbox: Option<String> = sandbox_value
        .as_ref()
        .and_then(|v| v.as_str())
        .map(str::to_string);
    if effective_sandbox.is_none()
        && app.sandboxes.is_some()
        && auth_state.0.is_some()
        && auth_user.is_some()
        && let Some(chat_sid) = chat_session_id
        && let Some(auth) = auth_state.0.as_ref()
        && let Some(axum::Extension(user)) = auth_user
        && let Ok(Some(binding)) = auth
            .store
            .for_user(user.id)
            .chat_sessions()
            .get_sandbox(&chat_sid.to_string())
            .await
    {
        effective_sandbox = Some(binding.to_string());
    }
    let mut sandbox_attach: Option<SandboxAttachment> = None;
    // the `[sandboxes]` verify
    // command run after a write round in a sandbox session. Captured
    // only when a sandbox is actually attached (the hook is meaningless
    // without one); threaded into the tool loop.
    let mut verify_command: Option<String> = None;
    // when the session owns a chat worktree and
    // a sandbox is attached, the tool loop checkpoints that worktree
    // before each write round. `None` otherwise.
    let mut chat_worktree_root: Option<std::path::PathBuf> = None;
    // The session's chat-worktree-bound clone `dest` (repo under
    // `<root>/git/`), used to disambiguate the project identity of a
    // multi-repo sandbox. `None` when the session has no worktree.
    let mut worktree_dest: Option<String> = None;
    // the ownership-checked sandbox id,
    // consumed by the `@diff` mention resolver (set only when a
    // sandbox actually resolves).
    let mut sandbox_id: Option<Uuid> = None;
    // the resolved `project_key` of the
    // attached sandbox, threaded into the tool loop so the
    // `project_memory_*` / `project_recall` agents file under the right
    // project. `None` when no sandbox is attached or memory is off.
    let mut project_key: Option<String> = None;
    if let Some(id_str) = effective_sandbox {
        let Some(axum::Extension(user)) = auth_user else {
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
        let sid = uuid::Uuid::parse_str(&id_str)
            .map_err(|_| LlmError::BadRequest("`sandbox` is not a valid sandbox id".into()))?;
        match crate::sandboxes::resolve_for_chat(sb_state, user.id, sid).await {
            Ok(Some(root)) => {
                // Effective capabilities: global lock ?? user
                // preference ?? default true.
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
                // when the session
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
                inject_sandbox_hint(body, &hint);
                // project rules — each clone's
                // `AGENTS.md`, fenced, injected as its own ephemeral
                // block. Per-sandbox opt-out lives on the row
                // (the baseline migration).
                let rules_opt_out = match auth.store.for_user(user.id).sandboxes().get(sid).await {
                    Ok(Some(row)) => row.rules_opt_out,
                    _ => false,
                };
                let rules_block =
                    crate::sandboxes::rules::project_rules_block(&root, rules_opt_out).await;
                if !rules_block.is_empty() {
                    inject_sandbox_hint(
                        body,
                        &format!(
                            "Project rules from the attached sandbox repo — follow them unless \
                         the user overrides.\n{rules_block}"
                        ),
                    );
                }
                // per-project learned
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
                        // Facts block: the injectable recall excludes
                        // `digest` rows (plan 1797586592010 §3.3) —
                        // digests have their own fenced block below.
                        let facts_block = match pm_src
                            .recall_injectable(
                                user.id,
                                &key,
                                crate::llm::prompt::PROJECT_MEMORY_INJECT_TOP_K,
                            )
                            .await
                        {
                            Ok(rows) => crate::llm::prompt::build_project_memory_block(&rows, &key),
                            Err(e) => {
                                warn!(
                                    user_id = %user.id,
                                    error = %e,
                                    "failed to recall project memories for injection; skipping"
                                );
                                None
                            }
                        };
                        if let Some(block) = &facts_block {
                            inject_sandbox_hint(body, block);
                        }
                        // Cross-session handoff (plan §3.3): a NEW
                        // EMPTY session attached to a project receives
                        // at most ONE latest digest whose source
                        // session differs from this one — existing
                        // non-empty sessions never re-receive old
                        // digests. The digest and facts blocks share
                        // ONE bounded budget (~4 KiB); the digest gets
                        // the remainder.
                        if let Some(sid) = chat_session_id {
                            // A store error is treated as NON-empty —
                            // the digest injection skips rather than
                            // guess.
                            let session_empty = match auth
                                .store
                                .for_user(user.id)
                                .chat_messages()
                                .last_ordinal(sid)
                                .await
                            {
                                Ok(last) => last.is_none(),
                                Err(_) => false,
                            };
                            if session_empty {
                                let facts_len = facts_block.as_ref().map_or(0, String::len);
                                let digest_budget =
                                    crate::llm::prompt::PROJECT_MEMORY_SHARED_BUDGET_CHARS
                                        .saturating_sub(facts_len);
                                match pm_src
                                    .latest_digest(user.id, &key, Some(sid.to_string().as_str()))
                                    .await
                                {
                                    Ok(Some(digest)) => {
                                        if let Some(block) =
                                            crate::llm::prompt::build_session_digest_block(
                                                &digest,
                                                &key,
                                                digest_budget,
                                            )
                                        {
                                            inject_sandbox_hint(body, &block);
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(e) => {
                                        warn!(
                                            user_id = %user.id,
                                            error = %e,
                                            "failed to look up the session digest for handoff; skipping"
                                        );
                                    }
                                }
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
                // Capture the verify command only now that a sandbox
                // is actually attached (the hook runs inside it).
                verify_command = sb_state.cfg.verify_command.clone();
                // The `@diff` mention resolver needs the id as the
                // `expected_sandbox` guard of `chat_worktree::diff`.
                sandbox_id = Some(sid);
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

    Ok(SandboxResolution {
        attach: sandbox_attach,
        verify_command,
        chat_worktree_root,
        project_key,
        sandbox_id,
    })
}

//! Per-user prompt blocks + the privacy kill-switch strips (P1-5
//! stage extraction from the `chat_completions` handler).
//!
//! Injects, in stack order: the reply-language block, the short-term
//! memory block, the skills block, the Shortcut story-language block
//! — each sourced from the per-user vault / stores best-effort (a
//! failed read logs and skips, never fails the turn) — then applies
//! the seven privacy kill-switch strips so a disabled subsystem's
//! block never reaches the upstream even if the browser still sent
//! it.
//!
//! Moved verbatim out of the handler in the P1-5 decomposition
//! (consolidated plan §1.2 B): no behaviour change.

use axum::Extension;
use secrecy::ExposeSecret;
use serde_json::Value;
use tracing::warn;

use crate::auth::session::AuthUser;
use crate::config::LlmConfig;
use crate::credentials::{EncryptedSecret, decrypt};
use crate::llm::privacy::{
    strip_project_memory_if_disabled, strip_user_location_if_disabled,
    strip_user_memories_if_disabled, strip_user_reply_language_if_disabled,
    strip_user_shortcut_language_if_disabled, strip_user_skills_if_disabled,
    strip_user_timezone_if_disabled,
};
use crate::llm::prompt::{
    build_memories_block, build_reply_language_block, build_shortcut_language_block,
    build_skills_block, inject_memories_block, inject_reply_language_block,
    inject_shortcut_language_block, inject_skills_block,
};
use crate::state::{LlmState, OptArcAuthState};

/// Inject the per-user blocks into `body` and apply the kill-switch
/// strips. `auth_user` / `auth_state` are `None` on the
/// `auth.enabled = false` trust boundary — the whole injection is
/// then skipped and only the strips run.
#[allow(clippy::too_many_arguments)]
pub(super) async fn inject_user_blocks(
    body: &mut Value,
    cfg: &LlmConfig,
    llm_state: &LlmState,
    agents_cfg: &crate::config::AgentConfig,
    auth_user: Option<&Extension<AuthUser>>,
    auth_state: &OptArcAuthState,
) {
    if let (Some(axum::Extension(user)), Some(auth_arc)) = (auth_user, auth_state.0.as_ref()) {
        match auth_arc.store.for_user(user.id).preferences().get().await {
            Ok(prefs) => {
                if let Some(block) = build_reply_language_block(prefs.reply_language.as_deref()) {
                    inject_reply_language_block(body, &block);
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
                                inject_memories_block(body, &block);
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
                    let last_user_message = body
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
                        inject_skills_block(body, &block);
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
                                inject_shortcut_language_block(body, &block);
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
    strip_user_location_if_disabled(body, cfg.allow_user_location);
    strip_user_timezone_if_disabled(body, cfg.allow_user_timezone);
    strip_user_reply_language_if_disabled(body, cfg.allow_user_reply_language);
    strip_user_memories_if_disabled(body, cfg.allow_user_memory);
    // Consolidated plan §2.2 PM1: the per-project memory block shares
    // the `LLM_ALLOW_USER_MEMORY` kill-switch (defence-in-depth strip).
    strip_project_memory_if_disabled(body, cfg.allow_user_memory);
    strip_user_shortcut_language_if_disabled(body, cfg.allow_user_shortcut_language);
    // Plan 1796053196518 phase 2: the skills kill-switch. When
    // `LLM_ALLOW_USER_SKILLS=false`, strip the `USER_SKILLS_MARKER`-
    // prefixed system message before it reaches the upstream model.
    strip_user_skills_if_disabled(body, cfg.allow_user_skills);
}

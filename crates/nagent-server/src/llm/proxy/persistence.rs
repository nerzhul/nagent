//! Turn persistence + the L7 conversation rebuild (P1-5 stage
//! extraction from the `chat_completions` handler).
//!
//! Three responsibilities, all DB-facing and session-bound:
//!
//! - [`chat_store_handles`] — the scoped `(user, session)` handles for
//!   `chat_messages` / `chat_tool_events` / `chat_compactions`
//!   (migration `0042`), `None` on the `auth.enabled = false` trust
//!   boundary.
//! - [`persist_turn_user_message`] — upsert the turn's user message
//!   (from the ORIGINAL client body, before the permission intercept
//!   can strip the sentinel) + derive the session title from the
//!   first message.
//! - [`rebuild_conversation_in_body`] — replace the client-sent
//!   conversation tail with the lossless store replay (L7), starting
//!   from the persisted compaction summary when one exists (P0-1).
//!
//! Moved verbatim out of the handler in the P1-5 decomposition
//! (consolidated plan §1.2 B): no behaviour change.

use serde_json::Value;
use tracing::warn;
use uuid::Uuid;

use nagent_db::chat_compactions::ScopedChatCompactions;
use nagent_db::chat_message_blocks::ScopedChatMessageBlocks;
use nagent_db::chat_messages::ScopedChatMessages;
use nagent_db::chat_tool_events::ScopedChatToolEvents;

use crate::llm::compaction::rebuild_conversation_with_compaction;
use crate::state::AppState;

/// The scoped store handles for one chat turn (see the module docs).
pub(super) struct ChatStoreHandles {
    pub chat_messages: Option<ScopedChatMessages>,
    pub chat_tool_events: Option<ScopedChatToolEvents>,
    pub chat_compactions: Option<ScopedChatCompactions>,
    pub chat_blocks: Option<ScopedChatMessageBlocks>,
}

/// Build the scoped handles for `user_id` (all `None` on the
/// `auth.enabled = false` trust boundary or when the messages
/// subsystem is not wired).
pub(super) fn chat_store_handles(app: &AppState, user_id: Uuid) -> ChatStoreHandles {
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
    // P0-1 (consolidated plan §1.3): scoped compaction-summary store
    // (migration 0042). The rebuild below reads it to start from the
    // persisted summary; the pre-send gate and the tool loop's
    // compaction funnels write it after every summary.
    let chat_compactions = if user_id != uuid::Uuid::nil() {
        app.chat_messages
            .as_ref()
            .map(|cm| cm.compactions.for_user(user_id))
    } else {
        None
    };
    // Chat turn timeline UI phase 4: scoped turn-timeline blocks
    // (migration 0043). The tool loop writes the ordered block
    // sequence of every persisted assistant turn here.
    let chat_blocks = if user_id != uuid::Uuid::nil() {
        app.chat_messages
            .as_ref()
            .map(|cm| cm.blocks.for_user(user_id))
    } else {
        None
    };
    ChatStoreHandles {
        chat_messages,
        chat_tool_events,
        chat_compactions,
        chat_blocks,
    }
}

/// Persist the turn's user message + derive the session title.
/// Best-effort by contract: every failure logs and continues — a
/// persistence hiccup never fails the turn.
pub(super) async fn persist_turn_user_message(
    app: &AppState,
    chat_session_id: Option<Uuid>,
    user_id: Uuid,
    persist_last_user: Option<&Value>,
    chat_messages: Option<&ScopedChatMessages>,
) {
    if let (Some(sid), Some(scoped)) = (chat_session_id, chat_messages.cloned())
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
}

/// Strip the client-minted message `id` field so no upstream ever
/// sees this internal field (it is only meaningful for the upsert
/// above).
pub(super) fn strip_client_message_ids(body: &mut Value) {
    // The client-sent message `id` is only meaningful for the upsert
    // above; strip it so no upstream ever sees this internal field.
    if let Some(arr) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for m in arr.iter_mut() {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("id");
            }
        }
    }
}

/// Replace the client-sent conversation tail with the lossless store
/// replay (L7), starting from the persisted compaction summary when
/// one exists (P0-1). Gated on a bound session + wired stores; on any
/// gap the client body is kept verbatim — the fallback IS the
/// pre-rebuild behaviour, so this is strictly additive.
pub(super) async fn rebuild_conversation_in_body(
    body: &mut Value,
    chat_session_id: Option<Uuid>,
    chat_messages: &Option<ScopedChatMessages>,
    chat_tool_events: &Option<ScopedChatToolEvents>,
    chat_compactions: &Option<ScopedChatCompactions>,
) {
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
    //
    // P0-1 (consolidated plan §1.3): when the session carries a
    // persisted compaction row (migration `0042`), the rebuild starts
    // from the summary — the rows it covers are skipped instead of
    // replayed, so a long session's per-turn summarize cost stops
    // growing with its length. The UI keeps the full history; only the
    // LLM-facing context is compacted.
    if let (Some(sid), Some(msgs), Some(events)) = (
        chat_session_id,
        chat_messages.as_ref(),
        chat_tool_events.as_ref(),
    ) {
        let stored = msgs.list(sid).await.unwrap_or_default();
        let stored_events = events.list(sid).await.unwrap_or_default();
        let compaction = match chat_compactions.as_ref() {
            Some(c) => c.get(sid).await.ok().flatten(),
            None => None,
        };
        if let Some(conversation) =
            rebuild_conversation_with_compaction(&stored, &stored_events, compaction.as_ref())
            && let Some(arr) = body.get_mut("messages").and_then(|m| m.as_array_mut())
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
}

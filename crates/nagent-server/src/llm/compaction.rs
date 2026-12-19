//! Persisted context-compaction state + the server-side conversation rebuild (L7) it feeds.
//!
//! Two responsibilities live here because they share the same store
//! replay:
//!
//! 1. **Rebuild** — turn the persisted `chat_messages` rows +
//!    `chat_tool_events` results back into a `messages` array for the
//!    upstream. When the session has a persisted compaction row
//!    (migration `0003`), the rebuild starts from the summary: the
//!    rows it covers are skipped and the summary is replayed as a
//!    system message. The UI keeps reading the full history — only
//!    the LLM-facing context is compacted.
//!
//! 2. **Persist** — after any compaction funnel produced a summary
//!    (proactive, reactive-after-400, or the pre-send gate), compute
//!    the covered-through marker and upsert the session's row. The
//!    marker is the `chat_messages.ordinal` of the last row the
//!    summary covers, found by aligning the compacted body's kept
//!    tail against the store replay. Every alignment failure fails
//!    open: nothing is persisted, the wire body stays compacted for
//!    this turn, and the next turn replays the full history — exactly
//!    the pre-P0-1 behaviour.
//!
//! Why the alignment is safe: rows are appended in conversation
//! order and the kept tail is the suffix of the body's conversation,
//! so the tail must be the exact suffix of the store replay when the
//! two agree. Divergences (H7 verify observations, approval-resume
//! nudges, client-only history) simply fail the equality check and
//! skip persistence — a missed persistence costs one extra summarize
//! next turn, a wrong marker would silently shadow real messages.

use serde_json::{Value, json};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::llm::context_budget::{Budget, split_units};
use nagent_db::chat_compactions::{CompactionRecord, NewCompaction, ScopedChatCompactions};
use nagent_db::chat_messages::{MessageRecord, ScopedChatMessages};
use nagent_db::chat_tool_events::{ScopedChatToolEvents, ToolEventRecord};

/// PM2 digest hook context (plan 1797586592010 §5.2): present only
/// when a compaction funnel may write the session's automatic digest —
/// the caller resolved the user, the project key, and the writer port
/// (the writer itself is `None` under the operator kill switch, and
/// the user `memory_enabled` opt-in is re-checked here at write time,
/// after the compaction persisted, so the check costs a DB read only
/// when a summary actually lands).
pub(crate) struct CompactionDigestHooks<'a> {
    pub user_id: Uuid,
    pub project_key: &'a str,
    pub writer: &'a (dyn crate::session_digests::SessionDigestWriter + 'a),
    pub db: &'a nagent_db::Db,
}

/// Rebuild the tool-loop conversation from the persisted store.
/// Returns `None` — the caller then keeps the client-sent body
/// verbatim — when the store is empty or not self-consistent: an
/// assistant `tool_call` with no matching `chat_tool_events` row, or
/// a message with an unrecognised role. Each persisted assistant row
/// carries its `tool_calls` (the baseline migration), so the
/// `assistant{tool_calls} + tool{result}` units replay losslessly and
/// the call arguments survive a reload (the client used to
/// synthesize `arguments:"{}"`).
pub(crate) fn rebuild_conversation_from_store(
    messages: &[MessageRecord],
    tool_events: &[ToolEventRecord],
) -> Option<Vec<Value>> {
    if messages.is_empty() {
        return None;
    }
    let refs: Vec<&MessageRecord> = messages.iter().collect();
    replay_rows(&refs, tool_events)
}

/// Rebuild starting from the persisted compaction summary (P0-1).
/// With `None` this is exactly [`rebuild_conversation_from_store`].
/// With a row, the messages whose `ordinal <= covered_through` are
/// represented by the summary alone; the rest replay verbatim after
/// it. Falls back to the full replay when the marker is degenerate
/// (`< 1`) or would leave nothing to replay — a row should never
/// reach those states (the kept tail is non-empty at compaction time
/// and rows are append-only), but the fallback keeps a corrupted row
/// harmless.
pub(crate) fn rebuild_conversation_with_compaction(
    messages: &[MessageRecord],
    tool_events: &[ToolEventRecord],
    compaction: Option<&CompactionRecord>,
) -> Option<Vec<Value>> {
    let Some(compaction) = compaction else {
        return rebuild_conversation_from_store(messages, tool_events);
    };
    if compaction.covered_through < 1 {
        return rebuild_conversation_from_store(messages, tool_events);
    }
    let kept: Vec<&MessageRecord> = messages
        .iter()
        .filter(|m| m.ordinal > compaction.covered_through)
        .collect();
    if kept.is_empty() {
        return rebuild_conversation_from_store(messages, tool_events);
    }
    // The note mirrors the wire-side funnel's format
    // (`context_budget::compacted_messages`) so the model sees the
    // same shape whether the summary was produced this turn or
    // restored from the store.
    let covered: Vec<&MessageRecord> = messages
        .iter()
        .filter(|m| m.ordinal <= compaction.covered_through)
        .collect();
    let covered_messages: usize = covered.iter().filter_map(|m| messages_produced_by(m)).sum();
    let note = format!(
        "Auto-compacted summary of the earlier conversation ({covered_messages} messages):\n{}",
        compaction.summary.trim()
    );
    let mut out = vec![json!({ "role": "system", "content": note })];
    out.extend(replay_rows(&kept, tool_events)?);
    Some(out)
}

/// Replay a slice of rows into wire messages. One message per
/// `user` / `system` / plain-`assistant` row; an `assistant` row with
/// `tool_calls` produces the assistant message plus one `tool`
/// message per call (each looked up in `tool_events`). Any dangling
/// `tool_call` or unknown role aborts the whole replay (`None`) —
/// the caller falls back to the client body rather than send an
/// inconsistent conversation upstream.
///
/// `pub(crate)` so the PM2 digest service (plan 1797586592010 §5.1)
/// can replay the uncovered tail of a session with the same shape the
/// rebuild uses.
pub(crate) fn replay_rows(
    rows: &[&MessageRecord],
    tool_events: &[ToolEventRecord],
) -> Option<Vec<Value>> {
    let mut events_by_id: std::collections::HashMap<&str, &ToolEventRecord> =
        std::collections::HashMap::new();
    for ev in tool_events {
        events_by_id.insert(ev.tool_call_id.as_str(), ev);
    }
    let mut out = Vec::with_capacity(rows.len());
    for m in rows {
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

/// Number of wire messages one row produces during a replay — the
/// same counting [`replay_rows`] applies, used to map a position in
/// the replay back to its row. `None` for a row the replay would
/// reject (unknown role) or an unparseable `tool_calls` payload.
fn messages_produced_by(row: &MessageRecord) -> Option<usize> {
    match row.role.as_str() {
        "user" | "system" => Some(1),
        "assistant" => match row.tool_calls.as_deref() {
            Some(tc_json) => {
                let tool_calls: Vec<Value> = serde_json::from_str(tc_json).ok()?;
                Some(1 + tool_calls.len())
            }
            None => Some(1),
        },
        _ => None,
    }
}

/// Compute the covered-through marker for a compaction and upsert the
/// session's persisted row. Call it AFTER the wire body was rewritten
/// with the summary; `body_messages` must be the messages as they were
/// BEFORE the rewrite (the kept tail is derived from them), and
/// `summary` is the raw summary text (the todo re-injection block is
/// appended wire-side and must not persist — a stale block would
/// shadow the fresh one every funnel re-injects).
///
/// Best-effort by contract: every failure (store unreachable, replay
/// inconsistent, tail alignment failed) logs at debug/warn and returns
/// `None`. The turn is never failed by persistence.
///
/// `digest` is the PM2 hook context (plan 1797586592010 §5.2): when
/// present AND the user's `memory_enabled` opt-in is on, the
/// automatic session digest is upserted from the raw summary + the
/// alignment marker AFTER the compaction row landed. The write is
/// best-effort — a failure (including the credential-scan refusal) is
/// logged content-free and never changes the compaction outcome. When
/// the marker could not be established, no digest is written: a digest
/// must never claim coverage the compaction could not prove.
// The three scoped stores + the session id are the persistence target;
// the body/budget/summary are the funnel inputs; `digest` is the PM2
// hook context. Bundling them into a struct would only move the
// argument list one level up — every call site already holds these
// pieces (the tool loop's `ToolLoopCtx` destructuring).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn persist_compaction(
    chat_messages: &ScopedChatMessages,
    chat_tool_events: &ScopedChatToolEvents,
    chat_compactions: &ScopedChatCompactions,
    sid: Uuid,
    body_messages: &[Value],
    budget: Budget,
    summary: &str,
    digest: Option<CompactionDigestHooks<'_>>,
) -> Option<i64> {
    let (_system_count, units) = split_units(body_messages);
    if units.len() <= budget.keep_last {
        // Nothing was compacted — the funnel should not have called.
        return None;
    }
    let compact_count = units.len() - budget.keep_last;
    let tail_start = units[compact_count].indexes[0];
    let tail = &body_messages[tail_start.min(body_messages.len())..];
    if tail.is_empty() {
        return None;
    }
    let rows = match chat_messages.list(sid).await {
        Ok(rows) => rows,
        Err(e) => {
            debug!(error = %e, "compaction: message list failed; summary not persisted");
            return None;
        }
    };
    let events = match chat_tool_events.list(sid).await {
        Ok(events) => events,
        Err(e) => {
            debug!(error = %e, "compaction: tool-event list failed; summary not persisted");
            return None;
        }
    };
    let replay = match rebuild_conversation_from_store(&rows, &events) {
        Some(replay) => replay,
        None => {
            debug!("compaction: store replay inconsistent; summary not persisted");
            return None;
        }
    };
    let Some(marker) = covered_through_marker(&rows, &replay, tail) else {
        debug!("compaction: kept tail does not align with the store replay; summary not persisted");
        return None;
    };
    match chat_compactions
        .upsert(
            sid,
            NewCompaction {
                id: Uuid::new_v4(),
                summary: summary.to_string(),
                covered_through: marker,
            },
        )
        .await
    {
        Ok(_) => {
            debug!(
                session_id = %sid,
                covered_through = marker,
                "compaction: summary persisted"
            );
            if let Some(hooks) = digest {
                maybe_write_compaction_digest(hooks, sid, summary, marker).await;
            }
            Some(marker)
        }
        Err(e) => {
            warn!(error = %e, "compaction: failed to persist summary; the next turn replays the full history");
            None
        }
    }
}

/// The PM2 digest write at the compaction choke point (plan §5.2):
/// re-check the user opt-in, build the honest coverage header, and
/// upsert through the writer port. Every outcome is logged
/// content-free — ids, counts, detector labels — and never changes
/// the compaction result (fail-open, like the funnel itself).
async fn maybe_write_compaction_digest(
    hooks: CompactionDigestHooks<'_>,
    sid: Uuid,
    summary: &str,
    marker: i64,
) {
    // The user opt-in: the digest follows the same `memory_enabled`
    // preference as the injection block (plan §3.2). A missing
    // preferences row reads as `false` (the baseline migration default).
    let enabled = hooks
        .db
        .for_user(hooks.user_id)
        .preferences()
        .get()
        .await
        .ok()
        .map(|p| p.memory_enabled)
        .unwrap_or(false);
    if !enabled {
        return;
    }
    let content = crate::session_digests::digest_content(summary, Some(marker));
    match hooks
        .writer
        .upsert_automatic_digest(hooks.user_id, hooks.project_key, sid, &content)
        .await
    {
        Ok(digest_id) => debug!(
            session_id = %sid,
            digest_id = %digest_id,
            "compaction: automatic session digest refreshed"
        ),
        Err(e) => warn!(
            session_id = %sid,
            error = %e,
            "compaction: automatic session digest write failed"
        ),
    }
}

/// Align the kept tail against the store replay and return the
/// `chat_messages.ordinal` of the last row the summary covers — the
/// row just before the first kept row. `None` when the alignment
/// fails (the tail is not the exact suffix of the replay) or when
/// nothing would be covered (`start == 0`): the caller persists
/// nothing and the next turn falls back to the full replay.
fn covered_through_marker(rows: &[MessageRecord], replay: &[Value], tail: &[Value]) -> Option<i64> {
    if replay.len() < tail.len() {
        return None;
    }
    let start = replay.len() - tail.len();
    if start == 0 {
        // The tail is the whole replay — the compacted-away region
        // has no store counterpart; persisting a marker here would
        // shadow rows the summary never saw.
        return None;
    }
    for (i, t) in tail.iter().enumerate() {
        if !replay_message_matches(&replay[start + i], t) {
            return None;
        }
    }
    // Walk the rows counting the messages each produces; the row
    // whose span contains `start` is the first KEPT row, so the last
    // covered row is the one before it.
    let mut idx = 0usize;
    let mut prev_ordinal: Option<i64> = None;
    for row in rows {
        let produced = messages_produced_by(row)?;
        if idx + produced > start {
            // The tail's first message must START the row, not fall
            // inside it. A mid-row start would mean the summary covers
            // a row whose messages are also replayed verbatim
            // (duplication) — the real funnels never produce one
            // (`split_units` keeps tool exchanges whole), but failing
            // open keeps a corrupted caller harmless.
            if idx != start {
                return None;
            }
            return prev_ordinal;
        }
        prev_ordinal = Some(row.ordinal);
        idx += produced;
    }
    None
}

/// One replay message vs. one body message: same role, and either
/// the same content (user / assistant / system) or the same
/// `tool_call_id` + content (tool results — the body carries the same
/// `content_llm` the store persisted).
fn replay_message_matches(replay_msg: &Value, body_msg: &Value) -> bool {
    let replay_role = replay_msg.get("role").and_then(Value::as_str);
    let body_role = body_msg.get("role").and_then(Value::as_str);
    if replay_role != body_role {
        return false;
    }
    if replay_role == Some("tool") {
        replay_msg.get("tool_call_id") == body_msg.get("tool_call_id")
            && replay_msg.get("content") == body_msg.get("content")
    } else {
        replay_msg.get("content") == body_msg.get("content")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn msg(role: &str, content: &str, ordinal: i64, tool_calls: Option<&str>) -> MessageRecord {
        MessageRecord {
            id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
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
            id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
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

    fn compaction(summary: &str, covered_through: i64) -> CompactionRecord {
        CompactionRecord {
            id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            summary: summary.into(),
            covered_through,
            ts: Utc::now(),
        }
    }

    fn two_call_tool_calls_json() -> String {
        json!([
            {"id": "call_1", "type": "function",
             "function": {"name": "local_write_file", "arguments": "{}"}},
            {"id": "call_2", "type": "function",
             "function": {"name": "local_read_file", "arguments": "{}"}}
        ])
        .to_string()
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

    #[test]
    fn compaction_rebuild_starts_from_the_summary() {
        // Rows 1-2 covered by the summary; rows 3-4 replay verbatim.
        let msgs = vec![
            msg("user", "old question", 1, None),
            msg("assistant", "old answer", 2, None),
            msg("user", "new question", 3, None),
            msg("assistant", "new answer", 4, None),
        ];
        let comp = compaction("the user asked about X; we answered Y", 2);
        let out = rebuild_conversation_with_compaction(&msgs, &[], Some(&comp)).expect("rebuild");
        assert_eq!(out.len(), 3, "summary + 2 kept messages");
        assert_eq!(out[0]["role"], "system");
        let note = out[0]["content"].as_str().unwrap();
        assert!(note.contains("Auto-compacted summary"));
        assert!(note.contains("(2 messages)"));
        assert!(note.contains("the user asked about X"));
        assert_eq!(out[1], json!({ "role": "user", "content": "new question" }));
        assert_eq!(
            out[2],
            json!({ "role": "assistant", "content": "new answer" })
        );
    }

    #[test]
    fn compaction_rebuild_counts_tool_messages_in_the_note() {
        // The covered region spans the user row (1 message) + the
        // assistant row carrying two tool calls (3 wire messages) →
        // the note says "(4 messages)".
        let tc = two_call_tool_calls_json();
        let msgs = vec![
            msg("user", "old", 1, None),
            msg("assistant", "working", 2, Some(&tc)),
            msg("user", "new", 3, None),
        ];
        let events = vec![
            tool_event("call_1", "wrote", 3),
            tool_event("call_2", "read", 4),
        ];
        let comp = compaction("summary text", 2);
        let out =
            rebuild_conversation_with_compaction(&msgs, &events, Some(&comp)).expect("rebuild");
        assert!(out[0]["content"].as_str().unwrap().contains("(4 messages)"));
        // The kept tail replays the post-marker rows only.
        assert_eq!(out.len(), 2);
        assert_eq!(out[1], json!({ "role": "user", "content": "new" }));
    }

    #[test]
    fn compaction_none_is_the_full_replay() {
        let msgs = vec![msg("user", "hi", 1, None)];
        let a = rebuild_conversation_from_store(&msgs, &[]);
        let b = rebuild_conversation_with_compaction(&msgs, &[], None);
        assert_eq!(a, b);
    }

    #[test]
    fn degenerate_marker_falls_back_to_the_full_replay() {
        let msgs = vec![msg("user", "hi", 1, None), msg("assistant", "yo", 2, None)];
        let comp = compaction("summary", 0);
        let out = rebuild_conversation_with_compaction(&msgs, &[], Some(&comp)).expect("rebuild");
        assert_eq!(out.len(), 2, "marker < 1 must not shadow row 1");
        assert_eq!(out[0]["role"], "user");
    }

    #[test]
    fn marker_covering_everything_falls_back_to_the_full_replay() {
        let msgs = vec![msg("user", "hi", 1, None)];
        let comp = compaction("summary", 5);
        let out = rebuild_conversation_with_compaction(&msgs, &[], Some(&comp)).expect("rebuild");
        assert_eq!(
            out.len(),
            1,
            "an empty kept tail must not produce a summary-only body"
        );
    }

    #[test]
    fn marker_maps_the_tail_back_to_the_row_boundary() {
        // Rows: user(1), assistant+2 tool_calls(2), user(3).
        // Replay: [user, assistant, tool, tool, user] (5 messages).
        // Tail = [user "new"] (the last message) → start = 4 → the
        // row containing index 4 is row 3 → marker = 2.
        let tc = two_call_tool_calls_json();
        let rows = vec![
            msg("user", "old", 1, None),
            msg("assistant", "working", 2, Some(&tc)),
            msg("user", "new", 3, None),
        ];
        let events = vec![
            tool_event("call_1", "wrote", 3),
            tool_event("call_2", "read", 4),
        ];
        let replay = replay_rows(&rows.iter().collect::<Vec<_>>(), &events).expect("replay");
        let tail = vec![json!({ "role": "user", "content": "new" })];
        assert_eq!(covered_through_marker(&rows, &replay, &tail), Some(2));
    }

    #[test]
    fn marker_fails_when_the_tail_is_not_the_replay_suffix() {
        let rows = vec![msg("user", "old", 1, None), msg("assistant", "a", 2, None)];
        let replay = vec![
            json!({ "role": "user", "content": "old" }),
            json!({ "role": "assistant", "content": "a" }),
        ];
        // The body tail carries a message the store never persisted
        // (e.g. an H7 verify observation or an approval nudge).
        let tail = vec![
            json!({ "role": "assistant", "content": "a" }),
            json!({ "role": "user", "content": "not persisted" }),
        ];
        assert_eq!(covered_through_marker(&rows, &replay, &tail), None);
    }

    #[test]
    fn marker_fails_when_the_tail_is_longer_than_the_replay() {
        let rows = vec![msg("user", "old", 1, None)];
        let replay = vec![json!({ "role": "user", "content": "old" })];
        let tail = vec![
            json!({ "role": "user", "content": "old" }),
            json!({ "role": "user", "content": "new" }),
        ];
        assert_eq!(covered_through_marker(&rows, &replay, &tail), None);
    }

    #[test]
    fn marker_fails_when_nothing_would_be_covered() {
        let rows = vec![msg("user", "old", 1, None)];
        let replay = vec![json!({ "role": "user", "content": "old" })];
        let tail = vec![json!({ "role": "user", "content": "old" })];
        // start == 0 → the summary would cover nothing.
        assert_eq!(covered_through_marker(&rows, &replay, &tail), None);
    }

    #[test]
    fn tool_message_alignment_uses_tool_call_id_and_content() {
        let tc = json!([{"id": "call_1", "type": "function",
                         "function": {"name": "t", "arguments": "{}"}}])
        .to_string();
        let rows = vec![
            msg("user", "old", 1, None),
            msg("assistant", "working", 2, Some(&tc)),
            msg("user", "new", 3, None),
        ];
        let events = vec![tool_event("call_1", "result text", 2)];
        // Replay: [user, assistant, tool, user] (4 messages).
        let replay = replay_rows(&rows.iter().collect::<Vec<_>>(), &events).expect("replay");
        // A realistic kept tail starts at a unit boundary — here the
        // trailing user message alone → the covered rows are 1-2 →
        // marker = 2.
        let tail = vec![json!({ "role": "user", "content": "new" })];
        assert_eq!(covered_through_marker(&rows, &replay, &tail), Some(2));
        // A tail starting MID-unit (the tool result without its
        // assistant) must not persist: the summary would cover the
        // assistant row whose tool result is replayed verbatim.
        let mid_unit = vec![
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "result text" }),
            json!({ "role": "user", "content": "new" }),
        ];
        assert_eq!(covered_through_marker(&rows, &replay, &mid_unit), None);
        // A different content for the same call id must not align.
        let wrong = vec![
            json!({ "role": "user", "content": "old" }),
            json!({ "role": "assistant", "content": "working" }),
            json!({ "role": "tool", "tool_call_id": "call_1", "content": "other" }),
        ];
        assert_eq!(covered_through_marker(&rows, &replay, &wrong), None);
    }

    #[test]
    fn messages_produced_by_rejects_unknown_roles() {
        assert_eq!(messages_produced_by(&msg("tool", "x", 1, None)), None);
        assert_eq!(messages_produced_by(&msg("user", "x", 1, None)), Some(1));
        let bad = msg("assistant", "x", 1, Some("not json"));
        assert_eq!(messages_produced_by(&bad), None);
    }
}

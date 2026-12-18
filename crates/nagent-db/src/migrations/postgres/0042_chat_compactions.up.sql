-- 0042_chat_compactions.up.sql — persisted compaction summary
-- (consolidated plan §1.3, P0-1: persisted / incremental context
-- compaction).
--
-- Reversed by `0042_chat_compactions.down.sql`; keep the two siblings
-- in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Before P0-1 the compaction state was wire-only: every turn the L7
-- store rebuild restored the full conversation, the pre-send budget
-- gate dropped older units without summarizing them, and the
-- summarize funnels re-summarized the ever-growing older set from raw
-- on every turn (O(n) per turn, the "compacts more and more each
-- iteration" symptom). This table persists the summary + a
-- covered-through marker per session so the rebuild starts from the
-- summary instead of the raw history, while `chat_messages` keeps the
-- full history for the UI.
--
-- Semantics:
--   summary          — the raw compaction summary text (the todo
--                      re-injection block is NOT part of it; it is
--                      appended wire-side on every compaction funnel
--                      so a stale block never persists).
--   covered_through  — `chat_messages.ordinal` of the LAST row whose
--                      content the summary covers. The rebuild
--                      replays `ordinal > covered_through` verbatim
--                      after the summary system message. Computed by
--                      aligning the kept tail of the compacted body
--                      against the store replay (see
--                      `nagent-server/src/llm/compaction.rs`); a
--                      session with no row behaves exactly as before
--                      (full replay).
--
-- One active row per `(user_id, session_id)` (unique index): a new
-- compaction supersedes the previous one — its summarizer input
-- already carries the previous summary as context, so the newest
-- summary subsumes it. Session deletion cascades (same FK shape as
-- `chat_messages`, migration 0012).
--
-- Portability notes (mirrors `0041_reminders.up.sql`):
--   * TEXT columns for UUIDs + RFC 3339 UTC timestamps on both
--     engines; bindings go through `.to_string()` / fixed-width
--     RFC 3339 strings.
--   * The unique index doubles as the `ON CONFLICT (user_id,
--     session_id)` target for the upsert on both engines.

CREATE TABLE IF NOT EXISTS chat_compactions (
    id              TEXT    NOT NULL PRIMARY KEY,
    session_id      TEXT    NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    user_id         TEXT    NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
    summary         TEXT    NOT NULL,
    covered_through INTEGER NOT NULL,
    created_at      TEXT    NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS chat_compactions_session
    ON chat_compactions (user_id, session_id);
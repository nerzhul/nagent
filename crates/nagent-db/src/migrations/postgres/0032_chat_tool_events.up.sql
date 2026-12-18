-- 0032_chat_tool_events.up.sql — per-session tool-call trace.
--
-- Reversed by `0032_chat_tool_events.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- The tool loop streams every tool result to the browser over SSE; this
-- table persists the same events so a page reload / session switch can
-- re-render the full live flow. Two content columns:
--   - `content_full` — the raw payload shown to the human, never sent
--     back inside an LLM prompt;
--   - `content_llm`  — the (possibly summarized) version that entered
--     the model's context.
-- Ownership mirrors `chat_messages` (migration 0012): every row is keyed
-- on `(user_id, session_id)` so a route can verify the binding once via
-- `ChatSessions::touch_and_verify` and then only touch rows scoped to
-- that pair.

CREATE TABLE IF NOT EXISTS chat_tool_events (
    id              TEXT        NOT NULL PRIMARY KEY,
    session_id    TEXT        NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    user_id       TEXT        NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
    ordinal       INTEGER     NOT NULL,
    tool_call_id  TEXT        NOT NULL,
    name          TEXT        NOT NULL,
    ok            INTEGER     NOT NULL,
    content_full  TEXT        NOT NULL,
    content_llm   TEXT        NOT NULL,
    ts            TEXT        NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

CREATE INDEX IF NOT EXISTS chat_tool_events_session_ordinal
    ON chat_tool_events (session_id, ordinal);

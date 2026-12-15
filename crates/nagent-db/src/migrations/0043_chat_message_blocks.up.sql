-- 0043_chat_message_blocks.up.sql — per-turn ordered block timeline
-- (chat turn timeline UI, phase 4).
--
-- Reversed by `0043_chat_message_blocks.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- One assistant turn is now persisted as an ORDERED sequence of
-- blocks instead of two flat columns: `reasoning` (the real
-- delta.reasoning trace) and `content` (the final answer only, since
-- phase 2 stopped lumping the inter-tool narration in there). The
-- narration rounds used to vanish into the collapsed reasoning pill
-- on reload; here they survive as first-class `text` blocks, so a
-- reload renders exactly what the live stream showed.
--
-- Block kinds:
--   reasoning — the model's thinking trace (rendered collapsed).
--   text      — one round's visible content (narration or answer).
--   tool      — a dispatched tool call; `payload` is the JSON
--     `{"tool_call_id": "…"}` joining the `chat_tool_events` row
--     (name / ok / content_llm / duration / decision live there).
--
-- `chat_messages.content` / `.reasoning` keep their meaning for the
-- L7 wire rebuild and old clients; the columns are NOT removed.
--
-- Ownership mirrors `chat_tool_events` (migration 0032): every row
-- carries `(user_id, session_id)` so the scoped repository filter
-- cannot be dropped by accident; `message_id` cascades with the
-- parent message (and transitively with session / user deletes).
-- The composite primary key doubles as the per-message ordering
-- index — no extra index needed.

CREATE TABLE IF NOT EXISTS chat_message_blocks (
    message_id TEXT    NOT NULL REFERENCES chat_messages(id) ON DELETE CASCADE,
    session_id TEXT    NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    user_id    TEXT    NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
    ordinal    INTEGER NOT NULL,
    kind       TEXT    NOT NULL,
    payload    TEXT    NOT NULL,
    PRIMARY KEY (message_id, ordinal)
);
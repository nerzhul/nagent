-- 0034_chat_tool_events_duration.up.sql — wall-clock dispatch time of a
-- tool call, in milliseconds, so the chat UI can still show "412 ms"
-- after a reload. The `tool_result` SSE frame already carries it live;
-- nothing persisted it before, so the duration vanished on CTRL+F5.
-- NULL = the call never ran (denied, blocked, unknown tool).
--
-- Reversed by 0034_chat_tool_events_duration.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_tool_events ADD COLUMN duration_ms BIGINT NULL;

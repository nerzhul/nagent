-- 0034_chat_tool_events_duration.down.sql — revert 0034_chat_tool_events_duration.up.sql.

ALTER TABLE chat_tool_events DROP COLUMN duration_ms;

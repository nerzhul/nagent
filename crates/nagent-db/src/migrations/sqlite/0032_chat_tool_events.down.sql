-- 0032_chat_tool_events.down.sql — reverse of 0032_chat_tool_events.up.sql.

DROP INDEX IF EXISTS chat_tool_events_session_ordinal;
DROP TABLE IF EXISTS chat_tool_events;

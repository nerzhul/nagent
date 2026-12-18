-- 0039_chat_messages_tool_calls.down.sql — revert 0039.

ALTER TABLE chat_messages DROP COLUMN tool_calls;
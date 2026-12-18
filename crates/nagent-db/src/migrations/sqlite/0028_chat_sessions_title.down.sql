-- 0028_chat_sessions_title.down.sql — revert 0028_chat_sessions_title.up.sql.

ALTER TABLE chat_sessions DROP COLUMN title;

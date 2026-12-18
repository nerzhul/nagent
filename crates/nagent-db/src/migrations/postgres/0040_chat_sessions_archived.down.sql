-- 0040_chat_sessions_archived.down.sql — drop the archive flag.

ALTER TABLE chat_sessions DROP COLUMN archived;
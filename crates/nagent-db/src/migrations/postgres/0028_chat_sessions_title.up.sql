-- 0028_chat_sessions_title.up.sql — per-session title stored
-- server-side (plan 1796922474025: the server is the source of
-- truth for chat sessions, so the browser no longer keeps session
-- metadata in localStorage). Empty string = not derived yet; the
-- LLM proxy sets it from the first user message, and the UI can
-- rename via PATCH /v1/chat/session/:sid/title.
--
-- Reversed by 0028_chat_sessions_title.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_sessions ADD COLUMN title TEXT NOT NULL DEFAULT '';

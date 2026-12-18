-- 0035_chat_sessions_worktree.down.sql — revert 0035_chat_sessions_worktree.up.sql.

ALTER TABLE chat_sessions DROP COLUMN worktree;
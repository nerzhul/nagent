-- 0035_chat_sessions_worktree.up.sql — per-chat-session git
-- worktree binding (plan 1797899000000 W1 phase 1): JSON
-- {"dest": <repo clone dir>, "name": <dir name under worktrees/>}
-- when the session has a worktree, NULL otherwise. One worktree per
-- session in v1; the session picks one `dest` at create time and
-- keeps it (re-create after removal).
--
-- Reversed by 0035_chat_sessions_worktree.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_sessions ADD COLUMN worktree TEXT;
-- 0040_chat_sessions_archived.up.sql — session archive flag (consolidated
-- plan §3.2, X1 / backlog P1-6: chat session search/archive).
--
-- Reversed by `0040_chat_sessions_archived.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Archiving is a sidebar grouping, not a deletion: the session row,
-- its messages and its worktree binding all stay intact, and the
-- session remains bindable via `touch_and_verify`. The flag lets the
-- UI move finished sessions into a collapsible "Archived" section and
-- keep the active list short. Manual only in v1 — no automatic
-- archive policy.
--
-- Stored as `INTEGER` 0/1 (the `user_preferences` /
-- `share_location_enabled` shape, migration `0006`): sqlite has no
-- native boolean and the repositories decode with the `!= 0`
-- convention, so both engines agree.

ALTER TABLE chat_sessions
  ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
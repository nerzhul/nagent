-- 0030_tasks_require_green_ci.up.sql — per-task gate flag for the
-- optional `auto_create_draft_pr` path (plan 1797854580000 phase 4,
-- H4 user-CI gate): when set, a task's runs may only auto-create a
-- draft PR when the run's CI is green. Informational on the run in
-- v1; approvals stay human. 0 = off (default, current behavior).
--
-- Reversed by 0030_tasks_require_green_ci.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE tasks ADD COLUMN require_green_ci BOOLEAN NOT NULL DEFAULT false;

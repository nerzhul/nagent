-- 0029_blueprint_runs_worktree.up.sql — remember the per-run git
-- worktree a run executed in, as a path relative to the run's sandbox
-- root (`runs/<run_id>`) (plan 1797854580000 phase 3, H3 run
-- isolation). NULL = the run executed directly in the sandbox root
-- (no git clone attached, or worktree creation failed). Run deletion
-- and pruning read this column to remove the worktree, and the run
-- diff endpoint reads the diff inside it.
--
-- Reversed by 0029_blueprint_runs_worktree.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE blueprint_runs ADD COLUMN worktree TEXT NULL;

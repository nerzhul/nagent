-- 0029_blueprint_runs_worktree.down.sql — revert 0029_blueprint_runs_worktree.up.sql.

ALTER TABLE blueprint_runs DROP COLUMN worktree;

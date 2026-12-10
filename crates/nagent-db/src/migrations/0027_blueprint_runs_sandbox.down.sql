-- 0027_blueprint_runs_sandbox.down.sql — revert 0027_blueprint_runs_sandbox.up.sql.

ALTER TABLE blueprint_runs DROP COLUMN sandbox_id;

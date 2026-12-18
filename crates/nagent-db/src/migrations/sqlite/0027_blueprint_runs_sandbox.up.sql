-- 0027_blueprint_runs_sandbox.up.sql — remember which sandbox a run
-- executed in (plan 1797854580000 phase 1: the run diff endpoint
-- resolves the sandbox from the run row instead of the request).
-- NULL for runs started before this migration or runs with no
-- sandbox attached.
--
-- Reversed by 0027_blueprint_runs_sandbox.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE blueprint_runs ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

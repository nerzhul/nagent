-- 0025_sandboxes.down.sql — revert 0025_sandboxes.up.sql (plan
-- 1796759253278). Columns added by ALTER TABLE are dropped; the
-- `sandboxes` table is dropped (its rows are metadata only — the
-- on-disk directories under `[sandboxes].base_dir` are NOT removed
-- by the migration, only by an explicit DELETE /api/sandboxes/:id).

ALTER TABLE user_preferences DROP COLUMN sandbox_exec;
ALTER TABLE user_preferences DROP COLUMN sandbox_write;
ALTER TABLE tasks DROP COLUMN sandbox_id;
ALTER TABLE chat_sessions DROP COLUMN sandbox_id;

DROP INDEX IF EXISTS sandboxes_user_idx;
DROP TABLE IF EXISTS sandboxes;

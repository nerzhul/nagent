-- 0030_tasks_require_green_ci.down.sql — revert 0030_tasks_require_green_ci.up.sql.

ALTER TABLE tasks DROP COLUMN require_green_ci;

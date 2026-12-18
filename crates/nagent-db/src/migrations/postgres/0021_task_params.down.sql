-- 0021_task_params.down.sql — reverse of 0021_task_params.up.sql
-- (the column and its data are dropped; tasks keep working with
-- empty params).

ALTER TABLE tasks DROP COLUMN params;

-- 0023_scheduler.down.sql — reverse of 0023_scheduler.up.sql.

ALTER TABLE blueprint_runs DROP COLUMN schedule_id;
ALTER TABLE blueprint_runs DROP COLUMN source;

DROP INDEX IF EXISTS pending_approvals_user_status;
DROP TABLE IF EXISTS pending_approvals;

DROP INDEX IF EXISTS schedules_user;
DROP INDEX IF EXISTS schedules_due;
DROP TABLE IF EXISTS schedules;

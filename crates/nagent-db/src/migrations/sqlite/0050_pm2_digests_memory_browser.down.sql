-- 0050_pm2_digests_memory_browser.down.sql — revert
-- 0050_pm2_digests_memory_browser.up.sql.
--
-- Drops the two indexes first, then the columns added by the up
-- migration. `DROP COLUMN` is supported on both engines (sqlite
-- 3.35+, postgres 9.2+); no digest row is deleted — reverting the
-- migration removes the origin / revision bookkeeping only, the
-- memory content stays.

DROP INDEX IF EXISTS project_memories_automatic_digest_idx;
DROP INDEX IF EXISTS project_memories_user_created_idx;

ALTER TABLE project_memories DROP COLUMN origin;
ALTER TABLE project_memories DROP COLUMN updated_at;
ALTER TABLE memories DROP COLUMN updated_at;
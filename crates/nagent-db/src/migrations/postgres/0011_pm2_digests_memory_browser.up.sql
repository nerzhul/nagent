-- 0050_pm2_digests_memory_browser.up.sql — PM2 session digests + X5
-- memory browser groundwork (plan 1797586592010, §4).
--
-- Reversed by `0050_pm2_digests_memory_browser.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Three changes, no new table:
--
-- 1. `project_memories.origin` separates service-generated digests
--    (`automatic`, written by the digest service at compaction /
--    archive / explicit request) from agent- or user-authored rows
--    (`manual`, the default — every pre-existing row migrates as
--    `manual` without a data rewrite). `manual` / `automatic` is
--    validated in Rust, mirroring how `kind` is enforced at the
--    agent layer rather than by a DB CHECK.
--
-- 2. `updated_at` on both memory tables records digest refreshes and
--    browser edits. Reads expose the revision as the raw
--    `COALESCE(updated_at, created_at)` string — an opaque token the
--    API returns verbatim and the edit paths compare against, so two
--    open tabs cannot silently last-write-win over each other.
--
-- 3. Two indexes:
--    * the partial unique index guarantees ONE refreshable automatic
--      digest per `(user, project, source session)` on both engines
--      (the compaction hook upserts against it); manual digests are
--      deliberately outside the index so a curated edit + a fresh
--      automatic row can coexist;
--    * the browser index backs the bounded cross-project list
--      queries; the existing `(user_id, project_key)` index remains
--      the recall index.
--
-- Portability notes (mirrors `0037_project_memories.up.sql`):
--   * `ALTER TABLE … ADD COLUMN … DEFAULT` works on both sqlite and
--     postgres; `TEXT NULL` columns need no backfill.
--   * Partial unique indexes (`CREATE UNIQUE INDEX … WHERE …`) are
--     supported by sqlite (3.8+) and postgres alike.

ALTER TABLE project_memories ADD COLUMN origin TEXT NOT NULL DEFAULT 'manual';
ALTER TABLE project_memories ADD COLUMN updated_at TIMESTAMPTZ NULL;
ALTER TABLE memories ADD COLUMN updated_at TIMESTAMPTZ NULL;

CREATE UNIQUE INDEX project_memories_automatic_digest_idx
    ON project_memories (user_id, project_key, source_session_id)
    WHERE kind = 'digest' AND origin = 'automatic' AND source_session_id IS NOT NULL;

CREATE INDEX project_memories_user_created_idx
    ON project_memories (user_id, created_at DESC);
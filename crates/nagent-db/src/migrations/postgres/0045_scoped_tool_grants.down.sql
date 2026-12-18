-- 0045_scoped_tool_grants.down.sql — revert
-- 0045_scoped_tool_grants.up.sql. Scoped grants (rows with a
-- `task_id`) are dropped: removing the machinery removes them.
-- Permanent grants survive.
--
-- The rebuild table is named `tool_permissions_v1` — the up migration
-- owns the index name `tool_permissions_permanent`, and SQLite keeps
-- tables and indexes in one namespace.

CREATE TABLE tool_permissions_v1 (
    id         TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tool_name  TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, tool_name)
);

INSERT INTO tool_permissions_v1 (id, user_id, tool_name, created_at)
    SELECT id, user_id, tool_name, created_at
    FROM tool_permissions
    WHERE task_id IS NULL;

DROP TABLE tool_permissions;

ALTER TABLE tool_permissions_v1 RENAME TO tool_permissions;

CREATE INDEX IF NOT EXISTS tool_permissions_user
    ON tool_permissions (user_id);

ALTER TABLE pending_approvals DROP COLUMN decided_by;
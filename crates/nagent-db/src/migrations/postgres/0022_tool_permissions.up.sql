-- 0022_tool_permissions.up.sql — per-user permanently-allowed tools
-- (plan 1796470390095).
--
-- Reversed by `0022_tool_permissions.down.sql`; keep the two siblings
-- in sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per (user, tool name). A row means the user clicked
-- "Toujours autoriser" on the tool-approval card and the tool loop
-- skips the confirmation card for that tool on every future
-- session, across server restarts. The row is revoked from the
-- Settings → Tools tab (DELETE /api/tool-permissions/:tool_name).
--
-- `tool_name` is the snake_case agent name validated server-side
-- (`[a-zA-Z0-9_]{1,64}`) before insert; it is not a credential, so
-- AGENTS.md §6 redaction does not apply. UNIQUE(user_id, tool_name)
-- makes the grant idempotent (INSERT ... ON CONFLICT DO NOTHING).

CREATE TABLE IF NOT EXISTS tool_permissions (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tool_name  TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, tool_name)
);

CREATE INDEX IF NOT EXISTS tool_permissions_user
    ON tool_permissions (user_id);

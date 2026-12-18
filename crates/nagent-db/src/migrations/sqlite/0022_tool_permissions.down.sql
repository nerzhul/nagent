-- 0022_tool_permissions.down.sql — undo `0022_tool_permissions.up.sql`.
--
-- Drops the table (the index drops with it). Downgrading loses the
-- per-user permanent tool permissions; session-wide overrides were
-- never stored here (they live in the in-memory PermissionStore).
DROP TABLE IF EXISTS tool_permissions;

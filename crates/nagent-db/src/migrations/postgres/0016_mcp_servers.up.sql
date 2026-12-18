-- 0016_mcp_servers.up.sql — per-user registered MCP servers (plan
-- 1796030114001 phase 2).
--
-- Reversed by `0016_mcp_servers.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per (user, server name). The row carries the endpoint URL
-- and the policy knobs; the bearer token NEVER lands here — it lives
-- in the credentials vault under service `mcp_<name>`, field
-- `access_token` (encrypted at rest, AGENTS.md §6).
--
-- `name` is the slug used in the agent-name prefix `mcp_<name>_…`;
-- the API validates `[a-z0-9][a-z0-9-_]{0,40}` before insert and
-- UNIQUE(user_id, name) is the duplicate protection (409 at the
-- HTTP layer). `tool_allowlist` is a JSON array of MCP tool names
-- stored as TEXT ('[]' = all tools the server exposes).

CREATE TABLE IF NOT EXISTS mcp_servers (
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id         TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    url             TEXT    NOT NULL,
    auth_kind       TEXT    NOT NULL DEFAULT 'none',  -- 'none' | 'bearer'
    enabled         INTEGER NOT NULL DEFAULT 1,
    tool_allowlist  TEXT    NOT NULL DEFAULT '[]',
    created_at      TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at      TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS mcp_servers_user_name
    ON mcp_servers (user_id, name);

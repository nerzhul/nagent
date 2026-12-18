-- 0016_mcp_servers.down.sql — undo `0016_mcp_servers.up.sql`.
--
-- Drops the table (the index drops with it). Downgrading loses the
-- registered MCP server rows; the vault tokens under `mcp_<name>`
-- are untouched (they belong to the credentials subsystem and are
-- removed separately via the credentials routes).
DROP TABLE IF EXISTS mcp_servers;

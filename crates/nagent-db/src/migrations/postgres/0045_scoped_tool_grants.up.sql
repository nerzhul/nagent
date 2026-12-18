-- 0045_scoped_tool_grants.up.sql — HL2 scoped grants + auto-approval
-- audit (P0-1, consolidated plan §2.3).
--
-- A `tool_permissions` row gains two optional columns: `task_id`
-- (the task the grant belongs to, ON DELETE CASCADE — deleting the
-- task revokes its grants) and `arg_pattern` (v1: an exact
-- `key=value` match against one string arg; NULL = any args). A row
-- with `task_id` is a SCOPED grant: it would auto-approve one tool
-- for that task's runs only — never a session (L3) or permanent
-- override. A row without `task_id` is the original permanent
-- per-user grant. The flat UNIQUE(user_id, tool_name) becomes two
-- partial unique indexes (permanent / scoped) via a portable table
-- rebuild.
--
-- Operator decision 2026-12-16: PR creation stays a blueprint output
-- node (`github_create_pr`, human-gated) — no product surface
-- creates scoped grants in v1; the machinery is the audited policy
-- foundation the schedule autonomy levels (l3) and the factory board
-- (HL11) will wire into.
--
-- `pending_approvals.decided_by` records who decided a parked call:
-- NULL = the human session decision (today), `scoped_grant` = the
-- runtime auto-approved it on a scoped grant — the audit trail of an
-- autonomous approval on the existing approvals surface.
--
-- Reversed by 0045_scoped_tool_grants.down.sql; keep the two siblings
-- in sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE tool_permissions_v2 (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tool_name   TEXT NOT NULL,
    task_id     TEXT REFERENCES tasks(id) ON DELETE CASCADE,
    arg_pattern TEXT,
    created_at  TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

INSERT INTO tool_permissions_v2 (id, user_id, tool_name, created_at)
    SELECT id, user_id, tool_name, created_at FROM tool_permissions;

DROP TABLE tool_permissions;

ALTER TABLE tool_permissions_v2 RENAME TO tool_permissions;

CREATE INDEX IF NOT EXISTS tool_permissions_user
    ON tool_permissions (user_id);

CREATE UNIQUE INDEX IF NOT EXISTS tool_permissions_permanent
    ON tool_permissions (user_id, tool_name)
    WHERE task_id IS NULL;

CREATE UNIQUE INDEX IF NOT EXISTS tool_permissions_scoped
    ON tool_permissions (user_id, tool_name, task_id)
    WHERE task_id IS NOT NULL;

ALTER TABLE pending_approvals ADD COLUMN decided_by TEXT;
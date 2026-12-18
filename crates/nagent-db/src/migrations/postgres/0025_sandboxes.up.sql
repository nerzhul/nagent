-- 0025_sandboxes.up.sql — per-user filesystem dev sandboxes
-- (plan 1796759253278): each user can create named sandboxes whose
-- on-disk root lives under the operator-configured
-- `[sandboxes].base_dir` (`<base_dir>/<user_id>/<sandbox_id>`). A
-- sandbox can be attached to a chat session (`chat_sessions.sandbox_id`)
-- or to a task (`tasks.sandbox_id`); the LLM proxy / task-run path
-- resolves the id with an ownership check and confines the `local_*`
-- tools to that root for the request/run.
--
-- Reversed by 0025_sandboxes.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- The row stores only id/name/root — never file contents (AGENTS.md
-- §6). `root` is re-canonicalised and re-checked against the canonical
-- `base_dir` on every use and before deletion, so a symlink swap of
-- the directory is refused.

CREATE TABLE IF NOT EXISTS sandboxes (
    id              TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    root       TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS sandboxes_user_idx
    ON sandboxes(user_id, created_at);

-- Active sandbox of a chat session (plan 1796759253278 §1
-- "Selector scope"). NULL = no sandbox; ON DELETE SET NULL so
-- deleting a sandbox detaches it instead of failing.
ALTER TABLE chat_sessions ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

-- Sandbox attached to a task; resolved at run time (precedence:
-- task sandbox > chat-session sandbox > none).
ALTER TABLE tasks ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

-- Per-user capability knobs, consulted only when the operator has
-- NOT locked them in `[sandboxes].write_enabled` / `exec_enabled`
-- (global lock wins when set). NULL = user has no opinion.
ALTER TABLE user_preferences ADD COLUMN sandbox_write INTEGER NULL;
ALTER TABLE user_preferences ADD COLUMN sandbox_exec INTEGER NULL;

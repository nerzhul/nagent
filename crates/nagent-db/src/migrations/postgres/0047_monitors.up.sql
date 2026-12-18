-- 0047_monitors.up.sql — polling monitors (plan 1797490828000, P1-4
-- consolidated §2.6 item 2).
--
-- Reversed by 0047_monitors.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the <version>_<name>.up.sql /
-- <version>_<name>.down.sql filename convention).
--
-- A monitor is the change-based sibling of a `schedules` row: instead
-- of a cron `next_run_at`, it carries a persisted `cursor` and a fixed
-- `interval_secs`. The `monitors::supervisor` ticks, and for each due
-- enabled monitor polls a GitHub endpoint through the existing
-- `GithubClient` (L1/L2 cache + ETag revalidation — a 304 does not
-- consume the GitHub primary rate limit) and launches the bound task's
-- headless run (`blueprint_runs.source = 'poll'`) when the cursor
-- advances. First check seeds the cursor without triggering, so a
-- freshly bound monitor never fires a run storm over existing items.
--
-- Same shape as `schedules`: a monitor binds ONE task (never a bare
-- blueprint); deleting a task cascades to its monitors.

CREATE TABLE IF NOT EXISTS monitors (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    kind            TEXT NOT NULL,
    repo            TEXT NOT NULL,
    interval_secs   INTEGER NOT NULL,
    cursor          TEXT NOT NULL DEFAULT '{}',
    enabled         INTEGER NOT NULL DEFAULT 1,
    task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    next_check_at   TEXT NOT NULL,
    last_checked_at TEXT,
    last_run_id     TEXT REFERENCES blueprint_runs(id) ON DELETE SET NULL,
    created_at      TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at      TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS monitors_due
    ON monitors (enabled, next_check_at);

CREATE INDEX IF NOT EXISTS monitors_user
    ON monitors (user_id);
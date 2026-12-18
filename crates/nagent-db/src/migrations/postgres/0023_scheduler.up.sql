-- 0023_scheduler.up.sql — per-user task schedules + headless-run
-- approvals (plan 1796658886857 Axis 3, P0-3 scheduler core).
--
-- Reversed by 0023_scheduler.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- A schedule binds ONE cron expression to ONE task
-- (`UNIQUE(user_id, task_id)`) — never to a bare blueprint: the task
-- carries the stored `params` the run merges into the graph, so a
-- scheduled run executes exactly what the task's "Run" button runs.
-- Deleting a task cascades to its schedule; deleting a blueprint
-- cascades tasks → schedules (migration 0020).
--
-- `next_run_at` is precomputed by the server (UTC, `YYYY-MM-DD
-- HH:MM:SS` so lexicographic comparison matches sqlite's
-- CURRENT_TIMESTAMP format) and is the supervisor's due-cursor: the
-- boot supervisor ticks and picks `enabled AND next_run_at <= now`.
-- There is deliberately NO catch-up: a missed run (server down) is
-- skipped and `next_run_at` is advanced to the next future occurrence.
--
-- `autonomy` is the L0-L3 level of the schedule (`l0`..`l3`, default
-- `l2`); write tools are never eligible for `l3` (see the HTTP layer).
-- `report` is the run's report channel (`chat_session` | `none`).
--
-- `pending_approvals` parks a headless tool call that needs human
-- consent: `args_summary` is capped + redacted before insert and never
-- carries a credential (AGENTS.md §6).
--
-- `blueprint_runs` gains `source` (`manual` | `schedule` | `webhook`)
-- and `schedule_id` so the Runs view can filter headless runs and link
-- them back to their schedule. `schedule_id` is SET NULL when the
-- schedule is deleted (the run history outlives the schedule).

CREATE TABLE IF NOT EXISTS schedules (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    cron         TEXT NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1,
    autonomy     TEXT NOT NULL DEFAULT 'l2',
    report       TEXT NOT NULL DEFAULT 'chat_session',
    next_run_at  TEXT NOT NULL,
    last_run_at  TEXT,
    last_run_id  TEXT REFERENCES blueprint_runs(id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at   TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, task_id)
);

CREATE INDEX IF NOT EXISTS schedules_due
    ON schedules (enabled, next_run_at);

CREATE INDEX IF NOT EXISTS schedules_user
    ON schedules (user_id);

CREATE TABLE IF NOT EXISTS pending_approvals (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    run_id       TEXT NOT NULL REFERENCES blueprint_runs(id) ON DELETE CASCADE,
    tool_name    TEXT NOT NULL,
    args_summary TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'pending',
    decided_at   TEXT,
    created_at   TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

CREATE INDEX IF NOT EXISTS pending_approvals_user_status
    ON pending_approvals (user_id, status);

ALTER TABLE blueprint_runs ADD COLUMN source TEXT NOT NULL DEFAULT 'manual';
ALTER TABLE blueprint_runs ADD COLUMN schedule_id TEXT REFERENCES schedules(id) ON DELETE SET NULL;

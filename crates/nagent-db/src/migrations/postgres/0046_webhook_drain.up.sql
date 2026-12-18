-- 0046_webhook_drain.up.sql — webhook→runs drain + event bindings
-- (plan 1797490828000, P1-4 consolidated §2.6 item 1).
--
-- Reversed by 0046_webhook_drain.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the <version>_<name>.up.sql /
-- <version>_<name>.down.sql filename convention).
--
-- The receiver (migration 0024) was enqueue-only: a verified delivery
-- became one `pending` `webhook_events` row and nothing else happened.
-- This migration turns those rows into a real queue drained by the
-- `webhooks::drain` supervisor into headless runs
-- (`blueprint_runs.source = 'webhook'`, migration 0023):
--
--   * `webhook_events.event_summary` — a bounded, whitelisted JSON
--     excerpt of the *structured* event facts (action, PR/issue number,
--     head sha, sender login, …). The raw payload, the signature and
--     any free text (bodies, commit messages, comment contents) are
--     NEVER stored (AGENTS.md §6): the excerpt only carries the keys a
--     run needs; the blueprint re-fetches authoritative content through
--     its own API tool nodes. NULL = no excerpt (events predating the
--     migration, or events outside the whitelist).
--   * `webhook_events.run_id` — the run the drain launched for this
--     event; `ON DELETE SET NULL` so the event row outlives the run.
--   * `blueprint_runs.webhook_event_id` — the reverse link (the run's
--     trigger); `ON DELETE SET NULL`. The `input.webhook_event` node
--     and the run view read the excerpt through this link.
--   * `webhook_bindings` — one row per `(user, source, repo, event)`:
--     the task a matching delivery launches. Same shape as `schedules`
--     (a binding names a TASK, never a bare blueprint, so the task's
--     stored `params` are part of the run). `repo` is `owner/repo` or
--     the `*` wildcard (any repo attributed to the user); `event` is an
--     event name or `*`. Deleting a task cascades to its bindings.

ALTER TABLE webhook_events ADD COLUMN event_summary TEXT;
ALTER TABLE webhook_events ADD COLUMN run_id TEXT REFERENCES blueprint_runs(id) ON DELETE SET NULL;
ALTER TABLE blueprint_runs ADD COLUMN webhook_event_id TEXT REFERENCES webhook_events(id) ON DELETE SET NULL;

CREATE TABLE IF NOT EXISTS webhook_bindings (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source     TEXT NOT NULL DEFAULT 'github',
    repo       TEXT NOT NULL,
    event      TEXT NOT NULL,
    task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, source, repo, event)
);

CREATE INDEX IF NOT EXISTS webhook_bindings_user
    ON webhook_bindings (user_id);

CREATE INDEX IF NOT EXISTS webhook_bindings_match
    ON webhook_bindings (user_id, source, repo, event, enabled);
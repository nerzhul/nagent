-- 0024_webhooks.up.sql — inbound webhook deliveries (plan 1796658886857
-- Axis 3 §3.4 item 1, P1-3): POST /api/webhooks/:source (GitHub first).
--
-- Reversed by 0024_webhooks.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per accepted delivery. `UNIQUE (source, delivery_id)` is the
-- dedupe key: the provider replays the same delivery id on retries
-- (GitHub: `X-GitHub-Delivery`), so the insert is insert-if-absent and
-- a duplicate answers 202 {"status":"duplicate"} without re-processing.
--
-- The row NEVER stores the raw payload, the signature, or any secret
-- (AGENTS.md §6): only `payload_sha256` (integrity), the event name,
-- the repo full name, and the resolved owner once the repo maps to a
-- configured user. `status` starts 'pending' — enqueue-only v1: the row
-- IS the queue; a later worker drains pending rows into headless runs
-- with `blueprint_runs.source = 'webhook'` (already supported since
-- migration 0023).

CREATE TABLE IF NOT EXISTS webhook_events (
    id              TEXT NOT NULL PRIMARY KEY,
    source         TEXT NOT NULL,
    delivery_id    TEXT NOT NULL,
    event          TEXT,
    repo           TEXT,
    payload_sha256 TEXT NOT NULL,
    user_id        TEXT REFERENCES users(id) ON DELETE SET NULL,
    status         TEXT NOT NULL DEFAULT 'pending',
    received_at    TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    processed_at   TEXT,
    error          TEXT,
    UNIQUE (source, delivery_id)
);

CREATE INDEX IF NOT EXISTS webhook_events_status
    ON webhook_events (status, received_at);

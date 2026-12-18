-- 0031_run_events.up.sql — persisted per-run event log + artifacts
-- (plan 1797854400000, H6 async headless run API). Runs used to be
-- SSE-only: headless callers (scheduler, webhooks, external agents)
-- dropped the event channel and only kept the run row. `run_events`
-- stores each RunEvent as JSON with a per-run monotonic `seq` so a
-- caller can poll `GET /api/runs/:id/events?after=<seq>`;
-- `run_artifacts` stores named run outputs (`result.json`,
-- `error.txt`, later the diff patch). Both carry `user_id` so every
-- read is for_user-scoped. Event bodies inherit the existing caps
-- (NodeOutput is already truncated to max_node_output_bytes and
-- approval previews are capped + redacted) and never contain a
-- credential (AGENTS.md §6). Rows are deleted with their run row
-- (run deletion + pruning cascade).
--
-- Reversed by 0031_run_events.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE IF NOT EXISTS run_events (
    id              TEXT    NOT NULL PRIMARY KEY,
    run_id  TEXT    NOT NULL,
    user_id TEXT    NOT NULL,
    seq     INTEGER NOT NULL,
    ts      TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    event   TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS run_events_run_seq_idx
    ON run_events(run_id, seq);

CREATE INDEX IF NOT EXISTS run_events_user_idx
    ON run_events(user_id);

CREATE TABLE IF NOT EXISTS run_artifacts (
    id              TEXT    NOT NULL PRIMARY KEY,
    run_id       TEXT    NOT NULL,
    user_id      TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    kind         TEXT    NOT NULL,
    content_type TEXT    NOT NULL,
    size         INTEGER NOT NULL,
    body         TEXT    NOT NULL,
    created_at   TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

CREATE INDEX IF NOT EXISTS run_artifacts_run_idx
    ON run_artifacts(run_id);

CREATE INDEX IF NOT EXISTS run_artifacts_user_idx
    ON run_artifacts(user_id);

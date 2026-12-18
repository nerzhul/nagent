-- 0020_blueprints.up.sql — per-user blueprint pipelines + tasks +
-- run history (plan 1796228370881).
--
-- Reversed by 0020_blueprints.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the <version>_<name>.up.sql /
-- <version>_<name>.down.sql filename convention).
--
-- `blueprints.graph` is user-authored JSON ({version, nodes[], edges[]})
-- stored plaintext like saved_prompts.prompt was: blueprints are
-- instructions, not credentials. The whole table sits behind the usual
-- `for_user` scoped view so a handler can only touch its own user's
-- rows.
--
-- `tasks` references one blueprint per row; the blueprint's input.text
-- nodes are the parameters the user fills when running the task.
-- ON DELETE CASCADE: deleting a blueprint deletes its tasks and runs.
--
-- `blueprint_runs.result` holds the capped per-node outputs of one run
-- (can contain PR/story content, so it is never logged — AGENTS.md §6;
-- only the owner reads it back through the API).

CREATE TABLE IF NOT EXISTS blueprints (
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    graph       TEXT    NOT NULL,
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at  TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS blueprints_user_position
    ON blueprints (user_id, position);

CREATE TABLE IF NOT EXISTS tasks (
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    position     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at   TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS tasks_user_position
    ON tasks (user_id, position);

CREATE TABLE IF NOT EXISTS blueprint_runs (
    id              TEXT    NOT NULL PRIMARY KEY,
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status       TEXT    NOT NULL,
    inputs       TEXT    NOT NULL DEFAULT '{}',
    result       TEXT,
    error        TEXT,
    started_at   TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    finished_at  TEXT
);

CREATE INDEX IF NOT EXISTS blueprint_runs_blueprint
    ON blueprint_runs (blueprint_id, started_at DESC);

-- The saved-prompts system (plan 1795894436142) is replaced by
-- blueprints + tasks in the same migration: tasks reference
-- blueprints, so `saved_prompts` and its /api/prompts surface are
-- dropped outright (user decision 2026-12-02).
DROP INDEX IF EXISTS saved_prompts_user_position;
DROP TABLE IF EXISTS saved_prompts;

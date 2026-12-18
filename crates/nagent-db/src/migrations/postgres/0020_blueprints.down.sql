-- 0020_blueprints.down.sql — reverse of 0020_blueprints.up.sql:
-- drop the new tables and recreate the 0014 saved_prompts shape
-- (data is not restored, only the table).

DROP INDEX IF EXISTS blueprint_runs_blueprint;
DROP TABLE IF EXISTS blueprint_runs;
DROP INDEX IF EXISTS tasks_user_position;
DROP TABLE IF EXISTS tasks;
DROP INDEX IF EXISTS blueprints_user_position;
DROP TABLE IF EXISTS blueprints;

CREATE TABLE IF NOT EXISTS saved_prompts (
    id          TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    prompt      TEXT    NOT NULL,
    variables   TEXT    NOT NULL DEFAULT '[]',
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at  TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS saved_prompts_user_position
    ON saved_prompts (user_id, position);

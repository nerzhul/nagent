-- 0014_saved_prompts.up.sql — per-user named saved prompts ("recurring
-- tasks" tab, plan 1795894436142).
--
-- Reversed by `0014_saved_prompts.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per saved prompt. Prompts are user-authored chat starters,
-- NOT secrets (unlike the credentials vault), so `prompt` stays
-- plaintext like `chat_messages.content` — the whole table sits behind
-- the usual `for_user` scoped view so a handler can only ever touch
-- its own user's rows.
--
-- `name` is the slash-command handle (`/name` in the chat composer).
-- The UNIQUE(user_id, name) index is the duplicate protection: the
-- API validates the slug `[a-z0-9][a-z0-9-_]{0,40}` before insert, so
-- names are lowercase by construction and the uniqueness check is
-- exact-match — no COLLATE NOCASE needed, which keeps the statement
-- portable across sqlite and postgres. A duplicate name maps to a
-- 409 at the HTTP layer.
--
-- `variables` is a JSON array of placeholder names (stored as TEXT,
-- parsed by the caller); `{name}` occurrences in `prompt` are
-- substituted client-side at launch time.
--
-- `position` keeps a stable manual ordering for the tasks-tab list
-- (drag-free v1: append on create, re-number on delete).

CREATE TABLE IF NOT EXISTS saved_prompts (
    id              TEXT    NOT NULL PRIMARY KEY,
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

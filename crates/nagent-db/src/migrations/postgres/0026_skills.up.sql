-- 0026_skills.up.sql — per-user LLM skills (plan 1796053196518 phase 1):
-- named bundles of markdown instructions the user owns. `name` is the
-- slug the `load_skill` agent uses as its handle; `description` is the
-- one-liner shown in the injected per-user skills block; `body` is the
-- markdown the model loads on demand. Plaintext like `mcp_servers` —
-- skills are user-authored instructions, not credentials (AGENTS.md
-- §6), and every error / audit path carries the name only, never the
-- body.
--
-- Reversed by 0026_skills.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE IF NOT EXISTS skills (
    id UUID    NOT NULL PRIMARY KEY,
    user_id UUID    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    body        TEXT    NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    position    INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ    NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ    NOT NULL DEFAULT NOW(),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS skills_user_idx
    ON skills(user_id, position, created_at);

-- 0048_specs.up.sql — the spec-first loop (plan 1797495944528, HL6 /
-- P1-6 consolidated §2.7).
--
-- Reversed by 0048_specs.down.sql; keep the two siblings in sync (sqlx
-- pairs them via the <version>_<name>.up.sql / <version>_<name>.down.sql
-- filename convention).
--
-- One row per spec document. The DOCUMENT itself (the `## Spec` /
-- `## Plan` / `## Tasks` sections) lives only in the chat session's
-- worktree at `.nagent/specs/<id>.md` — versioned with the repo, which
-- is the store of record for content. This row carries the lifecycle
-- and nothing else:
--
--   * `stage` — the human-gated state machine
--     `spec_draft → spec_review → plan_draft → plan_review →
--     tasks_draft → tasks_review → tasked`, with a reject from any
--     `*_review` back to the matching `*_draft`. The gates are DB
--     transitions on purpose: in Apply mode the model can write any
--     worktree file, so a stage stored in the document could be
--     self-approved. The `decide` route is reachable only from an
--     authenticated human session.
--   * `session_id` / `sandbox_id` — the worktree the document lives
--     in; `SET NULL` so the row + gate audit outlive the worktree
--     (session delete removes it — the document endpoint then answers
--     409 honestly).
--   * `intake` — the bounded original ask (16 KiB enforced
--     server-side), kept so the row stays self-describing after the
--     chat session is gone.
--   * `spec_path` — `.nagent/specs/<id>.md`, worktree-relative; the
--     server builds it, the model never supplies a path.

CREATE TABLE IF NOT EXISTS specs (
    id              TEXT NOT NULL PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id  TEXT REFERENCES chat_sessions(id) ON DELETE SET NULL,
    sandbox_id  TEXT REFERENCES sandboxes(id) ON DELETE SET NULL,
    title       TEXT NOT NULL,
    intake      TEXT NOT NULL,
    stage       TEXT NOT NULL DEFAULT 'spec_draft',
    spec_path   TEXT NOT NULL,
    created_at  TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at  TEXT NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

CREATE INDEX IF NOT EXISTS specs_user
    ON specs (user_id, updated_at);

CREATE INDEX IF NOT EXISTS specs_session
    ON specs (session_id);
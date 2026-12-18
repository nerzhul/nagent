-- 0005_session_tokens.down.sql — security plan #7 rollback.
--
-- Reverts the `sessions` table to the plaintext-UUID id schema
-- that 0001_init.up.sql ships. This migration is here for the
-- sqlx `down` symmetry only — running it in production would
-- invalidate every active session a second time (all the
-- opaque-token cookies in flight would no longer resolve).
DROP TABLE IF EXISTS sessions;

CREATE TABLE sessions (
    id              UUID PRIMARY KEY,
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token      TEXT NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at      TIMESTAMPTZ NOT NULL,
    last_seen_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ip              TEXT,
    user_agent      TEXT
);

CREATE INDEX sessions_user_id_idx ON sessions(user_id);
CREATE INDEX sessions_expires_at_idx ON sessions(expires_at);

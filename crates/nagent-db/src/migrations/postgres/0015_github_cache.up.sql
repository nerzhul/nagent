-- 0015_github_cache.up.sql — persistent L2 cache for the GitHub
-- REST client (plan 1795894436141 residual §1).
--
-- Reversed by `0015_github_cache.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per `(user_id, account, tool, args_hash)` — the second
-- tier of the two-tier GitHub response cache. L1 stays the
-- in-process map (TTL `cache_ttl_secs`); this table survives
-- restarts (TTL `cache_persist_ttl_secs`, `0` disables L2).
--
-- `payload` is the already-projected, LLM-shaped response — never a
-- raw upstream body and never a credential (AGENTS.md §6: the PAT
-- only travels in the Authorization header, so it cannot leak into
-- this table). `etag` is the upstream `ETag` of the raw response,
-- kept so a restarted process can revalidate with `If-None-Match`
-- (a 304 refreshes `fetched_at`/`expires_at` without consuming
-- rate-limit quota). `args_hash` is the SHA-256 hex of the
-- canonical args JSON — the full args stay out of the key so the
-- PK stays narrow.
--
-- Portability notes (mirror 0002_credentials / 0014_saved_prompts):
--   * UUID columns are native `UUID` on postgres and `TEXT` on
--   sqlite.
--   * Timestamps are `TIMESTAMPTZ` on postgres (RFC 3339 TEXT on
--   sqlite), written by the Rust code (no DB-side default needed —
--   every row is written by the cache put path, never by a bare
--   INSERT).
--   * The UPSERT uses `ON CONFLICT … DO UPDATE SET col = excluded.col`,
--     supported by both sqlite (bundled 3.24+) and postgres.

CREATE TABLE IF NOT EXISTS github_cache (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account     TEXT NOT NULL,
    tool        TEXT NOT NULL,
    args_hash   TEXT NOT NULL,
    payload     TEXT NOT NULL,
    etag        TEXT,
    fetched_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (user_id, account, tool, args_hash)
);

CREATE INDEX IF NOT EXISTS github_cache_expires
    ON github_cache (expires_at);

-- 0013_email_allowed_from.up.sql — per-user `from:` allow-list for
-- the email SMTP probe (plan 1791566269874, §6).
--
-- Reversed by `0013_email_allowed_from.down.sql`; keep the two
-- siblings in sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- One row per `(user, from_address)` the SMTP probe accepted on
-- `MAIL FROM:<addr>`. The probe runs at save time and on operator
-- request (a 7-day re-probe cap is enforced in Rust so a server
-- policy change propagates without an operator-driven sweep).
--
-- Column shape (postgres types; sqlite mirrors with TEXT UUID +
-- RFC 3339 TEXT timestamp):
--   user_id    UUID NOT NULL → users.id (CASCADE delete)
--   from_addr  TEXT NOT NULL — verified envelope sender
--   probed_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
--
-- The `from_addr` is the SMTP probe verdict, not the LLM's
-- argument: the `email_send` agent always reads the saved
-- `from_address` from the per-user vault and rejects any value
-- the LLM tries to inject. The SMTP probe is the only path that
-- writes to this table.
--
-- Portability notes (mirrors `0002_credentials.up.sql`):
--   * UUID columns are native `UUID` on postgres and `TEXT` on
--   sqlite; the repositories bind/decode `Uuid` directly on
--   postgres and convert via the `uuid` crate on sqlite.
--   * `probed_at` is `TIMESTAMPTZ` (default `NOW()`) on postgres
--   and RFC 3339 `TEXT` on sqlite.

CREATE TABLE email_allowed_from (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    from_addr  TEXT NOT NULL,
    probed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, from_addr)
);

CREATE INDEX email_allowed_from_user_idx
    ON email_allowed_from (user_id);

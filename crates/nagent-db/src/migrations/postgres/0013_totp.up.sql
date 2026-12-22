-- 0013_totp.up.sql — opt-in RFC 6238 second factor for local password login.
--
-- The secret is stored only as AES-256-GCM nonce/ciphertext. Recovery
-- codes are stored only as SHA-256 hashes and consumed atomically.
-- last_counter prevents acceptance of the same TOTP time step twice.

CREATE TABLE IF NOT EXISTS user_totp (
    user_id           UUID NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    secret_nonce      BYTEA NOT NULL,
    secret_ciphertext BYTEA NOT NULL,
    enabled           BOOLEAN NOT NULL DEFAULT FALSE,
    last_counter      BIGINT,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    confirmed_at      TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS totp_recovery_codes (
    id         UUID NOT NULL PRIMARY KEY,
    user_id    UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash  BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    used_at    TIMESTAMPTZ,
    UNIQUE (user_id, code_hash)
);

CREATE INDEX IF NOT EXISTS totp_recovery_codes_user_unused
    ON totp_recovery_codes (user_id, used_at);

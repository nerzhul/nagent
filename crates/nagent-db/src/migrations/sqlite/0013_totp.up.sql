-- 0013_totp.up.sql — opt-in RFC 6238 second factor for local password login.
--
-- The secret is stored only as AES-256-GCM nonce/ciphertext. Recovery
-- codes are stored only as SHA-256 hashes and consumed atomically.
-- last_counter prevents acceptance of the same TOTP time step twice.

CREATE TABLE IF NOT EXISTS user_totp (
    user_id           TEXT NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    secret_nonce      BLOB NOT NULL,
    secret_ciphertext BLOB NOT NULL,
    enabled           INTEGER NOT NULL DEFAULT 0,
    last_counter      INTEGER,
    created_at        TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at        TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    confirmed_at      TEXT
);

CREATE TABLE IF NOT EXISTS totp_recovery_codes (
    id         TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash  BLOB NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    used_at    TEXT,
    UNIQUE (user_id, code_hash)
);

CREATE INDEX IF NOT EXISTS totp_recovery_codes_user_unused
    ON totp_recovery_codes (user_id, used_at);

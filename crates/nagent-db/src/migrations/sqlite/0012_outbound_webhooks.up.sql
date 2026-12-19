-- 0012_outbound_webhooks.up.sql — per-user outbound webhook targets (X13).
--
-- Reversed by 0012_outbound_webhooks.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the <version>_<name>.up.sql /
-- <version>_<name>.down.sql filename convention).
--
-- One row per operator-configured delivery target: when a run finishes
-- (or another dispatched event fires), the outbound dispatcher fans the
-- event out to the caller's ENABLED rows whose `events` array matches.
-- Delivery is fire-and-forget through the shared egress client (SSRF
-- pre-flight + host allowlist + circuit breaker); failures are audited,
-- never surfaced to the run.
--
-- `hmac_secret` holds the AES-256-GCM sealed secret
-- (`{"nonce":"<hex>","ciphertext":"<hex>"}`, sealed with the
-- `[auth.credentials].key` vault key) — NULL = no signature. The
-- plaintext secret is never stored, never logged and never returned by
-- an API (AGENTS.md §6); the delivery path decrypts it in memory only.
--
-- `events` is a JSON array of event names (`["run.finished"]` by
-- default); `"*"` matches every event.

CREATE TABLE IF NOT EXISTS outbound_webhooks (
    id          TEXT NOT NULL PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    url         TEXT NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    hmac_secret TEXT,
    events      TEXT NOT NULL DEFAULT '["run.finished"]',
    created_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS outbound_webhooks_user
    ON outbound_webhooks (user_id, enabled);
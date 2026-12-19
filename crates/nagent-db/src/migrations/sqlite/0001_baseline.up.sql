-- Baseline schema: the full schema as of the pre-squash migration 0040
-- (chat_sessions_archived), produced by squashing migrations 0001-0040
-- into a single baseline file (plan 1797500000001, C1). Migrations after
-- the squash point follow as incremental files (0002-0011).
--
-- Existing deployments are reconciled by the baseline compatibility shim
-- in crates/nagent-db/src/migrate.rs before the migrator runs.

-- ==== source: 0001_init.up.sql ====
-- 0001_init.up.sql — single-file auth schema for PR1.
--
-- Reversed by `0001_init.down.sql`; keep the two siblings in sync
-- (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention — see
-- `sqlx-core/src/migrate/migration_type.rs`).
--
-- All tables live in one migration because the schema is small and
-- the tables are tightly coupled (sessions + passkeys reference
-- users; pending OIDC states reference nothing but are part of the
-- auth subsystem as a whole). Future PRs that need to evolve the
-- schema land in their own timestamped files (`0002_*.up.sql`,
-- `0003_*.up.sql`, …).
--
-- Portability notes:
--
-- * `TEXT PRIMARY KEY` for UUID columns works on both sqlite
--   (stored as TEXT) and postgres (stored as TEXT, not the native
--   `uuid` type). The Rust side converts via the `uuid` crate.
-- * `BLOB` for binary columns (password_hash, credential_id,
--   public_key, aaguid) becomes `bytea` on postgres and stays
--   `BLOB` on sqlite — sqlx maps the two transparently.
-- * `CURRENT_TIMESTAMP` is the default for every timestamp column.
--   Both engines return a string in the same RFC 3339-like form
--   so the Rust parser (`parse_rfc3339`) does not have to branch
--   on the engine.
-- * `BIGINT` for the passkey counter (rather than `INTEGER` /
--   `u32`) so the schema accepts the full range webauthn-rs uses
--   when wrapping a real hardware counter.

-- ---------------------------------------------------------------------------
-- users: identity + per-user metadata. The `provider` string drives the
-- login surface (local / oidc:<issuer> / passkey) and PR2 RBAC scoping.
-- `password_hash` is the argon2id encoded hash for the local backend
-- and NULL for OIDC-only / passkey-only users.
-- ---------------------------------------------------------------------------
CREATE TABLE users (
    id              TEXT PRIMARY KEY,
    email           TEXT NOT NULL UNIQUE,
    display_name    TEXT NOT NULL,
    provider        TEXT NOT NULL,
    password_hash   BLOB,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    disabled_at     TEXT
);

CREATE INDEX users_provider_idx ON users(provider);

-- ---------------------------------------------------------------------------
-- passkeys: WebAuthn credentials. One row per registered authenticator.
-- `credential_id` is the raw 16+ bytes the authenticator emits;
-- `public_key` is the serialised webauthn-rs `Passkey` JSON (which
-- carries the COSE key + attestation metadata + extensions so we
-- can reconstruct the `Passkey` on login without poking at the
-- crate's private fields). `counter` is the monotonic
-- authenticator counter — a cloned authenticator would replay an
-- old counter and fail the `webauthn-rs` signature check.
-- ---------------------------------------------------------------------------
CREATE TABLE passkeys (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    credential_id   BLOB NOT NULL UNIQUE,
    public_key      BLOB NOT NULL,
    counter         BIGINT NOT NULL DEFAULT 0,
    transports      TEXT NOT NULL DEFAULT '',
    aaguid          BLOB,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_used_at    TEXT
);

CREATE INDEX passkeys_user_id_idx ON passkeys(user_id);

-- ---------------------------------------------------------------------------
-- sessions: durable session table. `expires_at` is computed at login as
-- `now() + auth.session_ttl_days` and is NEVER extended on activity
-- (see plan D6a — NIST SP 800-63B absolute session timeout).
-- `last_seen_at` is debug-only. `csrf_token` is a 32-byte random hex
-- string minted once at session creation; the middleware compares it
-- against the `x-csrf-token` header on state-changing requests.
-- ---------------------------------------------------------------------------
CREATE TABLE sessions (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token      TEXT NOT NULL,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at      TEXT NOT NULL,
    last_seen_at    TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    ip              TEXT,
    user_agent      TEXT
);

CREATE INDEX sessions_user_id_idx ON sessions(user_id);
CREATE INDEX sessions_expires_at_idx ON sessions(expires_at);

-- ---------------------------------------------------------------------------
-- auth_events: append-only audit trail. `user_id` is NULL on failed
-- login attempts where we never matched a user row. `id` is a UUIDv4
-- generated in Rust via the `uuid` crate (matching every other table
-- in this schema) — both engines just store it as TEXT, and the
-- PRIMARY KEY constraint enforces uniqueness across processes. The
-- Rust code binds a fresh `Uuid::new_v4()` on every `record_event`
-- call (see `db_sqlite.rs` / `db_postgres.rs`).
-- ---------------------------------------------------------------------------
CREATE TABLE auth_events (
    id              TEXT PRIMARY KEY,
    user_id         TEXT,
    kind            TEXT NOT NULL,
    provider        TEXT NOT NULL,
    ip              TEXT,
    user_agent      TEXT,
    occurred_at     TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX auth_events_user_id_idx ON auth_events(user_id);
CREATE INDEX auth_events_occurred_at_idx ON auth_events(occurred_at);

-- ---------------------------------------------------------------------------
-- pending_oidc_states: OIDC `state` parameter persistence. Each row
-- represents an in-flight OIDC login: the `state` parameter
-- returned to the IdP, the PKCE verifier we generated at the
-- start, and the nonce we attached to the id_token request. The
-- callback reads the row, deletes it (one-shot), and exchanges
-- the authorisation code. Rows auto-expire after 5 minutes
-- (PENDING_TTL_SECS in oidc.rs); the application prunes them
-- lazily on lookup.
-- ---------------------------------------------------------------------------
CREATE TABLE pending_oidc_states (
    state           TEXT PRIMARY KEY,
    pkce_verifier   TEXT NOT NULL,
    nonce           TEXT NOT NULL,
    expires_at      TEXT NOT NULL
);

CREATE INDEX pending_oidc_states_expires_at_idx ON pending_oidc_states(expires_at);

-- ==== source: 0002_credentials.up.sql ====
-- 0002_credentials.up.sql — per-user credentials vault + audit column.
--
-- Reversed by `0002_credentials.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- This migration extends the auth schema with the per-user
-- credentials framework: one row per (user, service, field) holds
-- the AES-256-GCM nonce and ciphertext for a single plaintext
-- field. The encryption key itself is server-side and never
-- persisted in this table; see `[auth.credentials].key` and
-- `crates/stt-server/src/credentials/key.rs`.
--
-- Also adds `auth_events.target_service` so audit log lines can be
-- correlated with the integration that triggered them. Backfilled
-- as NULL on rows that pre-date the per-user credentials framework.

ALTER TABLE auth_events ADD COLUMN target_service TEXT;

CREATE TABLE user_credentials (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    service_id      TEXT NOT NULL,
    field_key       TEXT NOT NULL,
    nonce           BLOB NOT NULL,
    ciphertext      BLOB NOT NULL,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, service_id, field_key)
);

CREATE INDEX user_credentials_user_service_idx
    ON user_credentials(user_id, service_id);

-- ==== source: 0003_uploaded_documents.up.sql ====
-- 0003_uploaded_documents.up.sql — Discussion-mode document uploads.
--
-- Reversed by `0003_uploaded_documents.down.sql`; keep the two
-- siblings in sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- One row per upload. The server stores the original bytes at
-- `<documents.cache_dir>/<shard>/<shard>/<uuid>.<ext>` and reads
-- them back when the `read_document` tool runs. `extracted_chars`
-- is the number of characters parsed at upload time (used to
-- report progress + to size the agent's truncation marker); for
-- PDFs `page_count` is the lopdf page count. `expires_at` is an
-- optional operator-set override; the periodic sweep honours it
-- alongside `created_at + default_ttl_days`.
--
-- `session_id` is the UUID from the `X-Chat-Session-Id` header sent
-- by the browser on every `/v1/*` request; the server never sees
-- the user's session cookie here, so the documents table is
-- decoupled from `sessions` and does not require a join to query.
-- `user_id` is set when `auth.enabled` is true (best-effort); it
-- stays NULL in the single-user trust boundary so the table keeps
-- working without the auth subsystem.

CREATE TABLE IF NOT EXISTS uploaded_documents (
    id              TEXT PRIMARY KEY,
    session_id      TEXT NOT NULL,
    user_id         TEXT,
    original_name   TEXT NOT NULL,
    mime            TEXT NOT NULL,
    size_bytes      INTEGER NOT NULL,
    extracted_chars INTEGER NOT NULL DEFAULT 0,
    page_count      INTEGER,
    disk_path       TEXT NOT NULL,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at      TEXT
);

CREATE INDEX IF NOT EXISTS uploaded_documents_session_idx
    ON uploaded_documents(session_id, created_at DESC);

CREATE INDEX IF NOT EXISTS uploaded_documents_created_at_idx
    ON uploaded_documents(created_at);
-- ==== source: 0004_chat_sessions.up.sql ====
-- 0004_chat_sessions.up.sql — server-bound chat session ids.
--
-- The `X-Chat-Session-Id` header used to be client-controlled
-- (the browser minted a UUID v4 in localStorage on first visit).
-- The PR audit (SEV 2) called that out: a logged-in user could
-- send ANY UUID and read docs in someone else's session if the
-- UUID was leaked.
--
-- This table binds each chat session id to the authenticated
-- user that minted it. The browser now calls
-- `POST /v1/chat/session` on boot to get a server-minted id
-- (with no client control over the value) and reuses it on every
-- subsequent request. Every documents route / agent invocation
-- validates `(current_user, X-Chat-Session-Id)` against this table
-- and rejects mismatches with `403`.
--
-- `last_seen_at` is bumped on every documents request so a
-- future plan can implement "session is stale after N days" via
-- a periodic sweep — same pattern as `auth.sessions`.

CREATE TABLE IF NOT EXISTS chat_sessions (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_seen_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS chat_sessions_user_idx
    ON chat_sessions(user_id, last_seen_at DESC);
-- ==== source: 0005_session_tokens.up.sql ====
-- 0005_session_tokens.up.sql — security plan #7.
--
-- Session ids are currently a UUIDv4 stored in plaintext in
-- `sessions.id`, echoed in login JSON bodies, written to logs, and
-- passed to the browser in cookies. Any log reader can hijack any
-- active session. This migration replaces the plaintext id with
-- the SHA-256 hash of a 256-bit random token, the same way the
-- well-known "bearer hash" pattern works for API tokens.
--
-- Wire format:
--   - cookie + JSON body: 43-char base64url plaintext token
--     (32 bytes of OS-RNG entropy, never persisted)
--   - DB PK (`token_hash`): SHA-256 of the plaintext token, 32 bytes
--
-- The migration DROPs and recreates the `sessions` table — there is
-- no way to recover plaintext UUIDs once we hash them, so every
-- existing session is invalidated by the deploy. Operators must
-- log in again. This matches the user-approved plan (security plan
-- #7 — "invalidate every existing session on the deploy that ships
-- this migration").
--
-- Auth events still reference sessions via `user_id` (not
-- `session_id`), so dropping the table does not break the audit
-- trail. Pending OIDC states, passkeys, and credentials are
-- untouched.
DROP TABLE IF EXISTS sessions;

CREATE TABLE sessions (
    token_hash      BLOB PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token      TEXT NOT NULL,
    created_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at      TEXT NOT NULL,
    last_seen_at    TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    ip              TEXT,
    user_agent      TEXT
);

CREATE INDEX sessions_user_id_idx ON sessions(user_id);
CREATE INDEX sessions_expires_at_idx ON sessions(expires_at);

-- ==== source: 0006_user_preferences.up.sql ====
-- 0006_user_preferences.up.sql — per-user UI preferences.
--
-- Several Discussion-mode opt-ins ("share my location with the LLM",
-- "forward the browser timezone to the LLM") were previously stored
-- in `localStorage`, keyed under `nagent.chat.*`. That meant the
-- toggle did not survive a browser switch, a private-browsing
-- session, or a profile reset — and worse, a user who opted in on
-- one device kept getting the location block on every other device
-- they happened to share the laptop with. This migration hoists
-- those flags into the auth DB so the same user gets the same
-- behaviour regardless of where they log in.
--
-- Storage layout (one row per user):
--   user_id                    TEXT PRIMARY KEY REFERENCES users(id)
--                              ON DELETE CASCADE — preferences are
--                              strictly scoped to a single account;
--                              deleting the account wipes its row.
--   share_location_enabled     INTEGER NOT NULL DEFAULT 0 — mirrors
--                              the previous LOCATION_ENABLED_KEY
--                              localStorage flag.
--   share_timezone_enabled     INTEGER NOT NULL DEFAULT 0 — mirrors
--                              the previous TIMEZONE_ENABLED_KEY
--                              localStorage flag.
--   updated_at                 TEXT NOT NULL DEFAULT
--                              CURRENT_TIMESTAMP — last write time,
--                              surfaced by the GET handler so the UI
--                              can tell the user when the choice was
--                              last changed (useful for audit + to
--                              detect a stale UI cache).
--
-- The columns are 0/1 integers (not booleans) so the schema works
-- identically on sqlite and postgres — sqlite stores them as INTEGER
-- (truthy via `i != 0`), postgres as SMALLINT or BOOLEAN (truthy via
-- the standard `bool` cast). The Rust side reads them as `bool` via a
-- `i64 -> bool` cast (`!= 0`), which both engines agree on.
--
-- No additional indexes needed: lookups are always by `user_id`, the
-- primary key.

CREATE TABLE user_preferences (
    user_id                    TEXT PRIMARY KEY
                               REFERENCES users(id) ON DELETE CASCADE,
    share_location_enabled     INTEGER NOT NULL DEFAULT 0,
    share_timezone_enabled     INTEGER NOT NULL DEFAULT 0,
    updated_at                 TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP
);
-- ==== source: 0007_user_reply_language.up.sql ====
-- 0007_user_reply_language.up.sql — per-user reply-language preference.
--
-- The Discussion-mode `share_location_enabled` and
-- `share_timezone_enabled` columns (0006) control whether the
-- browser sends two ephemeral system blocks (location,
-- timezone). This migration adds a third user-controlled
-- preference: the language the assistant should reply in.
--
-- When the value is NULL ("Auto"), the proxy injects no extra
-- block and the LLM falls back to its default "reply in the
-- language the user wrote in" behaviour. When non-NULL, the
-- proxy prepends an ephemeral system message whose content
-- begins with USER_REPLY_LANGUAGE_MARKER, instructing the model
-- to always reply in that language unless the user explicitly
-- asks for another in the same turn.
--
-- The same user-controlled toggle also drives the TTS voice
-- selection: `chat.js::resolveTtsVoice` now reads the reply
-- language instead of the STT input language so the spoken
-- reply tracks the written reply.
--
-- Storage shape:
--   reply_language  TEXT NULL DEFAULT NULL — BCP-47 primary
--                    subtag (e.g. "fr", "en", "es"). NULL means
--                    "auto / match the user's input language".
--                    Kept as TEXT (not ENUM) so the supported
--                    language list can grow without another
--                    migration; the server-side marker helper
--                    (llm::prompt::USER_REPLY_LANGUAGE_MARKER)
--                    is the only contract that matters for the
--                    defensive kill-switch.
--
-- Column position: appended after `share_timezone_enabled`
-- and before `updated_at`, matching the order of fields on the
-- Rust `UserPreferences` struct.
--
-- Nullable so no existing user row needs a value: a user who
-- never picked a preference keeps the default "Auto" behaviour
-- unchanged.

ALTER TABLE user_preferences
  ADD COLUMN reply_language TEXT NULL DEFAULT NULL;
-- ==== source: 0008_user_llm_settings.up.sql ====
-- 0008_user_llm_settings.up.sql — per-user LLM settings.
--
-- Migration 0007 hoisted three explicit user preferences (location
-- sharing, timezone sharing, reply language) into the
-- `user_preferences` row. This migration adds the last two LLM
-- controls that were previously held only in the SPA's DOM state
-- and lost on every reload: the user-supplied *additional
-- instructions* (appended after the server's default system
-- prompt) and the per-turn *temperature*.
--
-- Storage shape:
--   additional_instructions  TEXT NULL DEFAULT NULL — free-form
--                            additional system prompt. Empty / unset
--                            means the user did not customise the
--                            LLM; the server-side default system
--                            prompt (env `LLM_SYSTEM_PROMPT` / TOML
--                            `[llm].system_prompt`) still applies.
--                            No length cap is enforced at the DB
--                            layer — `chat.js` validates the
--                            textarea length on input.
--   temperature            REAL NULL DEFAULT NULL — sampling
--                            temperature in `[0.0, 2.0]`. NULL
--                            means "use the proxy default" so a
--                            user who never touched the slider
--                            keeps the upstream model's
--                            recommended sampling. Out-of-range
--                            values are clamped client-side by the
--                            `<input type="number" min="0" max="2">`
--                            contract — the server does not
--                            re-validate (out of scope for this
--                            plan, see `docs/ui_features.md`
--                            §4.4a).
--
-- Column position: appended after `reply_language` and before
-- `updated_at`, matching the order of fields on the Rust
-- `UserPreferences` struct.
--
-- Nullable so no existing user row needs a value: a user who
-- never picked a preference keeps the default "use upstream
-- defaults" behaviour unchanged.

ALTER TABLE user_preferences
  ADD COLUMN additional_instructions TEXT NULL DEFAULT NULL;

ALTER TABLE user_preferences
  ADD COLUMN temperature             REAL NULL DEFAULT NULL;
-- ==== source: 0009_user_memory_enabled.up.sql ====
-- 0009_user_memory_enabled.up.sql — per-user opt-in for the long-term
-- memory subsystem (plan 1791267136806).
--
-- Reversed by `0009_user_memory_enabled.down.sql`; keep the two
-- siblings in sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- The migration plan
-- (`.kilo/plans/1791267136806-memory-agent-plan.md` §1.6) locks
-- the default to `false`: the LLM-driven `memory_store` tool is
-- registered regardless of the flag, yet the system-prompt
-- paragraph and the auto-injection block branch on it. A user who
-- never opens Settings → Memory → never has anything injected and the
-- LLM is told to decline `memory_store` calls.
--
-- Stored as `INTEGER` (matches the existing
-- `share_location_enabled` / `share_timezone_enabled` shape; the
-- sqlite/per-domain repositories decode with `row_to_bool` rather
-- than relying on a native boolean).

ALTER TABLE user_preferences
  ADD COLUMN memory_enabled INTEGER NOT NULL DEFAULT 0;
-- ==== source: 0010_memories.up.sql ====
-- 0010_memories.up.sql — per-user long-term memory table
-- (plan 1791267136806, §1.3).
--
-- Reversed by `0010_memories.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- One row per `(user, subject, predicate, value)` fact. `value` and
-- `notes` are AES-256-GCM ciphertext (12-byte nonce stored in the
-- matching `_nonce` column); the encryption key is server-side,
-- loaded from `[auth.credentials].key` at boot, and never reaches
-- this DB. The taxonomy columns (`subject`, `predicate`, `tags`)
-- remain plaintext so the recall query can stay a `WHERE …
-- LIKE …` index scan without per-row decryption
-- (plan §1.2 — documented taxonomy-leak tradeoff).
--
-- Column shape:
--   id                 TEXT PK (UUIDv4, generated by the Rust code)
--   user_id            TEXT NOT NULL → users.id (CASCADE delete)
--   subject            TEXT NOT NULL  — categorical key (e.g. "doctor")
--   predicate          TEXT NOT NULL  — categorical key (e.g. "name")
--   value_nonce        BLOB NOT NULL  — 12 bytes (enforced in Rust)
--   value_ciphertext    BLOB NOT NULL  — AES-GCM output incl. 16-byte tag
--   notes_nonce        BLOB           NULL when no notes attached
--   notes_ciphertext    BLOB           NULL when no notes attached
--   tags               TEXT NOT NULL DEFAULT '' — comma-separated
--   confidence         REAL NOT NULL DEFAULT 1.0
--   source_session_id  TEXT           — nullable, sessions are short-lived
--   source_kind        TEXT NOT NULL DEFAULT 'user_stated'
--                              ('user_stated' | 'llm_inferred')
--   created_at         TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
--   last_used_at       TEXT           — bumped on every recall hit
--   expires_at         TEXT            — optional TTL for stale facts
--
-- Portability notes (mirrors `0002_credentials.up.sql`):
--   * `TEXT PRIMARY KEY` for UUID columns works on both sqlite and
--   postgres (stored as TEXT, not the native `uuid` type).
--   * `BLOB` for binary columns becomes `bytea` on postgres and
--   stays `BLOB` on sqlite — sqlx maps the two transparently.
--   * `CURRENT_TIMESTAMP` is the default for every timestamp column.
--   Both engines return a string in the same RFC 3339-like form so
--   the Rust parser (`parse_rfc3339`) does not have to branch on
--   the engine.
--
-- Index choice:
--   * `memories_user_id_idx` — single-column index for the
--   "list metadata for this user" query (`GET /api/memories`,
--   `memory_list`).
--   * `memories_user_subject_idx` /
--   `memories_user_predicate_idx` — composite indexes that drive
--   the `WHERE user_id = ? AND subject LIKE ?` / `predicate LIKE ?`
--   filters of the recall query (plan §1.4).
--   * `memories_user_last_used_idx` — composite index on
--   `(user_id, last_used_at DESC)`; the recall query orders by
--   `confidence DESC, last_used_at DESC NULLS LAST` so the
--   secondary sort also benefits.

CREATE TABLE memories (
    id                  TEXT PRIMARY KEY,
    user_id             TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    subject             TEXT NOT NULL,
    predicate           TEXT NOT NULL,
    value_nonce         BLOB NOT NULL,
    value_ciphertext     BLOB NOT NULL,
    notes_nonce         BLOB,
    notes_ciphertext     BLOB,
    tags                TEXT NOT NULL DEFAULT '',
    confidence          REAL NOT NULL DEFAULT 1.0,
    source_session_id   TEXT,
    source_kind         TEXT NOT NULL DEFAULT 'user_stated',
    created_at          TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_used_at        TEXT,
    expires_at          TEXT
);

CREATE INDEX memories_user_id_idx
    ON memories(user_id);
CREATE INDEX memories_user_subject_idx
    ON memories(user_id, subject);
CREATE INDEX memories_user_predicate_idx
    ON memories(user_id, predicate);
CREATE INDEX memories_user_last_used_idx
    ON memories(user_id, last_used_at DESC);
-- ==== source: 0011_documents_pages.up.sql ====
-- 0011_documents_pages.up.sql — per-page encrypted text store.
--
-- Reversed by `0011_documents_pages.down.sql`; keep the two
-- siblings in sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- The `read_document` tool now extracts PDFs once at upload time
-- and stores one encrypted blob per page under
-- `<cache_dir>/<aa>/<bb>/<uuid>.pdf/pages/page-NNNN.bin` (plus a
-- `meta.bin` carrying the page count, a 2 000-char preview, and
-- the optional table-of-contents). The DB-side projection of the
-- page index is intentionally minimal — only `pages_dir` is
-- persisted, the rest lives inside the encrypted `meta.bin` so the
-- SQL schema does not duplicate ciphertext columns.
--
-- `pages_dir` is NULL for pre-existing rows uploaded before the
-- feature landed; `StoreDocumentSource::read` detects the NULL
-- and falls back to the legacy on-the-fly re-extraction path
-- (still unencrypted at rest, matching today's behaviour) so the
-- migration is non-destructive.

ALTER TABLE uploaded_documents ADD COLUMN pages_dir TEXT;
-- ==== source: 0012_chat_messages.up.sql ====
-- 0012_chat_messages.up.sql — per-session chat message store.
--
-- Reversed by `0012_chat_messages.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- The `chat_sessions(id)` row is the per-user ownership carrier
-- (SEV 2 fix, plan 4.A): every message row is keyed on
-- `(user_id, session_id)` so a route can verify the binding once
-- through the existing `ChatSessions::touch_and_verify` and then
-- only ever touch rows scoped to that pair.
--
-- `id` is a server-minted UUID v4 (the browser never gets to pick).
-- `ordinal` is a per-session monotonically increasing counter so the
-- `list` order is stable even when two messages share the same `ts`
-- (browsers throttle `Date.now()` and the LLM stream can finish two
-- turns in the same millisecond). The PATCH route uses
-- `version` for optimistic concurrency: a stale edit from a
-- second tab is rejected with `409 VersionMismatch` instead of
-- silently overwriting the newer row.
--
-- `model` is `NULL` for `role = 'user'` (the user did not pick a
-- model) and required-on-write for `role = 'assistant'` /
-- `'system'`. The CHECK constraint enforces a closed set of roles
-- so a buggy client cannot smuggle a `tool` row past the gate
-- (tool traces stay in `localStorage` and the LLM context for
-- now — see plan §0 "out of scope").
--
-- No `attachments` column: the plan explicitly defers attachment
-- persistence server-side (it lives in the localStorage copy and
-- re-hydrates via the chips). The `documents` API keeps the
-- authoritative upload store.

CREATE TABLE IF NOT EXISTS chat_messages (
    id            TEXT        NOT NULL PRIMARY KEY,
    session_id    TEXT        NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    user_id       TEXT        NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
    role          TEXT        NOT NULL CHECK (role IN ('user', 'assistant', 'system')),
    content       TEXT        NOT NULL,
    model         TEXT        NULL,
    ts            TEXT        NOT NULL DEFAULT CURRENT_TIMESTAMP,
    ordinal       INTEGER     NOT NULL,
    version       INTEGER     NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS chat_messages_session_ordinal
    ON chat_messages (session_id, ordinal);
CREATE INDEX IF NOT EXISTS chat_messages_user_ts
    ON chat_messages (user_id, ts DESC);

-- ==== source: 0013_email_allowed_from.up.sql ====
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
-- Column shape:
--   user_id    TEXT NOT NULL → users.id (CASCADE delete)
--   from_addr  TEXT NOT NULL — verified envelope sender
--   probed_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
--
-- The `from_addr` is the SMTP probe verdict, not the LLM's
-- argument: the `email_send` agent always reads the saved
-- `from_address` from the per-user vault and rejects any value
-- the LLM tries to inject. The SMTP probe is the only path that
-- writes to this table.
--
-- Portability notes (mirrors `0002_credentials.up.sql`):
--   * `TEXT PRIMARY KEY` for UUID columns works on both sqlite and
--   postgres (stored as TEXT, not the native `uuid` type).
--   * `CURRENT_TIMESTAMP` returns the same RFC 3339-like string
--   on both engines so the Rust parser does not branch.

CREATE TABLE email_allowed_from (
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    from_addr  TEXT NOT NULL,
    probed_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (user_id, from_addr)
);

CREATE INDEX email_allowed_from_user_idx
    ON email_allowed_from (user_id);

-- ==== source: 0014_saved_prompts.up.sql ====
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
    id          TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    prompt      TEXT    NOT NULL,
    variables   TEXT    NOT NULL DEFAULT '[]',
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS saved_prompts_user_position
    ON saved_prompts (user_id, position);

-- ==== source: 0015_github_cache.up.sql ====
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
--   * UUID columns are TEXT on both engines.
--   * Timestamps are RFC 3339 TEXT written by the Rust code
--     (no DB-side default needed — every row is written by the
--     cache put path, never by a bare INSERT).
--   * The UPSERT uses `ON CONFLICT … DO UPDATE SET col = excluded.col`,
--     supported by both sqlite (bundled 3.24+) and postgres.

CREATE TABLE IF NOT EXISTS github_cache (
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account     TEXT NOT NULL,
    tool        TEXT NOT NULL,
    args_hash   TEXT NOT NULL,
    payload     TEXT NOT NULL,
    etag        TEXT,
    fetched_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    PRIMARY KEY (user_id, account, tool, args_hash)
);

CREATE INDEX IF NOT EXISTS github_cache_expires
    ON github_cache (expires_at);

-- ==== source: 0016_mcp_servers.up.sql ====
-- 0016_mcp_servers.up.sql — per-user registered MCP servers (plan
-- 1796030114001 phase 2).
--
-- Reversed by `0016_mcp_servers.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per (user, server name). The row carries the endpoint URL
-- and the policy knobs; the bearer token NEVER lands here — it lives
-- in the credentials vault under service `mcp_<name>`, field
-- `access_token` (encrypted at rest, AGENTS.md §6).
--
-- `name` is the slug used in the agent-name prefix `mcp_<name>_…`;
-- the API validates `[a-z0-9][a-z0-9-_]{0,40}` before insert and
-- UNIQUE(user_id, name) is the duplicate protection (409 at the
-- HTTP layer). `tool_allowlist` is a JSON array of MCP tool names
-- stored as TEXT ('[]' = all tools the server exposes).

CREATE TABLE IF NOT EXISTS mcp_servers (
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id         TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    url             TEXT    NOT NULL,
    auth_kind       TEXT    NOT NULL DEFAULT 'none',  -- 'none' | 'bearer'
    enabled         INTEGER NOT NULL DEFAULT 1,
    tool_allowlist  TEXT    NOT NULL DEFAULT '[]',
    created_at      TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at      TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS mcp_servers_user_name
    ON mcp_servers (user_id, name);

-- ==== source: 0017_chat_messages_reasoning.up.sql ====
-- 0017_chat_messages_reasoning.up.sql — optional chain-of-thought
-- trace on assistant messages.
--
-- Reversed by `0017_chat_messages_reasoning.down.sql`; keep the two
-- siblings in sync (sqlx 0.8.6 pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Reasoning-capable models (qwen3.5 with reasoning on, DeepSeek-R1,
-- o1/o3, …) stream a separate `delta.reasoning` field before the
-- visible `content`. The proxy forwards it verbatim to the browser
-- and the chat UI shows it in a collapsible `<details>` pill. This
-- column persists that trace server-side so a page reload /
-- session switch re-renders the pill instead of losing it.
--
-- NULL for `role = 'user'` / `'system'` and for assistant turns
-- produced by non-reasoning models (or truncated before any
-- reasoning token arrived). TEXT because the trace is unbounded
-- in principle — the frontend caps the rendered `<pre>` height in
-- CSS, and the column itself has no length limit at the DB layer.

ALTER TABLE chat_messages
  ADD COLUMN reasoning TEXT NULL DEFAULT NULL;

-- ==== source: 0018_llm_providers.up.sql ====
-- 0018_llm_providers.up.sql — per-user LLM providers + the chat
-- session's active provider (plan 1796220971384 phase 1).
--
-- Reversed by `0018_llm_providers.down.sql`; keep the two siblings
-- in sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per (user, provider name). The row carries the upstream
-- endpoint and display knobs; the API key NEVER lands here — it
-- lives in the credentials vault under service `llm_provider_<name>`,
-- field `api_key` (encrypted at rest, AGENTS.md §6).
--
-- `name` is the slug used in the `provider/model` full id and the
-- `x-llm-provider` header; the API validates
-- `[a-z0-9][a-z0-9-_]{0,40}` before insert and rejects the reserved
-- name `internal` (that id belongs to the instance-wide provider
-- configured through `[llm]` / `LLM_*`). UNIQUE(user_id, name) is
-- the duplicate protection (409 at the HTTP layer).
--
-- `visible_models` is a display filter only: the JSON string `"all"`
-- or a JSON array of model ids (`["gpt-4o", …]`). It filters what
-- `/api/features` serves to the chat UI; models hidden this way stay
-- callable through `/v1/chat/completions` with an explicit
-- `provider/model` full id.
--
-- `chat_sessions.llm_provider` stores the provider a chat session
-- was started with (NULL = the `internal` default).

CREATE TABLE IF NOT EXISTS llm_providers (
    id             TEXT    NOT NULL PRIMARY KEY,
    user_id        TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name           TEXT    NOT NULL,
    kind           TEXT    NOT NULL,              -- 'openai' | 'anthropic' | 'mistral' | 'ollama'
    base_url       TEXT    NOT NULL,
    default_model  TEXT    NOT NULL,
    visible_models TEXT    NOT NULL DEFAULT '"all"',
    enabled        INTEGER NOT NULL DEFAULT 1,
    created_at     TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at     TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS llm_providers_user_name
    ON llm_providers (user_id, name);

ALTER TABLE chat_sessions
  ADD COLUMN llm_provider TEXT DEFAULT NULL;

-- ==== source: 0019_llm_internal_override.up.sql ====
-- 0019_llm_internal_override.up.sql — per-user runtime overrides for
-- the instance-wide (`internal`) LLM provider (multi-provider
-- follow-up).
--
-- The `internal` provider's base_url / kind / api_key stay boot config
-- (`[llm]` / `LLM_*`), but two knobs are user-editable at runtime from
-- Settings → LLM: `visible_models` (display filter for the chat model
-- picker) and `enabled` (a soft off switch — requests that resolve to
-- `internal` then fail with a clear error instead of proxying).
--
-- One row per user (user_id is the PK; a missing row means "no
-- override", i.e. the boot-config defaults apply). `visible_models` is
-- raw JSON text ('"all"' or an array of model ids), same shape as
-- `llm_providers.visible_models`.

CREATE TABLE IF NOT EXISTS llm_internal_override (
    user_id        TEXT    NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    visible_models TEXT    NOT NULL DEFAULT '"all"',
    enabled        INTEGER NOT NULL DEFAULT 1,
    updated_at     TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- ==== source: 0020_blueprints.up.sql ====
-- 0020_blueprints.up.sql — per-user blueprint pipelines + tasks +
-- run history (plan 1796228370881).
--
-- Reversed by 0020_blueprints.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the <version>_<name>.up.sql /
-- <version>_<name>.down.sql filename convention).
--
-- `blueprints.graph` is user-authored JSON ({version, nodes[], edges[]})
-- stored plaintext like saved_prompts.prompt was: blueprints are
-- instructions, not credentials. The whole table sits behind the usual
-- `for_user` scoped view so a handler can only touch its own user's
-- rows.
--
-- `tasks` references one blueprint per row; the blueprint's input.text
-- nodes are the parameters the user fills when running the task.
-- ON DELETE CASCADE: deleting a blueprint deletes its tasks and runs.
--
-- `blueprint_runs.result` holds the capped per-node outputs of one run
-- (can contain PR/story content, so it is never logged — AGENTS.md §6;
-- only the owner reads it back through the API).

CREATE TABLE IF NOT EXISTS blueprints (
    id          TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    graph       TEXT    NOT NULL,
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS blueprints_user_position
    ON blueprints (user_id, position);

CREATE TABLE IF NOT EXISTS tasks (
    id           TEXT    NOT NULL PRIMARY KEY,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    position     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS tasks_user_position
    ON tasks (user_id, position);

CREATE TABLE IF NOT EXISTS blueprint_runs (
    id           TEXT    NOT NULL PRIMARY KEY,
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status       TEXT    NOT NULL,
    inputs       TEXT    NOT NULL DEFAULT '{}',
    result       TEXT,
    error        TEXT,
    started_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    finished_at  TEXT
);

CREATE INDEX IF NOT EXISTS blueprint_runs_blueprint
    ON blueprint_runs (blueprint_id, started_at DESC);

-- The saved-prompts system (plan 1795894436142) is replaced by
-- blueprints + tasks in the same migration: tasks reference
-- blueprints, so `saved_prompts` and its /api/prompts surface are
-- dropped outright (user decision 2026-12-02).
DROP INDEX IF EXISTS saved_prompts_user_position;
DROP TABLE IF EXISTS saved_prompts;

-- ==== source: 0021_task_params.up.sql ====
-- 0021_task_params.up.sql — tasks carry the blueprint input values to
-- reuse on every run (recurring task parameters). Reversed by
-- 0021_task_params.down.sql.
--
-- `tasks.params` is a JSON object `{node_id: {field: value}}` with one
-- entry per `input.*` node of the referenced blueprint. These are plain
-- pipeline parameters (text, PR number, story id…), never vault
-- secrets, so plaintext storage matches `blueprints.graph`.

ALTER TABLE tasks ADD COLUMN params TEXT NOT NULL DEFAULT '{}';

-- ==== source: 0022_tool_permissions.up.sql ====
-- 0022_tool_permissions.up.sql — per-user permanently-allowed tools
-- (plan 1796470390095).
--
-- Reversed by `0022_tool_permissions.down.sql`; keep the two siblings
-- in sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per (user, tool name). A row means the user clicked
-- "Toujours autoriser" on the tool-approval card and the tool loop
-- skips the confirmation card for that tool on every future
-- session, across server restarts. The row is revoked from the
-- Settings → Tools tab (DELETE /api/tool-permissions/:tool_name).
--
-- `tool_name` is the snake_case agent name validated server-side
-- (`[a-zA-Z0-9_]{1,64}`) before insert; it is not a credential, so
-- AGENTS.md §6 redaction does not apply. UNIQUE(user_id, tool_name)
-- makes the grant idempotent (INSERT ... ON CONFLICT DO NOTHING).

CREATE TABLE IF NOT EXISTS tool_permissions (
    id         TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tool_name  TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, tool_name)
);

CREATE INDEX IF NOT EXISTS tool_permissions_user
    ON tool_permissions (user_id);

-- ==== source: 0023_scheduler.up.sql ====
-- 0023_scheduler.up.sql — per-user task schedules + headless-run
-- approvals (plan 1796658886857 Axis 3, P0-3 scheduler core).
--
-- Reversed by 0023_scheduler.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- A schedule binds ONE cron expression to ONE task
-- (`UNIQUE(user_id, task_id)`) — never to a bare blueprint: the task
-- carries the stored `params` the run merges into the graph, so a
-- scheduled run executes exactly what the task's "Run" button runs.
-- Deleting a task cascades to its schedule; deleting a blueprint
-- cascades tasks → schedules (migration 0020).
--
-- `next_run_at` is precomputed by the server (UTC, `YYYY-MM-DD
-- HH:MM:SS` so lexicographic comparison matches sqlite's
-- CURRENT_TIMESTAMP format) and is the supervisor's due-cursor: the
-- boot supervisor ticks and picks `enabled AND next_run_at <= now`.
-- There is deliberately NO catch-up: a missed run (server down) is
-- skipped and `next_run_at` is advanced to the next future occurrence.
--
-- `autonomy` is the L0-L3 level of the schedule (`l0`..`l3`, default
-- `l2`); write tools are never eligible for `l3` (see the HTTP layer).
-- `report` is the run's report channel (`chat_session` | `none`).
--
-- `pending_approvals` parks a headless tool call that needs human
-- consent: `args_summary` is capped + redacted before insert and never
-- carries a credential (AGENTS.md §6).
--
-- `blueprint_runs` gains `source` (`manual` | `schedule` | `webhook`)
-- and `schedule_id` so the Runs view can filter headless runs and link
-- them back to their schedule. `schedule_id` is SET NULL when the
-- schedule is deleted (the run history outlives the schedule).

CREATE TABLE IF NOT EXISTS schedules (
    id           TEXT NOT NULL PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    cron         TEXT NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1,
    autonomy     TEXT NOT NULL DEFAULT 'l2',
    report       TEXT NOT NULL DEFAULT 'chat_session',
    next_run_at  TEXT NOT NULL,
    last_run_at  TEXT,
    last_run_id  TEXT REFERENCES blueprint_runs(id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at   TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, task_id)
);

CREATE INDEX IF NOT EXISTS schedules_due
    ON schedules (enabled, next_run_at);

CREATE INDEX IF NOT EXISTS schedules_user
    ON schedules (user_id);

CREATE TABLE IF NOT EXISTS pending_approvals (
    id           TEXT NOT NULL PRIMARY KEY,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    run_id       TEXT NOT NULL REFERENCES blueprint_runs(id) ON DELETE CASCADE,
    tool_name    TEXT NOT NULL,
    args_summary TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'pending',
    decided_at   TEXT,
    created_at   TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS pending_approvals_user_status
    ON pending_approvals (user_id, status);

ALTER TABLE blueprint_runs ADD COLUMN source TEXT NOT NULL DEFAULT 'manual';
ALTER TABLE blueprint_runs ADD COLUMN schedule_id TEXT REFERENCES schedules(id) ON DELETE SET NULL;

-- ==== source: 0024_webhooks.up.sql ====
-- 0024_webhooks.up.sql — inbound webhook deliveries (plan 1796658886857
-- Axis 3 §3.4 item 1, P1-3): POST /api/webhooks/:source (GitHub first).
--
-- Reversed by 0024_webhooks.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- One row per accepted delivery. `UNIQUE (source, delivery_id)` is the
-- dedupe key: the provider replays the same delivery id on retries
-- (GitHub: `X-GitHub-Delivery`), so the insert is insert-if-absent and
-- a duplicate answers 202 {"status":"duplicate"} without re-processing.
--
-- The row NEVER stores the raw payload, the signature, or any secret
-- (AGENTS.md §6): only `payload_sha256` (integrity), the event name,
-- the repo full name, and the resolved owner once the repo maps to a
-- configured user. `status` starts 'pending' — enqueue-only v1: the row
-- IS the queue; a later worker drains pending rows into headless runs
-- with `blueprint_runs.source = 'webhook'` (already supported since
-- migration 0023).

CREATE TABLE IF NOT EXISTS webhook_events (
    id             TEXT NOT NULL PRIMARY KEY,
    source         TEXT NOT NULL,
    delivery_id    TEXT NOT NULL,
    event          TEXT,
    repo           TEXT,
    payload_sha256 TEXT NOT NULL,
    user_id        TEXT REFERENCES users(id) ON DELETE SET NULL,
    status         TEXT NOT NULL DEFAULT 'pending',
    received_at    TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    processed_at   TEXT,
    error          TEXT,
    UNIQUE (source, delivery_id)
);

CREATE INDEX IF NOT EXISTS webhook_events_status
    ON webhook_events (status, received_at);

-- ==== source: 0025_sandboxes.up.sql ====
-- 0025_sandboxes.up.sql — per-user filesystem dev sandboxes
-- (plan 1796759253278): each user can create named sandboxes whose
-- on-disk root lives under the operator-configured
-- `[sandboxes].base_dir` (`<base_dir>/<user_id>/<sandbox_id>`). A
-- sandbox can be attached to a chat session (`chat_sessions.sandbox_id`)
-- or to a task (`tasks.sandbox_id`); the LLM proxy / task-run path
-- resolves the id with an ownership check and confines the `local_*`
-- tools to that root for the request/run.
--
-- Reversed by 0025_sandboxes.down.sql; keep the two siblings in sync
-- (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- The row stores only id/name/root — never file contents (AGENTS.md
-- §6). `root` is re-canonicalised and re-checked against the canonical
-- `base_dir` on every use and before deletion, so a symlink swap of
-- the directory is refused.

CREATE TABLE IF NOT EXISTS sandboxes (
    id         TEXT PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    root       TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS sandboxes_user_idx
    ON sandboxes(user_id, created_at);

-- Active sandbox of a chat session (plan 1796759253278 §1
-- "Selector scope"). NULL = no sandbox; ON DELETE SET NULL so
-- deleting a sandbox detaches it instead of failing.
ALTER TABLE chat_sessions ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

-- Sandbox attached to a task; resolved at run time (precedence:
-- task sandbox > chat-session sandbox > none).
ALTER TABLE tasks ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

-- Per-user capability knobs, consulted only when the operator has
-- NOT locked them in `[sandboxes].write_enabled` / `exec_enabled`
-- (global lock wins when set). NULL = user has no opinion.
ALTER TABLE user_preferences ADD COLUMN sandbox_write BOOLEAN NULL;
ALTER TABLE user_preferences ADD COLUMN sandbox_exec BOOLEAN NULL;

-- ==== source: 0026_skills.up.sql ====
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
    id          TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    body        TEXT    NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS skills_user_idx
    ON skills(user_id, position, created_at);

-- ==== source: 0027_blueprint_runs_sandbox.up.sql ====
-- 0027_blueprint_runs_sandbox.up.sql — remember which sandbox a run
-- executed in (plan 1797854580000 phase 1: the run diff endpoint
-- resolves the sandbox from the run row instead of the request).
-- NULL for runs started before this migration or runs with no
-- sandbox attached.
--
-- Reversed by 0027_blueprint_runs_sandbox.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE blueprint_runs ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL;

-- ==== source: 0028_chat_sessions_title.up.sql ====
-- 0028_chat_sessions_title.up.sql — per-session title stored
-- server-side (plan 1796922474025: the server is the source of
-- truth for chat sessions, so the browser no longer keeps session
-- metadata in localStorage). Empty string = not derived yet; the
-- LLM proxy sets it from the first user message, and the UI can
-- rename via PATCH /v1/chat/session/:sid/title.
--
-- Reversed by 0028_chat_sessions_title.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_sessions ADD COLUMN title TEXT NOT NULL DEFAULT '';

-- ==== source: 0029_blueprint_runs_worktree.up.sql ====
-- 0029_blueprint_runs_worktree.up.sql — remember the per-run git
-- worktree a run executed in, as a path relative to the run's sandbox
-- root (`runs/<run_id>`) (plan 1797854580000 phase 3, H3 run
-- isolation). NULL = the run executed directly in the sandbox root
-- (no git clone attached, or worktree creation failed). Run deletion
-- and pruning read this column to remove the worktree, and the run
-- diff endpoint reads the diff inside it.
--
-- Reversed by 0029_blueprint_runs_worktree.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE blueprint_runs ADD COLUMN worktree TEXT NULL;

-- ==== source: 0030_tasks_require_green_ci.up.sql ====
-- 0030_tasks_require_green_ci.up.sql — per-task gate flag for the
-- optional `auto_create_draft_pr` path (plan 1797854580000 phase 4,
-- H4 user-CI gate): when set, a task's runs may only auto-create a
-- draft PR when the run's CI is green. Informational on the run in
-- v1; approvals stay human. 0 = off (default, current behavior).
--
-- Reversed by 0030_tasks_require_green_ci.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE tasks ADD COLUMN require_green_ci INTEGER NOT NULL DEFAULT 0;

-- ==== source: 0031_run_events.up.sql ====
-- 0031_run_events.up.sql — persisted per-run event log + artifacts
-- (plan 1797854400000, H6 async headless run API). Runs used to be
-- SSE-only: headless callers (scheduler, webhooks, external agents)
-- dropped the event channel and only kept the run row. `run_events`
-- stores each RunEvent as JSON with a per-run monotonic `seq` so a
-- caller can poll `GET /api/runs/:id/events?after=<seq>`;
-- `run_artifacts` stores named run outputs (`result.json`,
-- `error.txt`, later the diff patch). Both carry `user_id` so every
-- read is for_user-scoped. Event bodies inherit the existing caps
-- (NodeOutput is already truncated to max_node_output_bytes and
-- approval previews are capped + redacted) and never contain a
-- credential (AGENTS.md §6). Rows are deleted with their run row
-- (run deletion + pruning cascade).
--
-- Reversed by 0031_run_events.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE IF NOT EXISTS run_events (
    id      TEXT    NOT NULL PRIMARY KEY,
    run_id  TEXT    NOT NULL,
    user_id TEXT    NOT NULL,
    seq     INTEGER NOT NULL,
    ts      TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    event   TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS run_events_run_seq_idx
    ON run_events(run_id, seq);

CREATE INDEX IF NOT EXISTS run_events_user_idx
    ON run_events(user_id);

CREATE TABLE IF NOT EXISTS run_artifacts (
    id           TEXT    NOT NULL PRIMARY KEY,
    run_id       TEXT    NOT NULL,
    user_id      TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    kind         TEXT    NOT NULL,
    content_type TEXT    NOT NULL,
    size         INTEGER NOT NULL,
    body         TEXT    NOT NULL,
    created_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS run_artifacts_run_idx
    ON run_artifacts(run_id);

CREATE INDEX IF NOT EXISTS run_artifacts_user_idx
    ON run_artifacts(user_id);

-- ==== source: 0032_chat_tool_events.up.sql ====
-- 0032_chat_tool_events.up.sql — per-session tool-call trace.
--
-- Reversed by `0032_chat_tool_events.down.sql`; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).
--
-- The tool loop streams every tool result to the browser over SSE; this
-- table persists the same events so a page reload / session switch can
-- re-render the full live flow. Two content columns:
--   - `content_full` — the raw payload shown to the human, never sent
--     back inside an LLM prompt;
--   - `content_llm`  — the (possibly summarized) version that entered
--     the model's context.
-- Ownership mirrors `chat_messages` (migration 0012): every row is keyed
-- on `(user_id, session_id)` so a route can verify the binding once via
-- `ChatSessions::touch_and_verify` and then only touch rows scoped to
-- that pair.

CREATE TABLE IF NOT EXISTS chat_tool_events (
    id            TEXT        NOT NULL PRIMARY KEY,
    session_id    TEXT        NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    user_id       TEXT        NOT NULL REFERENCES users(id)       ON DELETE CASCADE,
    ordinal       INTEGER     NOT NULL,
    tool_call_id  TEXT        NOT NULL,
    name          TEXT        NOT NULL,
    ok            INTEGER     NOT NULL,
    content_full  TEXT        NOT NULL,
    content_llm   TEXT        NOT NULL,
    ts            TEXT        NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS chat_tool_events_session_ordinal
    ON chat_tool_events (session_id, ordinal);

-- ==== source: 0033_project_maps.up.sql ====
-- 0033_project_maps.up.sql — cached per-project-root project maps
-- (plan 1797854520000 phase 2, H2). One row per (user_id, canonical
-- project_root), where a project root is one clone
-- `<sandbox_root>/git/<dest>` or any containment-checked subdir of a
-- sandbox. `map` is the full detected ProjectMap JSON (ecosystem +
-- suggested commands, with `not_allowed` flags for commands outside
-- the exec allowlist); `manifests` is the fingerprint list
-- (path/sha256/mtime) used to invalidate the cache when a manifest
-- changes. Detection never widens the exec allowlist — suggestions
-- only. Paths stored here are the user's own sandbox paths, never
-- logged, never visible cross-user (every read is for_user-scoped).
-- Rows are dropped when their sandbox is deleted (root-prefix sweep).
--
-- Reversed by 0033_project_maps.down.sql; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE IF NOT EXISTS project_maps (
    id            TEXT        NOT NULL PRIMARY KEY,
    user_id       TEXT        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    project_root  TEXT        NOT NULL,
    repo          TEXT,
    ecosystem     TEXT        NOT NULL,
    map           TEXT        NOT NULL,
    manifests     TEXT        NOT NULL,
    detected_at   TEXT        NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at    TEXT        NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS project_maps_user_root_idx
    ON project_maps (user_id, project_root);

CREATE INDEX IF NOT EXISTS project_maps_user_idx
    ON project_maps (user_id);

-- ==== source: 0034_chat_tool_events_duration.up.sql ====
-- 0034_chat_tool_events_duration.up.sql — wall-clock dispatch time of a
-- tool call, in milliseconds, so the chat UI can still show "412 ms"
-- after a reload. The `tool_result` SSE frame already carries it live;
-- nothing persisted it before, so the duration vanished on CTRL+F5.
-- NULL = the call never ran (denied, blocked, unknown tool).
--
-- Reversed by 0034_chat_tool_events_duration.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_tool_events ADD COLUMN duration_ms BIGINT NULL;

-- ==== source: 0035_chat_sessions_worktree.up.sql ====
-- 0035_chat_sessions_worktree.up.sql — per-chat-session git
-- worktree binding (plan 1797899000000 W1 phase 1): JSON
-- {"dest": <repo clone dir>, "name": <dir name under worktrees/>}
-- when the session has a worktree, NULL otherwise. One worktree per
-- session in v1; the session picks one `dest` at create time and
-- keeps it (re-create after removal).
--
-- Reversed by 0035_chat_sessions_worktree.down.sql; keep the two
-- siblings in sync (sqlx pairs them via the `<version>_<name>.up.sql`
-- / `<version>_<name>.down.sql` filename convention).

ALTER TABLE chat_sessions ADD COLUMN worktree TEXT;
-- ==== source: 0036_chat_sandboxes_rules_opt_out.up.sql ====
-- 0036_chat_sandboxes_rules_opt_out.up.sql — per-sandbox opt-out for
-- the project-rules injection (plan 1797985400000 H5).
--
-- Reversed by `0036_chat_sandboxes_rules_opt_out.down.sql`; keep the
-- two siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- When the chat agent works inside an attached sandbox, each clone's
-- `AGENTS.md` is injected (fenced, capped) into the ephemeral
-- prompt block so the model follows the project's own rules. This
-- column lets one sandbox opt out without touching the others.
--
-- Stored as `INTEGER` 0/1 (the `user_preferences` /
-- `share_location_enabled` shape): sqlite has no native boolean and
-- the repositories decode with the `!= 0` convention, so both
-- engines agree.

ALTER TABLE sandboxes
  ADD COLUMN rules_opt_out INTEGER NOT NULL DEFAULT 0;
-- ==== source: 0037_project_memories.up.sql ====
-- 0037_project_memories.up.sql — per-project learned memory table
-- (consolidated plan §2.2, PM1).
--
-- Reversed by `0037_project_memories.down.sql`; keep the two siblings
-- in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- One row per fact / gotcha / decision / digest the agent learned
-- about a cloned project, keyed by `project_key` (a normalized remote
-- URL `git:<host>/<owner>/<repo>`, or `path:<canonical root>` for
-- non-git roots) so the memory survives re-clones and unifies the main
-- clone with its session worktrees. This is the complement of
-- `project_maps` (migration 0033): project_maps answers "what IS this
-- repo" (detected, path-keyed, swept on sandbox deletion);
-- project_memories answers "what have WE LEARNED about it"
-- (remembered, URL-keyed, outlives the sandbox).
--
-- `content` is AES-256-GCM ciphertext (12-byte nonce in the matching
-- `_nonce` column); the encryption key is server-side, loaded from
-- `[auth.credentials].key` at boot, and never reaches this DB — a
-- secret stored in project memory is a secret at rest (AGENTS.md §6).
-- `kind` is one of `fact` / `gotcha` / `decision` / `digest` (validated
-- in Rust, mirroring how `memories.source_kind` is enforced at the
-- agent layer rather than by a DB CHECK). `project_key` and `kind`
-- stay plaintext so the recall query is a `WHERE user_id = ? AND
-- project_key = ?` index scan without per-row decryption.
--
-- Column shape:
--   id                  TEXT PK (UUIDv4, generated by the Rust code)
--   user_id             TEXT NOT NULL → users.id (CASCADE delete)
--   project_key         TEXT NOT NULL — normalized remote URL or path
--   kind                TEXT NOT NULL — fact | gotcha | decision | digest
--   content_nonce       BLOB NOT NULL — 12 bytes (enforced in Rust)
--   content_ciphertext  BLOB NOT NULL — AES-GCM output incl. 16-byte tag
--   confidence          REAL NOT NULL DEFAULT 1.0
--   source_session_id   TEXT — nullable, the session that learned it
--   created_at          TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
--   last_used_at        TEXT — bumped on every recall hit
--   expires_at          TEXT — optional TTL for stale entries
--
-- Portability notes (mirrors `0010_memories.up.sql`):
--   * `TEXT PRIMARY KEY` for UUID columns works on both sqlite and
--   postgres (stored as TEXT, not the native `uuid` type).
--   * `BLOB` for binary columns becomes `bytea` on postgres and
--   stays `BLOB` on sqlite — sqlx maps the two transparently.
--   * `CURRENT_TIMESTAMP` is the default for every timestamp column.
--
-- Index choice:
--   * `project_memories_user_key_idx` — composite index driving the
--   recall query (`WHERE user_id = ? AND project_key = ?`).
--   * `project_memories_user_idx` — single-column index for the
--   per-user sweep / audit paths.

CREATE TABLE IF NOT EXISTS project_memories (
    id                  TEXT    NOT NULL PRIMARY KEY,
    user_id             TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    project_key         TEXT    NOT NULL,
    kind                TEXT    NOT NULL,
    content_nonce       BLOB    NOT NULL,
    content_ciphertext  BLOB    NOT NULL,
    confidence          REAL    NOT NULL DEFAULT 1.0,
    source_session_id   TEXT,
    created_at          TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_used_at        TEXT,
    expires_at          TEXT
);

CREATE INDEX IF NOT EXISTS project_memories_user_key_idx
    ON project_memories (user_id, project_key);

CREATE INDEX IF NOT EXISTS project_memories_user_idx
    ON project_memories (user_id);
-- ==== source: 0038_chat_tool_events_decision.up.sql ====
-- 0038_chat_tool_events_decision.up.sql — N5 dropped-sibling marker
-- (consolidated plan §3.3 N5 / backlog P0-1).
--
-- Reversed by `0038_chat_tool_events_decision.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- A gated round parks on its first `requires_confirmation` tool call
-- and never dispatches the round's remaining tool_calls. Until now
-- those siblings vanished without a trace. This nullable column marks
-- the rows the tool loop writes for them so the chat UI can render a
-- "dropped" entry instead of a silent gap, both live (SSE) and after a
-- reload (`GET /v1/chat/session/:sid/tool-events`).
--
-- Semantics:
--   NULL      — the call ran normally (or was refused/blocked through
--               the ordinary path); the default for every existing row.
--   "dropped" — a sibling tool_call that was never dispatched because
--               an earlier call in the same round paused for approval.
--
-- Nullable + additive (no backfill), mirroring the `duration_ms`
-- column added by `0034_chat_tool_events_duration`.

ALTER TABLE chat_tool_events ADD COLUMN decision TEXT NULL;
-- ==== source: 0039_chat_messages_tool_calls.up.sql ====
-- 0039_chat_messages_tool_calls.up.sql — assistant tool_calls persistence
-- (consolidated plan §1.3, L7 / backlog P1-4: server-side context rebuild).
--
-- Reversed by `0039_chat_messages_tool_calls.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Before L7 the assistant `tool_calls` (which tools the model called,
-- with what arguments) lived only in the browser's in-memory history:
-- `chat_messages` stored the final assistant text + `reasoning`, and
-- `chat_tool_events` stored each tool *result* (`tool_call_id`, `name`,
-- content) but not the *arguments*. On a page reload the client could
-- therefore only synthesize `arguments: "{}"` for historical calls, so
-- the conversation could not be faithfully replayed and the server
-- could not rebuild the loop context from the store.
--
-- This column persists the assistant `tool_calls` of every tool-carrying
-- round as a JSON array in the OpenAI wire shape
-- (`[{"id":…,"type":"function","function":{"name":…,"arguments":…}}]`),
-- next to the already-persisted results, so a server-side rebuild can
-- reconstruct each `assistant{tool_calls} + tool{result}` unit losslessly
-- and the context is owned by the server instead of re-sent by the
-- client every turn.
--
-- NULL for `role = 'user'` / `'system'` and for assistant turns that
-- called no tool (the plain final answer). TEXT because the array is
-- unbounded in principle; the column has no length limit at the DB
-- layer. Additive + nullable (no backfill), mirroring `0017` / `0034`
-- / `0038`.

ALTER TABLE chat_messages
  ADD COLUMN tool_calls TEXT NULL DEFAULT NULL;
-- ==== source: 0040_chat_sessions_archived.up.sql ====
-- 0040_chat_sessions_archived.up.sql — session archive flag (consolidated
-- plan §3.2, X1 / backlog P1-6: chat session search/archive).
--
-- Reversed by `0040_chat_sessions_archived.down.sql`; keep the two
-- siblings in sync (sqlx pairs them via the
-- `<version>_<name>.up.sql` / `<version>_<name>.down.sql` filename
-- convention).
--
-- Archiving is a sidebar grouping, not a deletion: the session row,
-- its messages and its worktree binding all stay intact, and the
-- session remains bindable via `touch_and_verify`. The flag lets the
-- UI move finished sessions into a collapsible "Archived" section and
-- keep the active list short. Manual only in v1 — no automatic
-- archive policy.
--
-- Stored as `INTEGER` 0/1 (the `user_preferences` /
-- `share_location_enabled` shape, migration `0006`): sqlite has no
-- native boolean and the repositories decode with the `!= 0`
-- convention, so both engines agree.

ALTER TABLE chat_sessions
  ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
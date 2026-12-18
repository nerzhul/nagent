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
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id        TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name           TEXT    NOT NULL,
    kind           TEXT    NOT NULL,              -- 'openai' | 'anthropic' | 'mistral' | 'ollama'
    base_url       TEXT    NOT NULL,
    default_model  TEXT    NOT NULL,
    visible_models TEXT    NOT NULL DEFAULT '"all"',
    enabled        INTEGER NOT NULL DEFAULT 1,
    created_at     TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    updated_at     TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS llm_providers_user_name
    ON llm_providers (user_id, name);

ALTER TABLE chat_sessions
  ADD COLUMN llm_provider TEXT DEFAULT NULL;

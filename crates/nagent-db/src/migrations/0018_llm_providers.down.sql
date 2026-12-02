-- 0018_llm_providers.down.sql — undo `0018_llm_providers.up.sql`.
--
-- Drops the `llm_providers` table (the index drops with it) and the
-- `chat_sessions.llm_provider` column. Downgrading loses the
-- registered per-user LLM providers; the vault API keys under
-- `llm_provider_<name>` are untouched (they belong to the credentials
-- subsystem and are removed separately via the credentials routes).
DROP TABLE IF EXISTS llm_providers;

ALTER TABLE chat_sessions
  DROP COLUMN llm_provider;

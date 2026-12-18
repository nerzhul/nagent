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
    updated_at     TEXT    NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"'))
);

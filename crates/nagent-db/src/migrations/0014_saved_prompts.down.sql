-- 0014_saved_prompts.down.sql — undo `0014_saved_prompts.up.sql`.
--
-- Drops the table (the index drops with it). Downgrading loses the
-- saved prompts themselves; there is no localStorage mirror for them,
-- so this is a destructive downgrade — acceptable because the feature
-- is new in this migration and no earlier build reads the table.
DROP TABLE IF EXISTS saved_prompts;

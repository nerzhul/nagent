-- 0017_chat_messages_reasoning.down.sql — undo
-- `0017_chat_messages_reasoning.up.sql`.
--
-- Drops the `reasoning` column. Downgrading loses the persisted
-- chain-of-thought traces; the visible `content` of every message
-- is untouched.

ALTER TABLE chat_messages
  DROP COLUMN reasoning;

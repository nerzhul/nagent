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

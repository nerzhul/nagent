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
-- Native `BOOLEAN` on postgres; sqlite keeps the INTEGER 0/1 shape
-- of `user_preferences.share_location_enabled` and its repository
-- decodes with the `!= 0` convention.

ALTER TABLE sandboxes
  ADD COLUMN rules_opt_out BOOLEAN NOT NULL DEFAULT false;
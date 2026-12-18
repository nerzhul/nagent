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
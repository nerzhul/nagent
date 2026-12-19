-- 0046_webhook_drain.down.sql — revert 0046_webhook_drain.up.sql.
-- The bindings table and the drain link columns are dropped; the
-- `webhook_events` queue itself (migration 0024) survives, so existing
-- deliveries are preserved (they simply stop draining).

DROP INDEX IF EXISTS webhook_bindings_match;
DROP INDEX IF EXISTS webhook_bindings_user;
DROP TABLE IF EXISTS webhook_bindings;

ALTER TABLE blueprint_runs DROP COLUMN webhook_event_id;
ALTER TABLE webhook_events DROP COLUMN run_id;
ALTER TABLE webhook_events DROP COLUMN event_summary;
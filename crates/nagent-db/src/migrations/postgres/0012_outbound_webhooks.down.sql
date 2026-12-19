-- 0012_outbound_webhooks.down.sql — revert
-- 0012_outbound_webhooks.up.sql.
--
-- Drops the table (and its index, which dies with it). No data is
-- migrated anywhere: outbound targets are operator convenience rows,
-- losing them only stops event delivery.

DROP TABLE IF EXISTS outbound_webhooks;
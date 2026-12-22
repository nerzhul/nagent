-- 0013_notifications.down.sql — revert 0013_notifications.up.sql.
--
-- Dropping the table removes its index on both engines (sqlite and
-- postgres cascade index ownership with the table).

DROP TABLE IF EXISTS notifications;
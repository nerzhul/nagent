-- 0041_reminders.down.sql — revert 0041_reminders.up.sql.
--
-- Dropping the table removes its two indexes on both engines
-- (sqlite and postgres cascade index ownership with the table).

DROP TABLE IF EXISTS reminders;
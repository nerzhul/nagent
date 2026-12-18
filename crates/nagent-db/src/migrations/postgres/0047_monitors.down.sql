-- 0047_monitors.down.sql — revert 0047_monitors.up.sql. Dropping the
-- table removes every monitor; the bound tasks survive.

DROP INDEX IF EXISTS monitors_due;
DROP INDEX IF EXISTS monitors_user;
DROP TABLE IF EXISTS monitors;
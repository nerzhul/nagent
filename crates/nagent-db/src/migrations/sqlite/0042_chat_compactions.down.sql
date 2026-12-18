-- 0042_chat_compactions.down.sql — reverse of the up migration.

DROP INDEX IF EXISTS chat_compactions_session;
DROP TABLE IF EXISTS chat_compactions;
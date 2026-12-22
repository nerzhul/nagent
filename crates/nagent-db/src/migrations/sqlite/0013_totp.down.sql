-- 0013_totp.down.sql — revert 0013_totp.up.sql.

DROP TABLE IF EXISTS totp_recovery_codes;
DROP TABLE IF EXISTS user_totp;

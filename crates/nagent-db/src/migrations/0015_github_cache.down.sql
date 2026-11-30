-- 0015_github_cache.down.sql — reverses 0015_github_cache.up.sql.

DROP INDEX IF EXISTS github_cache_expires;
DROP TABLE IF EXISTS github_cache;

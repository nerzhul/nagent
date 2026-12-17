-- 0048_specs.down.sql — revert 0048_specs.up.sql. Dropping the table
-- removes every spec row and its gate history; the worktree documents
-- (`.nagent/specs/*.md`) are repo content and are untouched.

DROP INDEX IF EXISTS specs_session;
DROP INDEX IF EXISTS specs_user;
DROP TABLE IF EXISTS specs;
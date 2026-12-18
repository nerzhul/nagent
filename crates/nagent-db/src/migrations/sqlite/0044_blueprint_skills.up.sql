-- 0044_blueprint_skills.up.sql — runbook attachments for blueprints
-- (consolidated plan §2.4 / P0-1 "skill ref": a blueprint graph can
-- carry references to the user's skills — the runbooks that document
-- how to drive the graph, so runbooks travel with the graph they
-- belong to). The column stores a JSON array of skill NAMEs (slugs):
-- attachment order, duplicates dropped, at most 32 entries (enforced
-- by the API at save time). Every entry is validated against the
-- caller's own skills when the blueprint is saved; no FK (deleting a
-- skill leaves the reference dangling until the next blueprint save
-- forces a fix — documented in docs/blueprints.md). NULL or `[]` = no
-- runbook attached (today's behavior).
--
-- Reversed by 0044_blueprint_skills.down.sql; keep the two siblings in
-- sync (sqlx pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

ALTER TABLE blueprints ADD COLUMN skills TEXT;
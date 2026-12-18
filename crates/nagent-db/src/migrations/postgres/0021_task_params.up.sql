-- 0021_task_params.up.sql — tasks carry the blueprint input values to
-- reuse on every run (recurring task parameters). Reversed by
-- 0021_task_params.down.sql.
--
-- `tasks.params` is a JSON object `{node_id: {field: value}}` with one
-- entry per `input.*` node of the referenced blueprint. These are plain
-- pipeline parameters (text, PR number, story id…), never vault
-- secrets, so plaintext storage matches `blueprints.graph`.

ALTER TABLE tasks ADD COLUMN params TEXT NOT NULL DEFAULT '{}';

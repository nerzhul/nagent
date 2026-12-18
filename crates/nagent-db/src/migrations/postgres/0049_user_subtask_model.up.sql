-- 0049_user_subtask_model.up.sql — per-user default model for task_spawn subtasks.
--
-- NULL means "no user preference": the subtask model ladder falls
-- through to the operator default ([llm].subtask_model) and then to
-- the parent turn's model. The value is a `provider/model` full id
-- (a bare model id means the `internal` provider), picked from the
-- user's own model catalog in Settings → LLM. It is validated at
-- spawn time (instance allowlist + resolvable upstream); the
-- preferences endpoint stores the string as-is because it holds no
-- LLM state to validate against.

ALTER TABLE user_preferences
  ADD COLUMN subtask_model TEXT NULL DEFAULT NULL;

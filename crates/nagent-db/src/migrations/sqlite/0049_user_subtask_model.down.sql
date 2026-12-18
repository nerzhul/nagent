-- 0049_user_subtask_model.down.sql — revert 0049_user_subtask_model.up.sql.

ALTER TABLE user_preferences DROP COLUMN subtask_model;

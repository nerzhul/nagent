-- 0036_chat_sandboxes_rules_opt_out.down.sql — see the .up sibling.

ALTER TABLE sandboxes
  DROP COLUMN rules_opt_out;
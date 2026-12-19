-- Baseline down: drop every table introduced by migrations 0001-0040
-- (the squashed baseline), in reverse creation order so foreign-key
-- dependencies resolve. Indexes/triggers go with their tables.
-- Tables created by the incremental migrations (0002-0011) are NOT
-- listed here — their own down files remove them first.
DROP TABLE IF EXISTS project_memories;
DROP TABLE IF EXISTS project_maps;
DROP TABLE IF EXISTS chat_tool_events;
DROP TABLE IF EXISTS run_artifacts;
DROP TABLE IF EXISTS run_events;
DROP TABLE IF EXISTS skills;
DROP TABLE IF EXISTS sandboxes;
DROP TABLE IF EXISTS webhook_events;
DROP TABLE IF EXISTS pending_approvals;
DROP TABLE IF EXISTS schedules;
DROP TABLE IF EXISTS tool_permissions;
DROP TABLE IF EXISTS blueprint_runs;
DROP TABLE IF EXISTS tasks;
DROP TABLE IF EXISTS blueprints;
DROP TABLE IF EXISTS llm_internal_override;
DROP TABLE IF EXISTS llm_providers;
DROP TABLE IF EXISTS mcp_servers;
DROP TABLE IF EXISTS github_cache;
DROP TABLE IF EXISTS email_allowed_from;
DROP TABLE IF EXISTS chat_messages;
DROP TABLE IF EXISTS memories;
DROP TABLE IF EXISTS user_preferences;
DROP TABLE IF EXISTS sessions;
DROP TABLE IF EXISTS chat_sessions;
DROP TABLE IF EXISTS uploaded_documents;
DROP TABLE IF EXISTS user_credentials;
DROP TABLE IF EXISTS pending_oidc_states;
DROP TABLE IF EXISTS auth_events;
DROP TABLE IF EXISTS passkeys;
DROP TABLE IF EXISTS users;

//! Unified audit center (X12) — read-only observability over
//! `auth_events`, `webhook_events`, `tool_permissions`, `blueprint_runs`
//! and `pending_approvals`. "Why did the agent do that" — per
//! autonomous action.
//!
//! Observability only (AGENTS.md §9): no route dispatches an agent,
//! and no mutation exists beyond the pre-existing tool-permission
//! revoke (`DELETE /api/tool-permissions/{tool_name}`). Every query is
//! `for_user`-scoped and every response field is credential-free
//! (AGENTS.md §6): rows carry names, statuses, outcomes and
//! timestamps — never payloads, signatures or secrets.

pub mod routes;

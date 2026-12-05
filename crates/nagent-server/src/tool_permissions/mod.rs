//! Per-user permanent tool permissions (plan 1796470390095).
//!
//! One sub-module:
//! - [`routes`] — `GET /api/tool-permissions` +
//!   `DELETE /api/tool-permissions/:tool_name`, mounted on the
//!   auth-protected subtree. Powers the Settings → Tools tab where
//!   the user audits and revokes the tools they permanently allowed
//!   from the approval card ("Toujours autoriser").
//!
//! The grant itself is written by the chat-path intercept
//! (`llm::permission::run_permission_intercept` on the
//! `[APPROVE_PERMANENT:…]` sentinel); these routes are read +
//! revoke only.

pub mod routes;

//! Per-project learned-memory subsystem.
//!
//! Three sub-modules:
//! - [`adapter`] — `UserDbProjectMemorySource`, the server-side impl
//!   of `nagent_agents::agents::ProjectMemorySource` that owns the
//!   AES-256-GCM encryption key, threads it into the chat path, and
//!   BM25-ranks the `project_recall` results. It also implements the
//!   PM2 `SessionDigestWriter` port (plan 1797586592010 §5.1).
//! - [`identity`] — resolves the attached sandbox's `project_key`
//!   (a normalized remote URL, or a canonical path fallback) so the
//!   memory survives re-clones and unifies the main clone with its
//!   session worktrees.
//! - [`routes`] — the X5 browser HTTP surface (plan 1797586592010
//!   §5.4): project summaries, metadata list / bounded search,
//!   detail / edit / forget, and the Markdown export.

pub mod adapter;
pub mod identity;
pub mod routes;

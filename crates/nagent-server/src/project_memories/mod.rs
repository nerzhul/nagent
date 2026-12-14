//! Per-project learned-memory subsystem (consolidated plan §2.2 PM1).
//!
//! Two sub-modules:
//! - [`adapter`] — `UserDbProjectMemorySource`, the server-side impl
//!   of `nagent_agents::agents::ProjectMemorySource` that owns the
//!   AES-256-GCM encryption key, threads it into the chat path, and
//!   BM25-ranks the `project_recall` results.
//! - [`identity`] — resolves the attached sandbox's `project_key`
//!   (a normalized remote URL, or a canonical path fallback) so the
//!   memory survives re-clones and unifies the main clone with its
//!   session worktrees.

pub mod adapter;
pub mod identity;

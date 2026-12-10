//! Per-user skills subsystem (plan 1796053196518).
//!
//! Phase 1 owns the storage + CRUD surface only:
//! - [`routes`] — `GET/POST /api/skills`, `PUT/DELETE
//!   /api/skills/:name`, mounted on the auth-protected subtree
//!   (`RequireAuth` + CSRF). The Settings → Skills tab drives these.
//!
//! Phase 2 adds `adapter.rs` (`UserDbSkillSource`, the
//! `nagent_agents::agents::SkillSource` impl) and the
//! `load_skill` / `save_skill` agents; the DB rows go through
//! [`nagent_db::skills`].

pub mod routes;

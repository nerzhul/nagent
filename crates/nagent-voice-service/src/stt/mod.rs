//! `stt/` — WebSocket STT pipeline.
//!
//! Ported from `nagent-server`'s `stt/` module (plan 1791998742957):
//! same framing, validation, session map, result router, watchdog
//! and concurrency caps; only the upgrade handler differs (JWT from
//! `?token=` instead of the main server's session cookie + origin
//! guard).

pub mod result_router;
pub mod session;
pub mod validation;
pub mod watchdog;
pub mod ws_concurrency;
pub mod ws_handler;

//! Per-user named saved prompts ("recurring tasks" tab,
//! plan 1795894436142).
//!
//! - [`routes`] — `GET /api/prompts`, `POST /api/prompts`,
//!   `PUT /api/prompts/:name`, `DELETE /api/prompts/:name`, mounted on
//!   the auth-protected subtree next to `/api/memories`.

pub mod routes;

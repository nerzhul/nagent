//! Shared building blocks.
//!
//! Public surface of the `nagent-support` crate — formerly the
//! in-crate `support/` module of `stt-server`. Extracted in
//! plan 4.G so the same primitives are shared by every other
//! `nagent-*` crate without dragging in the full server.
//!
//! - [`ratelimit`] — `governor`-backed per-key bucket maps (GCRA)
//!   plus the sweep clock that drives their eviction, used by every
//!   in-process rate limiter.
//! - [`ttl_map`] — bounded `K -> V` map with per-entry TTL.
//! - [`cpu`] — [`cpu::run_bounded`] helper (semaphore + blocking pool).
//! - [`egress`] — hardened HTTP egress client (SSRF pre-flight,
//!   hostname allow-list, timeouts, body-size budget) shared by
//!   every network agent and wire client.
//! - [`rest`] — shared REST client for operator-configured
//!   integration endpoints (GitHub / Shortcut API, MCP servers,
//!   credential probes): one `RestConfig` + `client()` builder so
//!   timeouts / pool / UA / redirect defaults stop drifting between
//!   call sites. Never the untrusted-fetch path — that stays
//!   [`egress`]'s exclusive job.
//! - [`bm25`] — tiny dependency-free BM25 ranker shared by the
//!   tools router and local document-ranking callers (e.g.
//!   Shortcut epic auto-classification).
//! - [`jwt`] — minimal HS256 JWT codec shared by `nagent-server`
//!   (voice-token minting) and `nagent-voice-service` (verification).
//! - [`cron`] — 5-field cron parser used by the scheduler subsystem to
//!   derive a schedule's next run time.
//! - [`options`] — shared dropdown vocabulary (`SelectOption` +
//!   `LANGUAGE_OPTIONS` + `language_label`), moved here in the P1-5
//!   `nagent-llm` extraction so the prompt layer can name languages
//!   without depending on `nagent-agents`.

pub mod bm25;
pub mod cpu;
pub mod cron;
pub mod diagnostics;
pub mod egress;
pub mod jwt;
pub mod options;
pub mod ratelimit;
pub mod rest;
pub mod ttl_map;

pub use options::{LANGUAGE_OPTIONS, SelectOption, language_label};

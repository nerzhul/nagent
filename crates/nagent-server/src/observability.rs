//! Process-wide run/approval counters and the `/metrics` renderer
//! (HL3 run observability, consolidated plan §2.3).
//!
//! A minimal, lock-free counter registry — enough to answer "is the
//! harness healthy and busy" without pulling in a metrics framework.
//! Counters are process-wide aggregates (never per-user data, never a
//! credential — AGENTS.md §6), rendered in Prometheus text exposition
//! format on the public `/metrics` endpoint next to `/healthz`.

use std::sync::atomic::{AtomicU64, Ordering};

/// The process-wide counter set. Every counter is a monotonic `u64`;
/// names follow the Prometheus `_total` convention.
#[derive(Debug, Default)]
pub struct Metrics {
    /// Blueprint runs started (manual, task, schedule — any source).
    pub runs_started: AtomicU64,
    /// Runs that finished with status `ok`.
    pub runs_succeeded: AtomicU64,
    /// Runs that finished with status `failed` (including deadline).
    pub runs_failed: AtomicU64,
    /// Parked tool calls a human approved.
    pub approvals_approved: AtomicU64,
    /// Parked tool calls a human denied.
    pub approvals_denied: AtomicU64,
}

impl Metrics {
    pub const fn new() -> Self {
        Self {
            runs_started: AtomicU64::new(0),
            runs_succeeded: AtomicU64::new(0),
            runs_failed: AtomicU64::new(0),
            approvals_approved: AtomicU64::new(0),
            approvals_denied: AtomicU64::new(0),
        }
    }

    pub fn note_run_started(&self) {
        self.runs_started.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_run_succeeded(&self) {
        self.runs_succeeded.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_run_failed(&self) {
        self.runs_failed.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one human approval decision on a parked tool call.
    pub fn note_approval(&self, approved: bool) {
        if approved {
            self.approvals_approved.fetch_add(1, Ordering::Relaxed);
        } else {
            self.approvals_denied.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Render every counter in Prometheus text exposition format
    /// (version 0.0.4). Aggregate counts only — nothing user-scoped.
    pub fn render(&self) -> String {
        let counters = [
            (
                "nagent_runs_started_total",
                self.runs_started.load(Ordering::Relaxed),
            ),
            (
                "nagent_runs_succeeded_total",
                self.runs_succeeded.load(Ordering::Relaxed),
            ),
            (
                "nagent_runs_failed_total",
                self.runs_failed.load(Ordering::Relaxed),
            ),
            (
                "nagent_approvals_approved_total",
                self.approvals_approved.load(Ordering::Relaxed),
            ),
            (
                "nagent_approvals_denied_total",
                self.approvals_denied.load(Ordering::Relaxed),
            ),
        ];
        let mut out = String::with_capacity(512);
        for (name, value) in counters {
            out.push_str("# TYPE ");
            out.push_str(name);
            out.push_str(" counter\n");
            out.push_str(name);
            out.push(' ');
            out.push_str(&value.to_string());
            out.push('\n');
        }
        out
    }
}

/// The global registry. A `static` (not per-`AppState`) because the
/// counters are bumped from places without the state handle (the run
/// executor's background task, the approval handlers).
pub static METRICS: Metrics = Metrics::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_emits_prometheus_counter_lines() {
        let m = Metrics::new();
        m.note_run_started();
        m.note_run_started();
        m.note_run_succeeded();
        m.note_approval(true);
        m.note_approval(false);
        let text = m.render();
        assert!(text.contains("# TYPE nagent_runs_started_total counter"));
        assert!(text.contains("nagent_runs_started_total 2"));
        assert!(text.contains("nagent_runs_succeeded_total 1"));
        assert!(text.contains("nagent_approvals_approved_total 1"));
        assert!(text.contains("nagent_approvals_denied_total 1"));
        assert!(text.contains("nagent_runs_failed_total 0"));
    }

    #[test]
    fn counters_are_monotonic() {
        let m = Metrics::new();
        for _ in 0..10 {
            m.note_run_failed();
        }
        assert_eq!(m.runs_failed.load(Ordering::Relaxed), 10);
    }
}

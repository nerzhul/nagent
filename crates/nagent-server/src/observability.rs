//! Process-wide run/approval counters and the `/metrics` renderer
//! (HL3 run observability).
//!
//! A minimal, lock-free counter registry — enough to answer "is the
//! harness healthy and busy" without pulling in a metrics framework.
//! Counters are process-wide aggregates (never per-user data, never a
//! credential — AGENTS.md §6), rendered in Prometheus text exposition
//! format on the public `/metrics` endpoint next to `/healthz`.

use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;

/// Per-agent invocation counters, keyed by agent name.
///
/// The status labels are `ok` / `error` / `denied`. Duration
/// accumulates only for dispatched calls (`ok` / `error`) — a denied
/// call never reached the agent, so folding a zero into the duration
/// sum would skew the per-agent latency average.
#[derive(Debug, Default)]
pub struct AgentMetrics {
    invocations: DashMap<String, AgentCounter>,
}

#[derive(Debug, Default)]
struct AgentCounter {
    ok: AtomicU64,
    error: AtomicU64,
    denied: AtomicU64,
    duration_ms_total: AtomicU64,
    duration_count: AtomicU64,
}

impl AgentMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one invocation of `agent` with the given outcome
    /// (`ok` / `error` / `denied`) and wall-clock duration in
    /// milliseconds. Unknown outcomes are ignored.
    pub fn note_invocation(&self, agent: &str, outcome: &str, duration_ms: u64) {
        let entry = self.invocations.entry(agent.to_string()).or_default();
        match outcome {
            "ok" => {
                entry.ok.fetch_add(1, Ordering::Relaxed);
            }
            "error" => {
                entry.error.fetch_add(1, Ordering::Relaxed);
            }
            "denied" => {
                entry.denied.fetch_add(1, Ordering::Relaxed);
                // Denied calls never dispatched: skip the duration
                // accumulation so the latency average stays honest.
                return;
            }
            _ => return,
        }
        entry
            .duration_ms_total
            .fetch_add(duration_ms, Ordering::Relaxed);
        entry.duration_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Render the per-agent lines in Prometheus text exposition
    /// format. Zero-valued counters are omitted so an agent that
    /// only ever succeeded does not emit `status="error" 0` rows.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# TYPE nagent_agent_invocations_total counter\n");
        for entry in self.invocations.iter() {
            let agent = entry.key();
            let counter = entry.value();
            for (status, value) in [
                ("ok", counter.ok.load(Ordering::Relaxed)),
                ("error", counter.error.load(Ordering::Relaxed)),
                ("denied", counter.denied.load(Ordering::Relaxed)),
            ] {
                if value > 0 {
                    out.push_str(&format!(
                        "nagent_agent_invocations_total{{agent=\"{agent}\",status=\"{status}\"}} {value}\n"
                    ));
                }
            }
            let count = counter.duration_count.load(Ordering::Relaxed);
            if count > 0 {
                let total = counter.duration_ms_total.load(Ordering::Relaxed);
                out.push_str(&format!(
                    "nagent_agent_duration_ms_total{{agent=\"{agent}\"}} {total}\n"
                ));
                out.push_str(&format!(
                    "nagent_agent_duration_count{{agent=\"{agent}\"}} {count}\n"
                ));
            }
        }
        out
    }
}

/// The process-wide per-agent counter set. Same rationale as
/// [`METRICS`]: bumped from places without the state handle (the
/// tool loop's dispatch tasks, the blueprint run executor).
///
/// `LazyLock` because `DashMap::new` is not a `const fn` in
/// dashmap 6 — a plain `static` initializer would not compile.
pub static AGENT_METRICS: std::sync::LazyLock<AgentMetrics> =
    std::sync::LazyLock::new(AgentMetrics::default);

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
        // Per-agent counters (AR3) ride the same `/metrics` payload.
        out.push_str(&AGENT_METRICS.render());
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

    #[test]
    fn agent_metrics_render_per_agent_lines() {
        let m = AgentMetrics::new();
        m.note_invocation("github_list_prs", "ok", 150);
        m.note_invocation("github_list_prs", "ok", 200);
        m.note_invocation("web_fetch", "error", 5000);
        let text = m.render();
        assert!(
            text.contains(
                "nagent_agent_invocations_total{agent=\"github_list_prs\",status=\"ok\"} 2"
            ),
            "{text}"
        );
        assert!(
            text.contains("nagent_agent_invocations_total{agent=\"web_fetch\",status=\"error\"} 1"),
            "{text}"
        );
        assert!(
            text.contains("nagent_agent_duration_ms_total{agent=\"github_list_prs\"} 350"),
            "{text}"
        );
        // Zero-valued statuses are omitted.
        assert!(!text.contains("status=\"denied\""), "{text}");
    }

    #[test]
    fn agent_metrics_denied_counts_without_duration() {
        let m = AgentMetrics::new();
        m.note_invocation("email_send", "denied", 0);
        m.note_invocation("email_send", "ok", 100);
        let text = m.render();
        assert!(
            text.contains(
                "nagent_agent_invocations_total{agent=\"email_send\",status=\"denied\"} 1"
            ),
            "{text}"
        );
        // The denied call must not pollute the duration aggregate.
        assert!(
            text.contains("nagent_agent_duration_ms_total{agent=\"email_send\"} 100"),
            "{text}"
        );
        assert!(
            text.contains("nagent_agent_duration_count{agent=\"email_send\"} 1"),
            "{text}"
        );
    }

    #[test]
    fn metrics_render_includes_agent_metrics() {
        let m = Metrics::new();
        m.note_run_started();
        let text = m.render();
        assert!(text.contains("# TYPE nagent_runs_started_total counter"));
        // The global registry is empty in a fresh process, so the
        // agent section contributes only its TYPE header line.
        assert!(text.contains("# TYPE nagent_agent_invocations_total counter"));
    }
}

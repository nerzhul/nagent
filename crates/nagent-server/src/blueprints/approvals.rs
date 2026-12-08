//! In-memory resolve channel for parked `tool.*` node approvals (plan
//! 1796658886857 §4.2 P1-2 / §3.3).
//!
//! When a `tool.<agent>` node needs human consent, the run parks a
//! persisted `pending_approvals` row (the durable queue — it survives
//! a restart and feeds the badge view) AND registers a oneshot here so
//! the running engine task wakes up the moment the approve/deny
//! endpoint lands. The DB row is the source of truth for status; this
//! registry only carries the wake-up signal, keyed by the approval
//! row id, plus a `(run_id, agent)` → id index so the engine's
//! `run_tool` (called after `tool_preview` parked the call) finds the
//! waiter of its own call.

use dashmap::DashMap;
use uuid::Uuid;

/// `true` = approved, `false` = denied.
pub type ApprovalSignal = tokio::sync::oneshot::Sender<bool>;
pub type ApprovalWaiter = tokio::sync::oneshot::Receiver<bool>;

#[derive(Debug, Default)]
pub struct RunApprovalRegistry {
    by_id: DashMap<Uuid, ApprovalSignal>,
    waiters: DashMap<Uuid, ApprovalWaiter>,
    by_call: DashMap<(Uuid, String), Uuid>,
}

impl RunApprovalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the wake-up channel for a freshly persisted approval
    /// row (`approval_id` is the DB row id) made by `agent` in `run_id`.
    pub fn park_call(&self, run_id: Uuid, agent: &str, approval_id: Uuid) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.by_id.insert(approval_id, tx);
        self.by_call
            .insert((run_id, agent.to_string()), approval_id);
        self.waiters.insert(approval_id, rx);
    }

    /// The approval row id parked for `(run_id, agent)`, if any.
    pub fn parked_id(&self, run_id: Uuid, agent: &str) -> Option<Uuid> {
        self.by_call.get(&(run_id, agent.to_string())).map(|r| *r)
    }

    /// Take the waiter of a parked approval (called once by `run_tool`).
    pub fn take_waiter(&self, approval_id: Uuid) -> Option<ApprovalWaiter> {
        self.waiters.remove(&approval_id).map(|(_, rx)| rx)
    }

    /// Resolve a parked approval. Returns `false` when no run is
    /// waiting on `id` (already resolved, or the server restarted and
    /// the run is gone — the DB row still records the decision).
    pub fn resolve(&self, id: Uuid, approved: bool) -> bool {
        self.waiters.remove(&id);
        let entry = self
            .by_call
            .iter()
            .find(|r| *r.value() == id)
            .map(|r| r.key().clone());
        if let Some(key) = entry {
            self.by_call.remove(&key);
        }
        match self.by_id.remove(&id) {
            Some((_, tx)) => tx.send(approved).is_ok(),
            None => false,
        }
    }

    pub fn pending_count(&self) -> usize {
        self.by_id.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn park_then_resolve_wakes_waiter() {
        let reg = RunApprovalRegistry::new();
        let run_id = Uuid::new_v4();
        let id = Uuid::new_v4();
        reg.park_call(run_id, "local_write_file", id);
        assert_eq!(reg.parked_id(run_id, "local_write_file"), Some(id));
        assert_eq!(reg.pending_count(), 1);
        let rx = reg.take_waiter(id).expect("waiter present");
        assert!(reg.resolve(id, true));
        assert!(rx.await.unwrap());
        assert_eq!(reg.parked_id(run_id, "local_write_file"), None);
        assert_eq!(reg.pending_count(), 0);
    }

    #[tokio::test]
    async fn resolve_unknown_id_is_noop() {
        let reg = RunApprovalRegistry::new();
        assert!(!reg.resolve(Uuid::new_v4(), false));
    }
}

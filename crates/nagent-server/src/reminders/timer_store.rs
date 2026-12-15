//! In-memory timer store (consolidated plan §3.1 L1).
//!
//! Timers are deliberately NOT persisted in v1 — the plan keeps them
//! "in-memory server-side for v1 (the user is on the same browser)".
//! A server restart drops them; anything that must survive a restart
//! is a `reminder_set` row (migration 0041). The store is shared by
//! three owners: the `timer_*` agents (via the `TimerSource` impl on
//! [`crate::reminders::RemindersState`]), the boot supervisor (which
//! sweeps due timers on the same tick as the reminders) and the
//! `/api/timers*` activity-center routes.
//!
//! ## Shape
//!
//! One `Mutex<HashMap<Uuid, TimerEntry>>` keyed by timer id. The map
//! is small by construction (the per-user cap in
//! [`crate::config::RemindersConfig`] bounds it, and every timer is
//! removed when it fires or is cancelled), so the sweep is a linear
//! scan — no per-user index needed.
//!
//! The critical section is never awaited: every method is synchronous
//! and the supervisor's tick calls them from async context without
//! holding the lock across an `.await`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use nagent_agents::agents::TimerItem;

/// One live timer. `user_id` stays with the entry so the supervisor
/// can fan the due event out to the right user and the routes can
/// scope cancels.
#[derive(Debug, Clone)]
pub struct TimerEntry {
    pub id: Uuid,
    pub user_id: Uuid,
    pub message: String,
    pub fire_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

impl TimerEntry {
    pub fn to_item(&self) -> TimerItem {
        TimerItem {
            id: self.id,
            message: self.message.clone(),
            fire_at: self.fire_at,
            created_at: self.created_at,
        }
    }
}

/// Error returned by the mutating methods: the per-user cap was
/// reached. The message is safe to surface to the LLM (it carries no
/// user data beyond the count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerStoreError(pub String);

impl std::fmt::Display for TimerStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for TimerStoreError {}

#[derive(Clone, Default)]
pub struct TimerStore {
    inner: Arc<Mutex<HashMap<Uuid, TimerEntry>>>,
}

impl std::fmt::Debug for TimerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerStore")
            .field("timers", &self.inner.lock().map(|m| m.len()).unwrap_or(0))
            .finish()
    }
}

impl TimerStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one timer for `user_id`. Refuses when the user already
    /// holds `max_per_user` live timers (the rails against a runaway
    /// model: timers are ephemeral, so the live set stays small in
    /// practice and the cap only guards the pathological case).
    pub fn insert(
        &self,
        user_id: Uuid,
        message: &str,
        fire_at: DateTime<Utc>,
        max_per_user: i64,
    ) -> Result<TimerEntry, TimerStoreError> {
        let mut map = self.inner.lock().expect("timer store lock poisoned");
        let live = map.values().filter(|t| t.user_id == user_id).count() as i64;
        if live >= max_per_user.max(0) {
            return Err(TimerStoreError(format!(
                "timer limit reached ({max_per_user} live timers per user) — \
                 cancel one or wait for it to fire"
            )));
        }
        let entry = TimerEntry {
            id: Uuid::new_v4(),
            user_id,
            message: message.to_string(),
            fire_at,
            created_at: Utc::now(),
        };
        map.insert(entry.id, entry.clone());
        Ok(entry)
    }

    /// The user's live timers, oldest fire time first.
    pub fn list_user(&self, user_id: Uuid) -> Vec<TimerEntry> {
        let mut rows: Vec<TimerEntry> = self
            .inner
            .lock()
            .expect("timer store lock poisoned")
            .values()
            .filter(|t| t.user_id == user_id)
            .cloned()
            .collect();
        rows.sort_by_key(|t| t.fire_at);
        rows
    }

    /// Cancel one timer. `false` when the id is unknown or owned by
    /// another user (indistinguishable — the agents-layer posture).
    pub fn remove(&self, user_id: Uuid, id: Uuid) -> bool {
        let mut map = self.inner.lock().expect("timer store lock poisoned");
        match map.get(&id) {
            Some(entry) if entry.user_id == user_id => {
                map.remove(&id);
                true
            }
            _ => false,
        }
    }

    /// Remove and return every timer whose `fire_at` has passed,
    /// oldest first. The supervisor's sweep: a taken timer can never
    /// fire twice (the entry is gone before the broadcast), which is
    /// the in-memory equivalent of the reminders' atomic claim.
    pub fn take_due(&self, now: DateTime<Utc>) -> Vec<TimerEntry> {
        let mut map = self.inner.lock().expect("timer store lock poisoned");
        let mut due: Vec<TimerEntry> = Vec::new();
        map.retain(|_, entry| {
            if entry.fire_at <= now {
                due.push(entry.clone());
                false
            } else {
                true
            }
        });
        due.sort_by_key(|t| t.fire_at);
        due
    }

    /// Number of live timers (all users) — test / debug helper.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("timer store lock poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs_from_now: i64) -> DateTime<Utc> {
        Utc::now() + chrono::Duration::seconds(secs_from_now)
    }

    #[test]
    fn insert_list_remove_round_trip() {
        let store = TimerStore::new();
        let user = Uuid::new_v4();
        let entry = store.insert(user, "pasta", at(600), 20).unwrap();
        assert_eq!(store.len(), 1);

        let listed = store.list_user(user);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, entry.id);
        assert_eq!(listed[0].message, "pasta");

        assert!(store.remove(user, entry.id));
        assert!(!store.remove(user, entry.id), "second remove is a no-op");
        assert!(store.is_empty());
    }

    #[test]
    fn per_user_cap_is_enforced() {
        let store = TimerStore::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        store.insert(alice, "a", at(60), 2).unwrap();
        store.insert(alice, "b", at(60), 2).unwrap();
        let err = store.insert(alice, "c", at(60), 2).unwrap_err();
        assert!(err.0.contains("timer limit"));
        // The cap is per user — bob is unaffected.
        store.insert(bob, "c", at(60), 2).unwrap();
    }

    #[test]
    fn cancel_is_user_scoped() {
        let store = TimerStore::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let entry = store.insert(alice, "a", at(60), 20).unwrap();
        assert!(
            !store.remove(bob, entry.id),
            "bob cannot cancel alice's timer"
        );
        assert_eq!(store.len(), 1);
        assert!(store.remove(alice, entry.id));
    }

    #[test]
    fn take_due_removes_and_orders() {
        let store = TimerStore::new();
        let user = Uuid::new_v4();
        let late = store.insert(user, "late", at(3600), 20).unwrap();
        let early = store.insert(user, "early", at(-60), 20).unwrap();
        let now_due = store
            .insert(user, "now", Utc::now() - chrono::Duration::seconds(1), 20)
            .unwrap();

        let due = store.take_due(Utc::now());
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].id, early.id);
        assert_eq!(due[1].id, now_due.id);
        // The taken timers are gone; the future one stays.
        assert_eq!(store.len(), 1);
        assert_eq!(store.list_user(user)[0].id, late.id);
        // A second sweep finds nothing (no double-fire).
        assert!(store.take_due(Utc::now()).is_empty());
    }

    #[test]
    fn list_is_ordered_by_fire_time() {
        let store = TimerStore::new();
        let user = Uuid::new_v4();
        store.insert(user, "second", at(120), 20).unwrap();
        store.insert(user, "first", at(60), 20).unwrap();
        let listed = store.list_user(user);
        assert_eq!(listed[0].message, "first");
        assert_eq!(listed[1].message, "second");
    }
}

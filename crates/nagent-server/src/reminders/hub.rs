//! Server→browser push hub (consolidated plan §3.1 L1, the delivery
//! half of §2.6 item 3).
//!
//! The main server had no server→browser channel before L1: the only
//! WebSocket in the product was the STT pipeline, and it lives in the
//! external `nagent-voice-service` binary. Reminders need push — a
//! reminder that fires while the tab is open must surface as a system
//! chat bubble without the client polling — so this hub is the first
//! generic per-user push channel. It is deliberately event-agnostic:
//! [`ServerEvent`] is the only vocabulary, and future subsystems (run
//! notifications, §2.6 item 3) broadcast through the same hub.
//!
//! ## Shape
//!
//! One `mpsc::unbounded_channel` per connected browser tab, keyed by
//! user id (a user may have several tabs open; every tab receives
//! every event). [`EventHub::broadcast`] fans an event out to every
//! live channel of one user and prunes senders whose receiver has
//! been dropped (tab closed) in the same pass. There is no queueing
//! beyond the channel buffer: a reminder that fires while the user has
//! NO connection is not lost — the `reminders` table keeps the row
//! `fired` + undelivered and the `/api/events` connect handler pushes
//! the catch-up set (see `routes::ws_events_handler`).
//!
//! ## Concurrency
//!
//! `std::sync::Mutex` over the connection map: the critical section is
//! a `HashMap` push/retain, never awaited. Broadcast happens under the
//! same lock but only enqueues into each channel (unbounded,
//! non-blocking), so no task can hold the lock across an `.await`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::mpsc;
use uuid::Uuid;

/// One server→browser event. The wire shape is
/// `{"type": "<snake_case>", …}` — the client dispatches on `type`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// A persisted reminder reached its `fire_at` and was claimed by
    /// the supervisor. `fire_at` is the fixed-width RFC 3339 UTC
    /// string the `reminders` table stores.
    ReminderDue {
        id: Uuid,
        message: String,
        fire_at: String,
    },
    /// An in-memory timer reached its `fire_at` (consolidated plan
    /// §3.1: timers are ephemeral in v1).
    TimerDue {
        id: Uuid,
        message: String,
        fire_at: String,
    },
    /// L2 daily brief (plan `1797365547598`, consolidated §3.5): a
    /// scheduled blueprint run with `report = "chat_session"` just
    /// posted its report into the user's latest chat session. `body`
    /// is the posted report (already capped); the client fires a
    /// browser notification and shows a view-only bubble when
    /// `session_id` is the open session. The durable copy is the chat
    /// message — this push is ephemeral (no notification inbox in v1).
    ScheduleReport {
        run_id: Uuid,
        task: String,
        session_id: Uuid,
        body: String,
    },
    /// A spec-first-loop stage changed (plan 1797495944528, HL6): the
    /// chat renders / resolves the gate card for `spec_id`, fires a
    /// browser notification, and auto-switches the targeted session to
    /// Plan mode while a gate is open (`*_review` stages). Best-effort
    /// like [`ServerEvent::ScheduleReport`] — the durable record is the
    /// `specs` row.
    SpecStage {
        spec_id: Uuid,
        session_id: Uuid,
        stage: String,
        title: String,
    },
}

/// Per-user fan-out hub. Clone the `Arc` freely — every subsystem
/// that wants to push (today: the reminders supervisor; tomorrow: run
/// notifications) holds the same hub.
#[derive(Clone, Default)]
pub struct EventHub {
    inner: Arc<Mutex<HashMap<Uuid, Vec<mpsc::UnboundedSender<ServerEvent>>>>>,
}

impl std::fmt::Debug for EventHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventHub")
            .field("users", &self.inner.lock().map(|m| m.len()).unwrap_or(0))
            .finish()
    }
}

impl EventHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one browser tab. Returns the receiving end the
    /// `/api/events` handler drains into the WebSocket. The entry is
    /// pruned automatically when the receiver is dropped (tab closed,
    /// page navigated away) — the next broadcast or
    /// `connection_count` call removes the dead sender.
    pub fn subscribe(&self, user_id: Uuid) -> mpsc::UnboundedReceiver<ServerEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.inner
            .lock()
            .expect("event hub lock poisoned")
            .entry(user_id)
            .or_default()
            .push(tx);
        rx
    }

    /// Fan one event out to every live connection of `user_id`.
    /// Returns the number of connections the event reached (0 = the
    /// user has no tab open — the caller keeps the row undelivered for
    /// the connect-time catch-up). Dead senders are pruned in the same
    /// pass; a user whose last tab closed leaves no map entry behind.
    pub fn broadcast(&self, user_id: Uuid, event: &ServerEvent) -> usize {
        let mut map = self.inner.lock().expect("event hub lock poisoned");
        let Some(senders) = map.get_mut(&user_id) else {
            return 0;
        };
        let mut reached = 0usize;
        senders.retain(|tx| {
            if tx.send(event.clone()).is_ok() {
                reached += 1;
                true
            } else {
                false
            }
        });
        if senders.is_empty() {
            map.remove(&user_id);
        }
        reached
    }

    /// Number of live connections of one user (0 when none). Used by
    /// the tests and by future admission logic. Dead senders are
    /// pruned in the same pass so the count does not drift upward
    /// between broadcasts.
    pub fn connection_count(&self, user_id: Uuid) -> usize {
        let mut map = self.inner.lock().expect("event hub lock poisoned");
        let Some(senders) = map.get_mut(&user_id) else {
            return 0;
        };
        senders.retain(|tx| !tx.is_closed());
        if senders.is_empty() {
            map.remove(&user_id);
            0
        } else {
            senders.len()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_reaches_every_tab_of_a_user() {
        let hub = EventHub::new();
        let user = Uuid::new_v4();
        let mut rx_a = hub.subscribe(user);
        let mut rx_b = hub.subscribe(user);
        assert_eq!(hub.connection_count(user), 2);

        let event = ServerEvent::ReminderDue {
            id: Uuid::new_v4(),
            message: "call Alice".to_string(),
            fire_at: "2026-12-15T17:00:00.000Z".to_string(),
        };
        assert_eq!(hub.broadcast(user, &event), 2);

        // Both receivers got the same event.
        let got_a = rx_a.try_recv().expect("tab A");
        let got_b = rx_b.try_recv().expect("tab B");
        match (got_a, got_b) {
            (
                ServerEvent::ReminderDue {
                    id: id_a, message, ..
                },
                ServerEvent::ReminderDue {
                    id: id_b,
                    message: msg_b,
                    ..
                },
            ) => {
                assert_eq!(id_a, id_b);
                assert_eq!(message, "call Alice");
                assert_eq!(msg_b, "call Alice");
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn broadcast_to_unknown_user_reaches_nobody() {
        let hub = EventHub::new();
        let event = ServerEvent::TimerDue {
            id: Uuid::new_v4(),
            message: "pasta".to_string(),
            fire_at: "2026-12-15T17:00:00.000Z".to_string(),
        };
        assert_eq!(hub.broadcast(Uuid::new_v4(), &event), 0);
    }

    #[tokio::test]
    async fn dropped_receiver_is_pruned() {
        let hub = EventHub::new();
        let user = Uuid::new_v4();
        let rx = hub.subscribe(user);
        assert_eq!(hub.connection_count(user), 1);
        drop(rx);
        // The dead sender is pruned on the next count / broadcast.
        assert_eq!(hub.connection_count(user), 0);
        let event = ServerEvent::TimerDue {
            id: Uuid::new_v4(),
            message: "x".to_string(),
            fire_at: "2026-12-15T17:00:00.000Z".to_string(),
        };
        assert_eq!(hub.broadcast(user, &event), 0);
    }

    #[test]
    fn users_do_not_see_each_others_events() {
        let hub = EventHub::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let mut rx_bob = hub.subscribe(bob);
        let event = ServerEvent::ReminderDue {
            id: Uuid::new_v4(),
            message: "alice only".to_string(),
            fire_at: "2026-12-15T17:00:00.000Z".to_string(),
        };
        assert_eq!(hub.broadcast(alice, &event), 0);
        assert!(rx_bob.try_recv().is_err());
    }
}

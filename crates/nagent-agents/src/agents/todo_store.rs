//! In-memory per-session todo store (consolidated plan P1-8, plan
//! `.kilo/plans/1797333400000-todo-write-task-progress.md` §3.2).
//!
//! Deliberately NOT feature-gated (unlike the `todo_write` agent in
//! [`crate::agents::todo_write`]): the server builds one store per
//! process unconditionally in `app::build_app` — the `LlmState` field
//! and the `build_registry` parameter reference this type in every
//! feature configuration — while the `todo-write-agent` feature gates
//! only the agent that consumes it. The store is pure data + map
//! logic (no agent deps), so keeping it always compiled is free.
//!
//! Shape and lifetime mirror the server-side `DiscoveredTools`:
//! `Arc<Mutex<HashMap<Key, SessionTodos>>>` + a FIFO eviction deque
//! capped at [`MAX_SESSIONS`], so a long-lived server cannot grow
//! unbounded. No DB, no migration, no encryption — the content is
//! ephemeral model-authored working state, not a user secret (if a
//! v2 adds persistence, the AGENTS.md §6 redaction scan applies on
//! write, mirroring PM1). `clear_session` exists for a future
//! session-delete hook (not wired in v1).
//!
//! ## The key is `(user_id, session_id)`, not the session id alone
//!
//! The chat session id arrives from the client (`X-Chat-Session-Id`)
//! and the tool loop threads it into `UserContext` WITHOUT a
//! database round-trip (the message-persistence path verifies the
//! binding separately and only warns on mismatch). An in-memory store
//! keyed by the bare session id would therefore let user B replay
//! user A's session header and read (or overwrite) A's checklist —
//! and the compaction re-injection would surface A's list inside B's
//! request. Keying by the authenticated `(user_id, session_id)` pair
//! makes that leak structurally impossible, mirroring the database
//! layer's `for_user` scoping posture.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Maximum number of checklist items per call (Claude `TodoWrite`
/// shape, plan §3.1).
pub const MAX_ITEMS: usize = 20;

/// Maximum `content` length per item (characters).
pub const MAX_CONTENT_CHARS: usize = 280;

/// FIFO eviction cap: the store never keeps more than this many
/// sessions' lists, so a long-lived server cannot grow unbounded.
pub const MAX_SESSIONS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    High,
    Medium,
    Low,
}

impl TodoPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            TodoPriority::High => "high",
            TodoPriority::Medium => "medium",
            TodoPriority::Low => "low",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    pub priority: TodoPriority,
}

#[derive(Debug, Clone, Default)]
pub struct SessionTodos {
    pub items: Vec<TodoItem>,
    pub updated_at: DateTime<Utc>,
}

/// In-memory per-session todo store. Cheap to clone (`Arc` inside);
/// the sync mutex is enough — every operation is a handful of map
/// insertions, microseconds.
/// Store key: the authenticated user + the chat session. See the
/// module docs for why the user id is part of the key.
pub type TodoKey = (Uuid, Uuid);

#[derive(Clone, Default)]
pub struct TodoStore {
    inner: Arc<Mutex<HashMap<TodoKey, SessionTodos>>>,
    /// First-written-first-evicted order (the plan's FIFO cap).
    order: Arc<Mutex<VecDeque<TodoKey>>>,
}

impl std::fmt::Debug for TodoStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.inner.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("TodoStore").field("sessions", &n).finish()
    }
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Full-replacement write for one `(user, session)` pair.
    /// Evicts the oldest entry when the FIFO cap is exceeded.
    pub fn write(&self, user_id: Uuid, session: Uuid, items: Vec<TodoItem>) -> SessionTodos {
        let key = (user_id, session);
        let entry = SessionTodos {
            items,
            updated_at: Utc::now(),
        };
        {
            let mut map = self.inner.lock().expect("todo store poisoned");
            map.insert(key, entry.clone());
        }
        {
            let mut order = self.order.lock().expect("todo store order poisoned");
            if !order.contains(&key) {
                order.push_back(key);
            }
            while order.len() > MAX_SESSIONS {
                if let Some(evicted) = order.pop_front() {
                    let mut map = self.inner.lock().expect("todo store poisoned");
                    map.remove(&evicted);
                }
            }
        }
        entry
    }

    /// The `(user, session)` pair's current list (`None` when it
    /// never wrote one — including after an eviction, and for ANY
    /// other user's session id: the key mismatch is the isolation).
    pub fn read(&self, user_id: Uuid, session: Uuid) -> Option<SessionTodos> {
        self.inner
            .lock()
            .expect("todo store poisoned")
            .get(&(user_id, session))
            .cloned()
    }

    /// Drop one `(user, session)` pair's list (future session-delete
    /// hook; not wired in v1).
    pub fn clear_session(&self, user_id: Uuid, session: Uuid) {
        let key = (user_id, session);
        self.inner.lock().expect("todo store poisoned").remove(&key);
        self.order
            .lock()
            .expect("todo store order poisoned")
            .retain(|k| *k != key);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("todo store poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(content: &str) -> TodoItem {
        TodoItem {
            content: content.to_string(),
            status: TodoStatus::Pending,
            priority: TodoPriority::Low,
        }
    }

    #[test]
    fn write_read_round_trip() {
        let store = TodoStore::new();
        let user = Uuid::new_v4();
        let sid = Uuid::new_v4();
        let entry = store.write(user, sid, vec![item("a"), item("b")]);
        assert_eq!(entry.items.len(), 2);
        let read = store.read(user, sid).expect("read");
        assert_eq!(read.items.len(), 2);
        assert_eq!(read.items[0].content, "a");
        assert!(store.read(Uuid::new_v4(), sid).is_none());
    }

    #[test]
    fn full_replacement_overwrites() {
        let store = TodoStore::new();
        let user = Uuid::new_v4();
        let sid = Uuid::new_v4();
        store.write(user, sid, vec![item("old1"), item("old2"), item("old3")]);
        store.write(user, sid, vec![item("new")]);
        assert_eq!(store.read(user, sid).unwrap().items.len(), 1);
    }

    #[test]
    fn sessions_are_isolated() {
        let store = TodoStore::new();
        let user = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        store.write(user, a, vec![item("a list")]);
        assert!(store.read(user, b).is_none());
        assert_eq!(store.read(user, a).unwrap().items[0].content, "a list");
    }

    #[test]
    fn users_cannot_reach_each_others_lists_via_a_shared_session_id() {
        // The session id arrives from the client header and the tool
        // loop threads it without a DB round-trip; the user id in the
        // key is what stops user B replaying user A's header.
        let store = TodoStore::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let sid = Uuid::new_v4();
        store.write(alice, sid, vec![item("alice secret")]);
        assert!(
            store.read(bob, sid).is_none(),
            "bob replaying alice's session header must not see her list"
        );
        // …and bob writing the same header entry cannot clobber it.
        store.write(bob, sid, vec![item("bob list")]);
        assert_eq!(
            store.read(alice, sid).unwrap().items[0].content,
            "alice secret"
        );
        assert_eq!(store.read(bob, sid).unwrap().items[0].content, "bob list");
    }

    #[test]
    fn fifo_eviction_at_the_cap() {
        let store = TodoStore::new();
        let user = Uuid::new_v4();
        let first = Uuid::new_v4();
        store.write(user, first, vec![item("oldest")]);
        for _ in 0..MAX_SESSIONS {
            store.write(user, Uuid::new_v4(), vec![item("new")]);
        }
        assert_eq!(store.len(), MAX_SESSIONS);
        assert!(
            store.read(user, first).is_none(),
            "oldest entry evicted first"
        );
    }

    #[test]
    fn clear_session_drops_one_list() {
        let store = TodoStore::new();
        let user = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        store.write(user, a, vec![item("x")]);
        store.write(user, b, vec![item("y")]);
        store.clear_session(user, a);
        assert!(store.read(user, a).is_none());
        assert!(store.read(user, b).is_some());
        assert_eq!(store.len(), 1);
    }
}

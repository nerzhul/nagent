//! `reminders` — the L1 reminders + timers + activity-center
//! subsystem (consolidated plan §3.1).
//!
//! One-shot notifications the LLM sets through the `reminder_*` /
//! `timer_*` chat agents: at `fire_at` the user's browser receives a
//! system chat bubble ("⏰ reminder: …"), a browser notification (when
//! the user enabled them in Settings → Notifications) and TTS (when
//! "Read aloud" is on). The activity center (the `/api/reminders*` +
//! `/api/timers*` routes) lists and cancels the live items.
//!
//! Two stores, one delivery channel:
//!
//! - **reminders** are persisted rows (migration `0041`,
//!   [`nagent_db::reminders`]) — they survive restarts and session
//!   switches;
//! - **timers** are in-memory entries ([`timer_store::TimerStore`]) —
//!   the plan keeps them ephemeral for v1 ("the user is on the same
//!   browser"); a restart drops them;
//! - both are dispatched by [`supervisor`] (one tick every
//!   `[reminders].tick_secs`, claim-at-dispatch semantics) over the
//!   [`hub::EventHub`] server→browser WebSocket channel
//!   (`GET /api/events`).
//!
//! [`RemindersState`] implements the agents-layer [`ReminderSource`]
//! and [`TimerSource`] capabilities, so the tool loop threads this one
//! state into every chat-session `UserContext` (same pattern as the
//! memory / skills sources). The subsystem is wired only when
//! `[reminders].enabled = true` AND the auth DB is reachable —
//! otherwise `AppState.reminders` is `None`, the routes stay
//! unmounted, no supervisor runs, and the six agents fail closed.

pub mod hub;
pub mod routes;
pub mod supervisor;
pub mod timer_store;

use std::sync::Arc;

use async_trait::async_trait;

use nagent_agents::agents::{AgentError, ReminderItem, ReminderSource, TimerItem, TimerSource};
use nagent_db::types::NewReminder;

use crate::config::RemindersConfig;

/// Sub-state for the reminders subsystem. `None` on `AppState` when
/// `[reminders].enabled = false` or there is no auth DB (reminders are
/// per-user rows).
#[derive(Clone)]
pub struct RemindersState {
    pub store: nagent_db::Db,
    /// In-memory timers (v1: ephemeral by design — see the module
    /// docs). Shared with the supervisor + the `/api/timers*` routes.
    pub timers: Arc<timer_store::TimerStore>,
    /// Server→browser push channel. Shared with the `/api/events`
    /// WebSocket handler; future subsystems (run notifications,
    /// §2.6 item 3) broadcast through the same hub.
    pub hub: Arc<hub::EventHub>,
    pub cfg: RemindersConfig,
}

impl std::fmt::Debug for RemindersState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemindersState")
            .field("store", &"<nagent_db::Db>")
            .field("timers", &self.timers)
            .field("hub", &self.hub)
            .field("cfg", &self.cfg)
            .finish()
    }
}

/// Build the reminders state. Returns `None` when the subsystem is
/// disabled (the routes stay unmounted, no supervisor is spawned, and
/// the agents fail closed through the unwired sources).
pub fn build_reminders_state(
    cfg: &RemindersConfig,
    store: nagent_db::Db,
) -> Option<RemindersState> {
    if !cfg.enabled {
        return None;
    }
    Some(RemindersState {
        store,
        timers: Arc::new(timer_store::TimerStore::new()),
        hub: Arc::new(hub::EventHub::new()),
        cfg: cfg.clone(),
    })
}

/// Spawn the boot supervisor loop. Called once from `app::build_app`
/// (same pattern as the scheduler supervisor); the loop never returns.
pub fn start_supervisor(state: RemindersState) {
    tokio::spawn(supervisor::run_supervisor(state));
}

/// Message-length cap enforced by the agents AND re-checked here
/// (defence in depth: the adapter is the last line before the DB).
const MAX_MESSAGE_CHARS: usize = 500;

#[async_trait]
impl ReminderSource for RemindersState {
    async fn set(
        &self,
        user_id: uuid::Uuid,
        message: &str,
        fire_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<ReminderItem, AgentError> {
        let message = message.trim();
        if message.is_empty() || message.chars().count() > MAX_MESSAGE_CHARS {
            return Err(AgentError::AgentFailed(format!(
                "message must be 1-{MAX_MESSAGE_CHARS} characters"
            )));
        }
        // Per-user pending cap — the rails against a runaway (or
        // prompt-injected) model. Each reminder fires once and
        // disappears, so the live set stays small in practice.
        let pending = self
            .store
            .for_user(user_id)
            .reminders()
            .count_pending()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("reminders: {e}")))?;
        if pending >= self.cfg.max_pending_per_user.max(0) {
            return Err(AgentError::AgentFailed(format!(
                "reminder limit reached ({} pending reminders per user) — \
                 cancel one or wait for it to fire",
                self.cfg.max_pending_per_user
            )));
        }
        let row = self
            .store
            .for_user(user_id)
            .reminders()
            .create(NewReminder {
                message: message.to_string(),
                fire_at,
            })
            .await
            .map_err(|e| AgentError::AgentFailed(format!("reminders: {e}")))?;
        Ok(ReminderItem {
            id: row.id,
            message: row.message,
            fire_at: row.fire_at,
            status: row.status,
            created_at: row.created_at,
            fired_at: row.fired_at,
        })
    }

    async fn list(
        &self,
        user_id: uuid::Uuid,
        include_cancelled: bool,
    ) -> Result<Vec<ReminderItem>, AgentError> {
        let rows = self
            .store
            .for_user(user_id)
            .reminders()
            .list(include_cancelled)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("reminders: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| ReminderItem {
                id: r.id,
                message: r.message,
                fire_at: r.fire_at,
                status: r.status,
                created_at: r.created_at,
                fired_at: r.fired_at,
            })
            .collect())
    }

    async fn cancel(&self, user_id: uuid::Uuid, id: uuid::Uuid) -> Result<bool, AgentError> {
        let n = self
            .store
            .for_user(user_id)
            .reminders()
            .cancel(id)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("reminders: {e}")))?;
        Ok(n > 0)
    }
}

#[async_trait]
impl TimerSource for RemindersState {
    async fn set(
        &self,
        user_id: uuid::Uuid,
        message: &str,
        fire_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<TimerItem, AgentError> {
        let message = message.trim();
        if message.is_empty() || message.chars().count() > MAX_MESSAGE_CHARS {
            return Err(AgentError::AgentFailed(format!(
                "message must be 1-{MAX_MESSAGE_CHARS} characters"
            )));
        }
        let entry = self
            .timers
            .insert(user_id, message, fire_at, self.cfg.max_timers_per_user)
            .map_err(|e| AgentError::AgentFailed(e.0))?;
        Ok(entry.to_item())
    }

    async fn list(&self, user_id: uuid::Uuid) -> Result<Vec<TimerItem>, AgentError> {
        Ok(self
            .timers
            .list_user(user_id)
            .iter()
            .map(|t| t.to_item())
            .collect())
    }

    async fn cancel(&self, user_id: uuid::Uuid, id: uuid::Uuid) -> Result<bool, AgentError> {
        Ok(self.timers.remove(user_id, id))
    }
}

//! `notifications` — the unified notification center (N7).
//!
//! One persisted row per notification the server owes the user: a
//! fired reminder (`kind = "reminder"`) and a scheduled-run chat
//! report (`kind = "schedule_report"`) in v1 — the two events that
//! already broadcast through the [`crate::reminders::hub::EventHub`].
//! The write paths (the reminders supervisor, the schedule report
//! delivery) insert the row best-effort at broadcast time; the bell
//! panel reads it through [`routes`].
//!
//! The subsystem is wired only when the auth DB is reachable — the
//! rows are per-user — otherwise `AppState.notifications` is `None`
//! and the routes stay unmounted.

pub mod routes;

/// Sub-state for the notification center. `None` on `AppState` when
/// there is no auth DB (notifications are per-user rows).
#[derive(Clone)]
pub struct NotificationsState {
    pub store: nagent_db::Db,
}

impl std::fmt::Debug for NotificationsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationsState")
            .field("store", &"<nagent_db::Db>")
            .finish()
    }
}

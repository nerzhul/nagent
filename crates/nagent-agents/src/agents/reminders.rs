//! Six reminder / timer chat agents (consolidated plan §3.1 L1 —
//! reminders + timers + activity center).
//!
//! - `reminder_set` — persist one reminder (migration 0041) that the
//!   boot supervisor fires at `fire_at`: the user's browser gets a
//!   system chat bubble ("⏰ reminder: …"), a browser notification
//!   (when enabled) and TTS (when enabled). Reminders survive
//!   restarts and session switches.
//! - `reminder_list` — the user's live reminders (pending + fired),
//!   for "what did I ask you to remind me about?".
//! - `reminder_cancel` — remove one pending reminder by id.
//! - `timer_set` / `timer_list` / `timer_cancel` — the same trio over
//!   the in-memory timer store. Timers are deliberately ephemeral in
//!   v1 (consolidated plan §3.1: "in-memory server-side for v1 — the
//!   user is on the same browser"): a server restart drops them, so
//!   anything the user needs to survive a restart is a `reminder_set`.
//!
//! The agents reach the stores through the [`ReminderSource`] /
//! [`TimerSource`] capabilities on [`UserContext`]; both are wired
//! server-side only when `[reminders].enabled = true` AND an auth DB
//! is reachable, and fail closed otherwise (same posture as the
//! `memory_*` agents).
//!
//! ## Confirmation policy
//!
//! All six override the trait default to [`ConfirmationDecision::Allow`].
//! Rationale: a reminder is ephemeral (it fires once and is gone),
//! trivially reversible (`reminder_cancel`), always originates from
//! the user's own chat message, and is bounded server-side by a
//! per-user pending cap + message-length cap. Gating every
//! "remind me in ten minutes" behind an approval click would break
//! the canonical voice-assistant expectation the plan targets. This
//! differs from `memory_store` (permanent PII, needs a click) and
//! from `memory_forget` (destructive on durable data).

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agents::{
    Agent, AgentError, ConfirmationDecision, ReminderItem, TimerItem, UserContext,
};

/// Maximum message length the agents accept. The server-side adapter
/// enforces the same cap (defence in depth: a malicious or buggy
/// caller must not be able to store a megabyte "reminder").
pub const MAX_MESSAGE_CHARS: usize = 500;

const REMINDERS_NOT_WIRED: &str =
    "reminders are not available in this context (the subsystem is disabled)";

fn reminders_unavailable(ctx: &UserContext) -> AgentError {
    if ctx.reminders().is_none() && ctx.timers().is_none() {
        AgentError::AgentFailed(REMINDERS_NOT_WIRED.to_string())
    } else {
        AgentError::AgentFailed("reminders: source not wired in this context".to_string())
    }
}

/// Validate + trim the `message` argument shared by `reminder_set` /
/// `timer_set`. Returns the cleaned message or a clear tool error.
fn parse_message(args: &Value) -> Result<String, AgentError> {
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| AgentError::AgentFailed("message must be a non-empty string".to_string()))?
        .to_string();
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(AgentError::AgentFailed(format!(
            "message too long (max {MAX_MESSAGE_CHARS} characters)"
        )));
    }
    Ok(message)
}

/// Parse + validate the `fire_at` argument shared by `reminder_set` /
/// `timer_set`. RFC 3339 with an explicit offset only ("…Z" or
/// "…+01:00"): a naive local timestamp would be interpreted against
/// an unknown timezone (v1 stores no per-user timezone), so the
/// error tells the model to resolve the offset first (e.g. via
/// `get_datetime`). Past timestamps are refused — a reminder that
/// fires "yesterday" is always a model mistake.
fn parse_fire_at(args: &Value) -> Result<chrono::DateTime<chrono::Utc>, AgentError> {
    let raw = args
        .get("fire_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::AgentFailed("fire_at must be an RFC 3339 timestamp string".to_string())
        })?;
    let fire_at = chrono::DateTime::parse_from_rfc3339(raw)
        .map_err(|_| {
            AgentError::AgentFailed(format!(
                "fire_at '{raw}' is not RFC 3339 — use an explicit UTC offset, \
                 e.g. \"2026-12-15T17:00:00Z\" or \"2026-12-15T18:00:00+01:00\" \
                 (resolve relative/local times with get_datetime first)"
            ))
        })?
        .with_timezone(&chrono::Utc);
    if fire_at <= chrono::Utc::now() {
        return Err(AgentError::AgentFailed(
            "fire_at must be in the future".to_string(),
        ));
    }
    Ok(fire_at)
}

/// Parse the `id` argument shared by the cancel agents.
fn parse_id(args: &Value, field: &str) -> Result<uuid::Uuid, AgentError> {
    let raw = args
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AgentError::AgentFailed(format!("{field} must be a uuid string")))?;
    uuid::Uuid::parse_str(raw)
        .map_err(|_| AgentError::AgentFailed(format!("{field} '{raw}' is not a valid uuid")))
}

fn reminder_json(item: &ReminderItem) -> Value {
    json!({
        "id": item.id.to_string(),
        "message": item.message,
        "fire_at": item.fire_at.to_rfc3339(),
        "status": item.status,
        "created_at": item.created_at.to_rfc3339(),
    })
}

fn timer_json(item: &TimerItem) -> Value {
    json!({
        "id": item.id.to_string(),
        "message": item.message,
        "fire_at": item.fire_at.to_rfc3339(),
        "created_at": item.created_at.to_rfc3339(),
    })
}

fn envelope(data: Value, source: &str) -> String {
    serde_json::to_string(&json!({
        "ok": true,
        "data": data,
        "source": source,
        "fetched_at": chrono::Utc::now().to_rfc3339(),
    }))
    .expect("json encode")
}

// ---------------------------------------------------------------------
// reminder_set
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct ReminderSetAgent;

impl std::fmt::Debug for ReminderSetAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReminderSetAgent").finish()
    }
}

impl Default for ReminderSetAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ReminderSetAgent {
    pub fn new() -> Self {
        Self
    }
}

// `reminder_set` output policy: the agent echoes the user's own
// reminder text; no remote-content prompt-injection surface. The
// list / cancel / timer agents echo the same session-local records.
crate::agents::agent_descriptor!(
    ReminderSetAgent,
    "reminder_set",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ReminderSetAgent::new())) }
);

#[async_trait]
impl Agent for ReminderSetAgent {
    fn name(&self) -> &str {
        "reminder_set"
    }

    fn description(&self) -> &str {
        "Set a one-shot reminder for the user: at `fire_at` the nagent UI shows a system bubble \
         with `message` (plus a browser notification / read-aloud when the user enabled them). \
         Reminders persist across sessions and server restarts; use `timer_set` for short \
         kitchen timers. `fire_at` MUST be an RFC 3339 timestamp with an explicit UTC offset \
         (e.g. \"2026-12-15T17:00:00Z\" or \"2026-12-15T18:00:00+01:00\") and must be in the \
         future — call `get_datetime` first to convert \"in 30 minutes\" or a local wall-clock \
         time into the correct timestamp. `message` is what the user sees verbatim (max 500 \
         chars), e.g. \"call Alice about the invoice\"."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "maxLength": 500,
                    "description": "The reminder text shown to the user when it fires."
                },
                "fire_at": {
                    "type": "string",
                    "description": "RFC 3339 timestamp with explicit offset, e.g. \"2026-12-15T17:00:00Z\". Must be in the future."
                }
            },
            "required": ["message", "fire_at"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // See the module docs: ephemeral + reversible + user-originated
        // + server-side caps. An approval click per "remind me" would
        // break the assistant expectation.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let message = parse_message(&args)?;
        let fire_at = parse_fire_at(&args)?;
        let source = ctx.reminders().ok_or_else(|| reminders_unavailable(ctx))?;
        let item = source.set(ctx.user_id(), &message, fire_at).await?;
        Ok(envelope(reminder_json(&item), "reminders"))
    }
}

// ---------------------------------------------------------------------
// reminder_list
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct ReminderListAgent;

impl std::fmt::Debug for ReminderListAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReminderListAgent").finish()
    }
}

impl Default for ReminderListAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ReminderListAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    ReminderListAgent,
    "reminder_list",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ReminderListAgent::new())) }
);

#[async_trait]
impl Agent for ReminderListAgent {
    fn name(&self) -> &str {
        "reminder_list"
    }

    fn description(&self) -> &str {
        "List the user's reminders (pending + already fired, oldest fire time first) so you can \
         answer \"what did I ask you to remind me about?\" or pick an id for `reminder_cancel`. \
         Optional `include_cancelled` (default false) also returns cancelled rows."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "include_cancelled": {
                    "type": "boolean",
                    "description": "Optional; default false."
                }
            },
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Read-only listing of the user's own reminders.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let include_cancelled = args
            .get("include_cancelled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let source = ctx.reminders().ok_or_else(|| reminders_unavailable(ctx))?;
        let items = source.list(ctx.user_id(), include_cancelled).await?;
        let data: Vec<Value> = items.iter().map(reminder_json).collect();
        let count = data.len();
        Ok(envelope(
            json!({ "reminders": data, "count": count }),
            "reminders",
        ))
    }
}

// ---------------------------------------------------------------------
// reminder_cancel
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct ReminderCancelAgent;

impl std::fmt::Debug for ReminderCancelAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReminderCancelAgent").finish()
    }
}

impl Default for ReminderCancelAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ReminderCancelAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    ReminderCancelAgent,
    "reminder_cancel",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ReminderCancelAgent::new())) }
);

#[async_trait]
impl Agent for ReminderCancelAgent {
    fn name(&self) -> &str {
        "reminder_cancel"
    }

    fn description(&self) -> &str {
        "Cancel one pending reminder by id (get the id from `reminder_list`). `data.cancelled` \
         is false when the id is unknown, already fired or already cancelled — all \
         indistinguishable on purpose. Setting a new reminder is always possible afterwards."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The reminder uuid (from reminder_list)."
                }
            },
            "required": ["id"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Cancelling a reminder is destructive only in the trivial
        // sense — the user can set it again in one message. Gating it
        // would punish the common "never mind, cancel that" flow.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let id = parse_id(&args, "id")?;
        let source = ctx.reminders().ok_or_else(|| reminders_unavailable(ctx))?;
        let cancelled = source.cancel(ctx.user_id(), id).await?;
        Ok(envelope(
            json!({ "id": id.to_string(), "cancelled": cancelled }),
            "reminders",
        ))
    }
}

// ---------------------------------------------------------------------
// timer_set
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct TimerSetAgent;

impl std::fmt::Debug for TimerSetAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerSetAgent").finish()
    }
}

impl Default for TimerSetAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerSetAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    TimerSetAgent,
    "timer_set",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(TimerSetAgent::new())) }
);

#[async_trait]
impl Agent for TimerSetAgent {
    fn name(&self) -> &str {
        "timer_set"
    }

    fn description(&self) -> &str {
        "Set a short timer for the user (e.g. \"timer for 12 minutes: pasta\"). Same delivery as \
         `reminder_set` (system bubble + optional notification / read-aloud) but EPHEMERAL: \
         timers live in server memory only and are lost on a server restart — use \
         `reminder_set` for anything that must survive a restart. `fire_at` rules are identical \
         (RFC 3339 with explicit offset, future only; call `get_datetime` first)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "maxLength": 500,
                    "description": "The timer text shown to the user when it fires."
                },
                "fire_at": {
                    "type": "string",
                    "description": "RFC 3339 timestamp with explicit offset. Must be in the future."
                }
            },
            "required": ["message", "fire_at"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Same rationale as `reminder_set`, plus timers are the more
        // ephemeral of the two (in-memory, restart-dropped).
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let message = parse_message(&args)?;
        let fire_at = parse_fire_at(&args)?;
        let source = ctx.timers().ok_or_else(|| reminders_unavailable(ctx))?;
        let item = source.set(ctx.user_id(), &message, fire_at).await?;
        Ok(envelope(timer_json(&item), "timers"))
    }
}

// ---------------------------------------------------------------------
// timer_list
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct TimerListAgent;

impl std::fmt::Debug for TimerListAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerListAgent").finish()
    }
}

impl Default for TimerListAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerListAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    TimerListAgent,
    "timer_list",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(TimerListAgent::new())) }
);

#[async_trait]
impl Agent for TimerListAgent {
    fn name(&self) -> &str {
        "timer_list"
    }

    fn description(&self) -> &str {
        "List the user's live timers (not yet fired, oldest first) so you can answer \"is my \
         pasta timer still running?\" or pick an id for `timer_cancel`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let _ = args;
        let source = ctx.timers().ok_or_else(|| reminders_unavailable(ctx))?;
        let items = source.list(ctx.user_id()).await?;
        let data: Vec<Value> = items.iter().map(timer_json).collect();
        let count = data.len();
        Ok(envelope(
            json!({ "timers": data, "count": count }),
            "timers",
        ))
    }
}

// ---------------------------------------------------------------------
// timer_cancel
// ---------------------------------------------------------------------

#[derive(Clone)]
pub struct TimerCancelAgent;

impl std::fmt::Debug for TimerCancelAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimerCancelAgent").finish()
    }
}

impl Default for TimerCancelAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerCancelAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    TimerCancelAgent,
    "timer_cancel",
    "reminders-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(TimerCancelAgent::new())) }
);

#[async_trait]
impl Agent for TimerCancelAgent {
    fn name(&self) -> &str {
        "timer_cancel"
    }

    fn description(&self) -> &str {
        "Cancel one live timer by id (get the id from `timer_list`). `data.cancelled` is false \
         when the id is unknown, already fired or owned by another session user."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The timer uuid (from timer_list)."
                }
            },
            "required": ["id"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let id = parse_id(&args, "id")?;
        let source = ctx.timers().ok_or_else(|| reminders_unavailable(ctx))?;
        let cancelled = source.cancel(ctx.user_id(), id).await?;
        Ok(envelope(
            json!({ "id": id.to_string(), "cancelled": cancelled }),
            "timers",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// In-memory `ReminderSource` fake: records every call so the
    /// agent tests can assert the wiring (user id scoping, argument
    /// pass-through) without a database.
    #[derive(Default)]
    struct FakeReminders {
        rows: Mutex<Vec<ReminderItem>>,
    }

    #[async_trait]
    impl crate::agents::ReminderSource for FakeReminders {
        async fn set(
            &self,
            _user_id: uuid::Uuid,
            message: &str,
            fire_at: chrono::DateTime<chrono::Utc>,
        ) -> Result<ReminderItem, AgentError> {
            let item = ReminderItem {
                id: uuid::Uuid::new_v4(),
                message: message.to_string(),
                fire_at,
                status: "pending".to_string(),
                created_at: chrono::Utc::now(),
                fired_at: None,
            };
            self.rows.lock().unwrap().push(item.clone());
            Ok(item)
        }

        async fn list(
            &self,
            _user_id: uuid::Uuid,
            include_cancelled: bool,
        ) -> Result<Vec<ReminderItem>, AgentError> {
            let rows = self.rows.lock().unwrap();
            Ok(rows
                .iter()
                .filter(|r| include_cancelled || r.status != "cancelled")
                .cloned()
                .collect())
        }

        async fn cancel(&self, _user_id: uuid::Uuid, id: uuid::Uuid) -> Result<bool, AgentError> {
            let mut rows = self.rows.lock().unwrap();
            if let Some(row) = rows
                .iter_mut()
                .find(|r| r.id == id && r.status == "pending")
            {
                row.status = "cancelled".to_string();
                return Ok(true);
            }
            Ok(false)
        }
    }

    #[derive(Default)]
    struct FakeTimers {
        rows: Mutex<Vec<TimerItem>>,
    }

    #[async_trait]
    impl crate::agents::TimerSource for FakeTimers {
        async fn set(
            &self,
            _user_id: uuid::Uuid,
            message: &str,
            fire_at: chrono::DateTime<chrono::Utc>,
        ) -> Result<TimerItem, AgentError> {
            let item = TimerItem {
                id: uuid::Uuid::new_v4(),
                message: message.to_string(),
                fire_at,
                created_at: chrono::Utc::now(),
            };
            self.rows.lock().unwrap().push(item.clone());
            Ok(item)
        }

        async fn list(&self, _user_id: uuid::Uuid) -> Result<Vec<TimerItem>, AgentError> {
            Ok(self.rows.lock().unwrap().clone())
        }

        async fn cancel(&self, _user_id: uuid::Uuid, id: uuid::Uuid) -> Result<bool, AgentError> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|r| r.id != id);
            Ok(rows.len() != before)
        }
    }

    fn wired_ctx(
        user_id: uuid::Uuid,
        reminders: Option<std::sync::Arc<dyn crate::agents::ReminderSource>>,
        timers: Option<std::sync::Arc<dyn crate::agents::TimerSource>>,
    ) -> UserContext {
        let mut ctx = UserContext::for_tests(
            user_id,
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
        );
        ctx.set_reminders(reminders);
        ctx.set_timers(timers);
        ctx
    }

    fn future_rfc3339() -> String {
        (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
    }

    #[test]
    fn confirmation_policy_is_allow_for_all_six() {
        // Pins the module-documented policy: a click per "remind me"
        // would break the assistant expectation (see module docs).
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
        );
        fn assert_allow(agent: &dyn Agent, ctx: &UserContext) {
            assert!(
                agent.requires_confirmation(ctx, &Value::Null).is_allowed(),
                "{} must be Allow",
                agent.name()
            );
        }
        assert_allow(&ReminderSetAgent::new(), &ctx);
        assert_allow(&ReminderListAgent::new(), &ctx);
        assert_allow(&ReminderCancelAgent::new(), &ctx);
        assert_allow(&TimerSetAgent::new(), &ctx);
        assert_allow(&TimerListAgent::new(), &ctx);
        assert_allow(&TimerCancelAgent::new(), &ctx);
    }

    #[test]
    fn message_validation_rejects_empty_and_overlong() {
        let err = parse_message(&json!({"message": "   "})).unwrap_err();
        assert!(err.to_string().contains("non-empty"));
        let long = "x".repeat(MAX_MESSAGE_CHARS + 1);
        let err = parse_message(&json!({"message": long})).unwrap_err();
        assert!(err.to_string().contains("too long"));
        assert_eq!(
            parse_message(&json!({"message": " call Alice "})).unwrap(),
            "call Alice"
        );
    }

    #[test]
    fn fire_at_validation_rejects_naive_past_and_garbage() {
        // Naive (no offset) is refused — the timezone is unknown in v1.
        let err = parse_fire_at(&json!({"fire_at": "2027-01-01T10:00:00"})).unwrap_err();
        assert!(err.to_string().contains("RFC 3339"));
        // Garbage.
        let err = parse_fire_at(&json!({"fire_at": "tomorrow"})).unwrap_err();
        assert!(err.to_string().contains("RFC 3339"));
        // Past (even with a valid offset).
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let err = parse_fire_at(&json!({"fire_at": past})).unwrap_err();
        assert!(err.to_string().contains("future"));
        // Missing.
        let err = parse_fire_at(&json!({})).unwrap_err();
        assert!(err.to_string().contains("RFC 3339"));
        // Happy path with an explicit offset.
        let ok = parse_fire_at(&json!({"fire_at": future_rfc3339()})).unwrap();
        assert!(ok > chrono::Utc::now());
    }

    #[tokio::test]
    async fn reminder_set_round_trip_through_fake_source() {
        let source = std::sync::Arc::new(FakeReminders::default());
        let ctx = wired_ctx(uuid::Uuid::new_v4(), Some(source.clone()), None);
        let out = ReminderSetAgent::new()
            .invoke(
                &ctx,
                json!({"message": "call Alice", "fire_at": future_rfc3339()}),
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["data"]["message"], "call Alice");
        assert_eq!(value["data"]["status"], "pending");
        assert_eq!(source.rows.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn reminder_list_and_cancel_flow() {
        let source = std::sync::Arc::new(FakeReminders::default());
        let ctx = wired_ctx(uuid::Uuid::new_v4(), Some(source.clone()), None);
        let out = ReminderSetAgent::new()
            .invoke(&ctx, json!({"message": "m", "fire_at": future_rfc3339()}))
            .await
            .unwrap();
        let id = serde_json::from_str::<Value>(&out).unwrap()["data"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let out = ReminderListAgent::new()
            .invoke(&ctx, json!({}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["count"], 1);
        assert_eq!(value["data"]["reminders"][0]["id"], id);

        let out = ReminderCancelAgent::new()
            .invoke(&ctx, json!({"id": id}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["cancelled"], true);
        // Cancelling again is a no-op, not an error.
        let out = ReminderCancelAgent::new()
            .invoke(&ctx, json!({"id": id}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["cancelled"], false);
        // The cancelled row is hidden from the default list.
        let out = ReminderListAgent::new()
            .invoke(&ctx, json!({}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["count"], 0);
        // …but visible with include_cancelled.
        let out = ReminderListAgent::new()
            .invoke(&ctx, json!({"include_cancelled": true}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["count"], 1);
    }

    #[tokio::test]
    async fn timer_set_list_cancel_flow() {
        let source = std::sync::Arc::new(FakeTimers::default());
        let ctx = wired_ctx(uuid::Uuid::new_v4(), None, Some(source));
        let out = TimerSetAgent::new()
            .invoke(
                &ctx,
                json!({"message": "pasta", "fire_at": future_rfc3339()}),
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["message"], "pasta");
        let id = value["data"]["id"].as_str().unwrap().to_string();

        let out = TimerListAgent::new().invoke(&ctx, json!({})).await.unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["count"], 1);

        let out = TimerCancelAgent::new()
            .invoke(&ctx, json!({"id": id}))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["cancelled"], true);
        let out = TimerListAgent::new().invoke(&ctx, json!({})).await.unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["count"], 0);
    }

    #[tokio::test]
    async fn agents_fail_closed_without_wired_sources() {
        let ctx = wired_ctx(uuid::Uuid::new_v4(), None, None);
        let err = ReminderSetAgent::new()
            .invoke(&ctx, json!({"message": "m", "fire_at": future_rfc3339()}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not available"));
        let err = TimerListAgent::new()
            .invoke(&ctx, json!({}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not available"));
    }

    #[tokio::test]
    async fn invalid_ids_are_rejected_before_the_source_call() {
        let source = std::sync::Arc::new(FakeReminders::default());
        let ctx = wired_ctx(uuid::Uuid::new_v4(), Some(source.clone()), None);
        let err = ReminderCancelAgent::new()
            .invoke(&ctx, json!({"id": "not-a-uuid"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("valid uuid"));
        assert!(source.rows.lock().unwrap().is_empty());
    }
}

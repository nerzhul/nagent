//! L2 daily-brief `input.*` providers.
//!
//! These are the data sources a scheduled daily brief pulls from:
//! inbox, today's calendar, GitHub notifications, upcoming reminders
//! and weather. They are dedicated `input.*` node types rather than
//! `tool.<agent>` nodes for three reasons:
//!
//! 1. **Customizable** — `resolve_task_run` merges task `params` into
//!    `input.*` node configs only; `tool.*` args are frozen in the
//!    graph.
//! 2. **Unattended** — every `github_*`/`email_*`/`caldav_*` read
//!    agent is always-`NeedsConfirmation`, so as a `tool.*` node it
//!    would park on `pending_approvals` in a headless run and the
//!    brief would never fire. `input.*` providers run ungated (the
//!    schedule the user created is the consent), matching the
//!    `input.github_pr` / `input.shortcut_story` precedent.
//! 3. **No allowlist change** — `reminder_*` / `get_weather` are not
//!    in the default `[blueprints].tool_agents` allowlist; `input.*`
//!    node types are not allowlist-gated.
//!
//! Each provider delegates to the existing agent (vault credentials,
//! host allowlists, error redaction and output projection come for
//! free) except `input.reminders`, which reads the reminders store
//! directly so it works even when the `reminders-agent` feature is
//! off. Outputs are untrusted-fenced downstream by the engine's
//! `render.rs` (every `input.*` port wraps in `<untrusted_input>`).
//!
//! Credentials never enter an error string (AGENTS.md §6) — the
//! agents redact their own errors, and these providers only add the
//! agent name to the message.

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use nagent_blueprints::{NodeOutput, RunCtx, RuntimeError};

use super::runtime::ServerRuntime;

/// Default folder for `input.email_inbox`.
const DEFAULT_EMAIL_FOLDER: &str = "INBOX";
/// Hard cap on reminder rows a single `input.reminders` node emits.
const REMINDERS_CAP: usize = 20;

/// Invoke a registered agent as an `input.*` provider — resolves the
/// agent from the registry **without** the `tool_agents` allowlist
/// (the explicit node type in the user's graph is the gate, matching
/// `input.github_pr`), builds the per-run [`UserContext`] and returns
/// the agent's JSON envelope as the node output.
///
/// An unregistered agent (its cargo feature is off) is a clean
/// `RuntimeError::Failed`, which the graph's `on_error` decides — the
/// shipped daily-brief template uses `skip`, so a missing integration
/// degrades to a missing section instead of a dead run.
async fn invoke_agent(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    agent_name: &str,
    args: Value,
) -> Result<NodeOutput, RuntimeError> {
    let agent = rt.agents.get(agent_name).ok_or_else(|| {
        RuntimeError::Failed(format!(
            "agent `{agent_name}` is not registered on this server (its feature is disabled)"
        ))
    })?;
    // Plan P1-7: the provider arguments are built from the task
    // params / node config — validate them before the agent runs so a
    // malformed param row fails as a node error instead of reaching
    // `invoke`.
    if let Err(e) = nagent_agents::validate_agent_args(agent.as_ref(), &args) {
        return Err(RuntimeError::Failed(format!("{agent_name}: {e}")));
    }
    let uctx = rt.user_ctx(ctx);
    // Agent errors are already redacted by the agents themselves
    // (AGENTS.md §6); prepend the agent name for debuggability.
    let result = agent
        .invoke(&uctx, args)
        .await
        .map_err(|e| RuntimeError::Failed(format!("{agent_name}: {e}")))?;
    Ok(NodeOutput {
        text: result,
        meta: json!({ "agent": agent_name }),
    })
}

/// `input.email_inbox` — the most recent messages of an IMAP folder.
///
/// Config: `folder` (default `INBOX`), `limit` (1-100, default 20),
/// `since_hours` (default 24; `<= 0` omits the lower bound so the
/// latest messages come back regardless of age).
pub(super) async fn email_inbox(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let folder = config
        .get("folder")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_EMAIL_FOLDER)
        .trim();
    let folder = if folder.is_empty() {
        DEFAULT_EMAIL_FOLDER
    } else {
        folder
    };
    let limit = config
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    let mut args = json!({ "folder": folder, "limit": limit });
    if let Some(hours) = config.get("since_hours").and_then(Value::as_i64)
        && hours > 0
    {
        let since = (Utc::now() - Duration::hours(hours)).to_rfc3339();
        args["since"] = json!(since);
    }
    invoke_agent(rt, ctx, "email_list_inbox", args).await
}

/// `input.caldav_today` — today's calendar events (UTC day window,
/// resolved server-side by the agent because a template has no date
/// helpers).
///
/// Config: `max_events` (1-1000, default 30).
pub(super) async fn caldav_today(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let max_events = config
        .get("max_events")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 1000) as usize;
    let args = json!({ "window": "today", "max_events": max_events });
    invoke_agent(rt, ctx, "caldav_list_events", args).await
}

/// `input.github_notifications` — the user's GitHub notification feed
/// (review requests, mentions, CI).
///
/// Config: `unread_only` (default true), `limit` (1-100, default 20),
/// `account` (optional account name / `default` / `all`).
pub(super) async fn github_notifications(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let unread_only = config
        .get("unread_only")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let limit = config
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    let mut args = json!({ "unread_only": unread_only, "limit": limit });
    if let Some(account) = config.get("account").and_then(Value::as_str) {
        let account = account.trim();
        if !account.is_empty() {
            args["account"] = json!(account);
        }
    }
    invoke_agent(rt, ctx, "github_list_notifications", args).await
}

/// `input.reminders` — upcoming (and overdue) pending reminders, read
/// straight from the reminders store so the provider works even when
/// the `reminders-agent` feature is off. Emits a compact markdown
/// list (token-efficient for the digest) rather than the agent's JSON
/// envelope.
///
/// Config: `within_hours` (default 48; the window runs from now).
pub(super) async fn reminders(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let within_hours = config
        .get("within_hours")
        .and_then(Value::as_i64)
        .unwrap_or(48)
        .max(0);
    let now = Utc::now();
    let horizon = now + Duration::hours(within_hours);
    let rows = rt
        .store
        .for_user(ctx.user_id)
        .reminders()
        .list(false)
        .await
        .map_err(|e| RuntimeError::Failed(format!("reminders read: {e}")))?;
    let mut upcoming: Vec<_> = rows
        .into_iter()
        .filter(|r| r.status == "pending" && r.fire_at <= horizon)
        .collect();
    upcoming.sort_by_key(|r| r.fire_at);
    upcoming.truncate(REMINDERS_CAP);

    let mut text = format!("# Upcoming reminders (next {within_hours}h)\n");
    if upcoming.is_empty() {
        text.push_str("(none)\n");
    } else {
        for r in &upcoming {
            let overdue = if r.fire_at < now { " (overdue)" } else { "" };
            text.push_str(&format!(
                "- {} — {}{}\n",
                r.fire_at.format("%Y-%m-%d %H:%M UTC"),
                r.message,
                overdue
            ));
        }
        text.push_str(&format!("\n(count: {})\n", upcoming.len()));
    }
    Ok(NodeOutput {
        text,
        meta: json!({ "count": upcoming.len(), "within_hours": within_hours }),
    })
}

/// `input.weather` — current conditions + forecast for a location.
///
/// Config: `location` (required — city name, `lat,lon`, postal code or
/// IATA; an empty location skips gracefully so the default install
/// does not spam a warning on every run until the user sets it via
/// task params), `days` (1-14, default 1).
pub(super) async fn weather(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let location = config
        .get("location")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if location.is_empty() {
        return Ok(NodeOutput {
            text: String::new(),
            meta: json!({ "skipped": true, "reason": "no location configured" }),
        });
    }
    let days = config
        .get("days")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 14) as u32;
    let args = json!({ "location": location, "days": days });
    invoke_agent(rt, ctx, "get_weather", args).await
}

/// The `input.*` provider table used by [`super::runtime::ServerRuntime`]'s
/// `run_input` dispatch and `extra_node_descriptors`. Each entry is
/// `(provider_suffix, descriptor_hint, schema, fn)`.
pub(super) struct InputSpec {
    pub provider: &'static str,
    pub hint: &'static str,
    pub schema: Value,
}

/// Descriptors + hints for the five L2 providers, in palette order.
pub(super) fn specs() -> Vec<InputSpec> {
    vec![
        InputSpec {
            provider: "email_inbox",
            hint: "Read recent email from an IMAP folder (vault `email_imap`)",
            schema: json!({
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Mailbox folder. Default `INBOX`." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max messages. Default 20." },
                    "since_hours": { "type": "integer", "description": "Only messages newer than N hours. Default 24; <= 0 disables." },
                },
            }),
        },
        InputSpec {
            provider: "caldav_today",
            hint: "List today's CalDAV events (vault `caldav`)",
            schema: json!({
                "type": "object",
                "properties": {
                    "max_events": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Max events. Default 30." },
                },
            }),
        },
        InputSpec {
            provider: "github_notifications",
            hint: "List GitHub notifications (review requests, mentions, CI)",
            schema: json!({
                "type": "object",
                "properties": {
                    "unread_only": { "type": "boolean", "description": "Only unread. Default true." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Max notifications. Default 20." },
                    "account": { "type": "string", "description": "Account name, `default` or `all`." },
                },
            }),
        },
        InputSpec {
            provider: "reminders",
            hint: "List upcoming reminders from the reminders store",
            schema: json!({
                "type": "object",
                "properties": {
                    "within_hours": { "type": "integer", "description": "Look-ahead window in hours. Default 48." },
                },
            }),
        },
        InputSpec {
            provider: "weather",
            hint: "Current weather + forecast (needs WEATHER_API_KEY; set `location` via task params)",
            schema: json!({
                "type": "object",
                "properties": {
                    "location": { "type": "string", "description": "City, `lat,lon`, postal code or IATA. Required." },
                    "days": { "type": "integer", "minimum": 1, "maximum": 14, "description": "Forecast days. Default 1." },
                },
                "required": ["location"],
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_cover_the_five_l2_providers() {
        let specs = specs();
        let providers: Vec<_> = specs.iter().map(|s| s.provider).collect();
        assert_eq!(
            providers,
            vec![
                "email_inbox",
                "caldav_today",
                "github_notifications",
                "reminders",
                "weather",
            ]
        );
        for s in &specs {
            assert_eq!(s.schema["type"], "object");
            assert!(!s.hint.is_empty());
        }
    }

    #[test]
    fn weather_schema_requires_location() {
        let specs = specs();
        let weather = specs.iter().find(|s| s.provider == "weather").unwrap();
        assert_eq!(weather.schema["required"], json!(["location"]));
    }
}

//! `caldav_list_events` agent — list VEVENTs in a calendar
//! between two timestamps.
//!
//! The per-user calendar collection URL is stored in the
//! per-user vault under the `caldav` service id (`url`,
//! `username`, `password`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use url::Url;

use crate::CalDavAgentConfig;
use crate::agents::caldav::{
    BasicAuth, CalDavClient, build_calendar_query_body, build_egress,
    extract_events_from_multistatus,
};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

#[derive(Clone)]
pub struct ListEventsAgent {
    cfg: CalDavAgentConfig,
}

impl std::fmt::Debug for ListEventsAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListEventsAgent")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl ListEventsAgent {
    pub fn new(cfg: CalDavAgentConfig) -> Self {
        Self { cfg }
    }

    async fn build_client(
        &self,
        ctx: &UserContext,
        calendar_url: &str,
    ) -> Result<CalDavClient, AgentError> {
        let url_secret = ctx
            .secret("caldav", "url")
            .await?
            .ok_or_else(|| missing_field("url"))?;
        let username = ctx
            .secret("caldav", "username")
            .await?
            .ok_or_else(|| missing_field("username"))?;
        let password = ctx
            .secret("caldav", "password")
            .await?
            .ok_or_else(|| missing_field("password"))?;
        use secrecy::ExposeSecret;
        let principal = Url::parse(url_secret.expose_secret())
            .map_err(|e| AgentError::InvalidArguments(format!("stored caldav url: {e}")))?;
        // Cross-check the LLM-supplied calendar_url: when set,
        // it must point at the same server (same scheme + host +
        // port) as the stored `url` so a misconfigured vault
        // cannot be coerced into reaching a third-party host —
        // and so the per-user Basic credentials are never sent
        // to a different port on the same host (the egress
        // allowlist is host-based and does not constrain ports).
        if !calendar_url.is_empty() {
            let llm = Url::parse(calendar_url)
                .map_err(|e| AgentError::InvalidArguments(format!("calendar_url: {e}")))?;
            if llm.scheme() != principal.scheme()
                || llm.host_str() != principal.host_str()
                || llm.port_or_known_default() != principal.port_or_known_default()
            {
                return Err(AgentError::InvalidArguments(
                    "calendar_url host does not match the configured CalDAV server".into(),
                ));
            }
        }
        Ok(CalDavClient::new(
            build_egress(&self.cfg),
            principal,
            BasicAuth {
                username: username.expose_secret().to_string(),
                password: password.expose_secret().to_string(),
            },
        ))
    }
}

fn missing_field(field: &str) -> AgentError {
    AgentError::AgentFailed(format!(
        "caldav credentials are not configured: set the `{field}` field in the Integrations page"
    ))
}

crate::agents::agent_descriptor!(
    ListEventsAgent,
    "caldav_list_events",
    "caldav-agent",
    |cfgs, _pool| { Ok(Box::new(ListEventsAgent::new(cfgs.caldav.clone(),))) }
);

#[async_trait]
impl Agent for ListEventsAgent {
    fn name(&self) -> &str {
        "caldav_list_events"
    }

    fn description(&self) -> &str {
        "List events from the user's CalDAV calendar in a time range. Returns JSON with `events[]` \
         (uid, summary, start, end, description?, location?, rrule?). Accepts RFC 3339 `start` and \
         `end` timestamps and an optional `calendar_url` override (defaults to the one stored in \
         the user's CalDAV connector config). The LLM must ask the user to confirm before this \
         call runs (the agent refuses on the first invocation in a turn) — calendar contents are \
         sensitive and the user expects a per-call gate. Re-invoke `caldav_list_events` with the \
         same arguments on the next turn to proceed; the second invocation runs the read. \
         Pass `\"window\": \"today\"` instead of `start`/`end` to list the current UTC day's \
         events. To modify or cancel an existing event, use `caldav_update_event` / \
         `caldav_delete_event`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "start": {
                    "type": "string",
                    "format": "date-time",
                    "description": "Inclusive start of the time range (RFC 3339 / ISO 8601, UTC). Required unless `window` is set."
                },
                "end": {
                    "type": "string",
                    "format": "date-time",
                    "description": "Exclusive end of the time range (RFC 3339, UTC). Required unless `window` is set."
                },
                "window": {
                    "type": "string",
                    "enum": ["today"],
                    "description": "Relative window instead of explicit `start`/`end`: `\"today\"` resolves server-side to the current UTC day (00:00:00Z inclusive, next midnight exclusive). Cannot be combined with `start`/`end`."
                },
                "calendar_url": {
                    "type": "string",
                    "description": "Optional override for the calendar collection URL. Must point at the same CalDAV server as the stored `url`. Defaults to the saved `url`."
                },
                "max_events": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 1000,
                    "description": "Override the server-wide cap on returned events for this call."
                }
            },
            "required": [],
            "additionalProperties": false,
        })
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Calendar contents are sensitive: even read access
        // hits a third-party service with the user's
        // credentials and exposes event titles, locations,
        // attendees. Every call in the session requires a
        // fresh user click on the inline approval card —
        // there is no same-turn re-call shortcut any more.

        // The user can still opt into
        // a session-wide "Toujours pour cette session" for
        // this tool, which the tool loop's `force_allow`
        // bypass consults before calling this method.
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`{name}` reads the user's CalDAV calendar. Calendar contents are \
                 sensitive (event titles, locations, descriptions). The user must \
                 explicitly confirm the read in chat before this call runs. Wait for \
                 the user to click \"Autoriser\" in the chat UI; the tool will execute \
                 on their next message and you will see its result then.",
                name = self.name(),
            ),
        }
    }

    fn untrusted_output(&self) -> bool {
        // Event summaries + descriptions come from a remote
        // CalDAV server the LLM does not own. The
        // untrusted-input fence in the tool loop wraps the
        // result before the next round.
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_args(&args)?;
        let client = self.build_client(ctx, &req.calendar_url).await?;
        let calendar_url = if req.calendar_url.is_empty() {
            // Use the stored `url` directly (it's the calendar
            // collection the user picked during setup).
            client.principal.as_str().to_string()
        } else {
            req.calendar_url.clone()
        };
        let body = build_calendar_query_body(req.start, req.end);
        let bytes = client.report(&calendar_url, &body).await?;
        let mut events = extract_events_from_multistatus(
            std::str::from_utf8(&bytes).unwrap_or(""),
            &client.principal,
        )?;
        let cap = req.max_events.unwrap_or(self.cfg.max_events);
        if events.len() > cap {
            events.truncate(cap);
        }
        // Project to the LLM-facing JSON (drop `href`; the
        // LLM uses `uid` as the stable identifier).
        let projected: Vec<Value> = events
            .iter()
            .map(|e| {
                json!({
                    "uid": e.uid,
                    "summary": e.summary,
                    "start": e.dt_start.to_rfc3339(),
                    "end": e.dt_end.map(|d| d.to_rfc3339()),
                    "description": e.description,
                    "location": e.location,
                    "rrule": e.rrule,
                })
            })
            .collect();
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "events": projected,
                "count": projected.len(),
                "start": req.start.to_rfc3339(),
                "end": req.end.to_rfc3339(),
            }
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct ParsedArgs {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    calendar_url: String,
    max_events: Option<usize>,
}

/// Resolve the `[start, end)` range: either the explicit RFC 3339
/// pair, or `window: "today"` computed server-side in UTC (blueprint
/// `daily-digest` use case — templates have no date helpers, so a
/// scheduled run cannot spell "today" itself).
fn resolve_range(
    obj: &serde_json::Map<String, Value>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), AgentError> {
    match obj.get("window").and_then(|v| v.as_str()) {
        Some("today") => {
            if obj.contains_key("start") || obj.contains_key("end") {
                return Err(AgentError::InvalidArguments(
                    "`window` cannot be combined with `start`/`end`".into(),
                ));
            }
            let now = Utc::now();
            let midnight = now
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .ok_or_else(|| AgentError::AgentFailed("no midnight".into()))?;
            let start = DateTime::from_naive_utc_and_offset(midnight, Utc);
            Ok((start, start + chrono::Duration::days(1)))
        }
        Some(other) => Err(AgentError::InvalidArguments(format!(
            "`window` must be \"today\", got `{other}`"
        ))),
        None => {
            let start = obj.get("start").and_then(|v| v.as_str()).ok_or_else(|| {
                AgentError::InvalidArguments(
                    "`start` (RFC 3339 string) is required when `window` is not set".into(),
                )
            })?;
            let end = obj.get("end").and_then(|v| v.as_str()).ok_or_else(|| {
                AgentError::InvalidArguments(
                    "`end` (RFC 3339 string) is required when `window` is not set".into(),
                )
            })?;
            let start_dt = DateTime::parse_from_rfc3339(start)
                .map_err(|e| {
                    AgentError::InvalidArguments(format!("`start` must be RFC 3339: {e}"))
                })?
                .with_timezone(&Utc);
            let end_dt = DateTime::parse_from_rfc3339(end)
                .map_err(|e| AgentError::InvalidArguments(format!("`end` must be RFC 3339: {e}")))?
                .with_timezone(&Utc);
            if end_dt <= start_dt {
                return Err(AgentError::InvalidArguments(
                    "`end` must be after `start`".into(),
                ));
            }
            Ok((start_dt, end_dt))
        }
    }
}

fn parse_args(args: &Value) -> Result<ParsedArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let (start_dt, end_dt) = resolve_range(obj)?;
    let calendar_url = obj
        .get("calendar_url")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let max_events = obj
        .get("max_events")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    Ok(ParsedArgs {
        start: start_dt,
        end: end_dt,
        calendar_url,
        max_events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::UserContext;
    use std::sync::Arc;

    #[test]
    fn requires_confirmation_is_strict_even_in_same_turn() {
        // the LLM-mediated same-turn re-call
        // shortcut is gone. Both calls in a turn must require
        // confirmation — a session-wide "Toujours pour cette
        // session" override is the only path that bypasses the
        // gate, and that bypass lives in the tool loop, not in
        // `requires_confirmation`. This locks in the
        // bypass-removed invariant at the trait level (see also
        // `email_list_inbox`, `memory_forget`, and the unit test
        // in `nagent-agents::agents`).
        let agent = ListEventsAgent::new(CalDavAgentConfig::default());
        let mut ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        );
        let d1 = agent.requires_confirmation(&ctx, &Value::Null);
        assert!(
            matches!(d1, ConfirmationDecision::NeedsConfirmation { .. }),
            "first call must require confirmation; got {d1:?}"
        );
        ctx.record_invocation(agent.name());
        let d2 = agent.requires_confirmation(&ctx, &Value::Null);
        assert!(
            matches!(d2, ConfirmationDecision::NeedsConfirmation { .. }),
            "second call in the same turn must STILL require \
             confirmation; got {d2:?}"
        );
    }

    #[test]
    fn name_and_schema_are_stable() {
        let agent = ListEventsAgent::new(CalDavAgentConfig::default());
        assert_eq!(agent.name(), "caldav_list_events");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        // `start`/`end` are required only when `window` is absent.
        let required = schema["required"].as_array().unwrap();
        assert!(required.is_empty());
        assert_eq!(schema["properties"]["window"]["enum"][0], "today");
        assert!(schema["properties"]["calendar_url"]["type"].is_string());
        assert_eq!(schema["properties"]["max_events"]["maximum"], 1000);
    }

    #[test]
    fn window_today_resolves_to_current_utc_day() {
        let (start, end) = resolve_range(
            serde_json::json!({ "window": "today" })
                .as_object()
                .unwrap(),
        )
        .expect("window today parses");
        let now = Utc::now();
        assert!(
            start <= now && now < end,
            "range must cover now: {start}..{end} vs {now}"
        );
        assert_eq!(
            start,
            now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc()
        );
        assert_eq!(end - start, chrono::Duration::days(1));
    }

    #[test]
    fn window_rejects_combination_and_unknown_values() {
        let err = resolve_range(
            serde_json::json!({ "window": "today", "start": "2026-02-01T00:00:00Z" })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = resolve_range(
            serde_json::json!({ "window": "yesterday" })
                .as_object()
                .unwrap(),
        )
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn explicit_range_still_works_without_window() {
        let (start, end) = resolve_range(
            serde_json::json!({
                "start": "2026-02-01T00:00:00Z",
                "end": "2026-02-02T00:00:00Z",
            })
            .as_object()
            .unwrap(),
        )
        .expect("explicit range parses");
        assert_eq!(start.to_rfc3339(), "2026-02-01T00:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2026-02-02T00:00:00+00:00");
    }

    #[test]
    fn description_points_at_update_and_delete_tools() {
        let agent = ListEventsAgent::new(CalDavAgentConfig::default());
        let desc = agent.description();
        assert!(desc.contains("caldav_update_event"));
        assert!(desc.contains("caldav_delete_event"));
    }

    #[test]
    fn parse_args_rejects_bad_range() {
        let err = parse_args(&json!({
            "start": "2026-02-01T00:00:00Z",
            "end": "2026-01-01T00:00:00Z",
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_rejects_missing_end() {
        let err = parse_args(&json!({"start": "2026-02-01T00:00:00Z"})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    /// Cross-user isolation (AGENTS.md §3): the
    /// `CalDavClient` is built per-call from `ctx.secret(...)`,
    /// never from any shared global state. A test-only
    /// assertion that the constructor is the only way the
    /// agent can reach the CalDAV server: a stolen
    /// `UserContext` from another user cannot see / reach the
    /// first user's events because the per-user vault is
    /// keyed on `ctx.user_id()`.
    ///
    /// The actual proof requires a live `SecretSource` mock;
    /// we exercise the path that builds the client and
    /// assert the failure surface when no resolver is wired
    /// (the test ctx has `resolver: None`).
    #[test]
    fn missing_resolver_surfaces_credentials_missing_error() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let agent = ListEventsAgent::new(CalDavAgentConfig::default());
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
        );
        let err = rt
            .block_on(agent.invoke(
                &ctx,
                json!({
                    "start": "2026-02-01T00:00:00Z",
                    "end": "2026-02-02T00:00:00Z",
                }),
            ))
            .unwrap_err();
        // `for_tests` has no resolver, so `ctx.secret(...)`
        // returns `CredentialsMissing`. This guards the
        // cross-user path: an attacker who got a `UserContext`
        // for a user with no resolver sees the same error as a
        // legitimate caller with an unconfigured vault.
        assert!(matches!(err, AgentError::CredentialsMissing { .. }));
    }
}

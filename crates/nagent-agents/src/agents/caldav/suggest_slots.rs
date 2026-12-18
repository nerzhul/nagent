//! `caldav_suggest_slots` agent — propose free time slots from
//! existing calendar events.
//!
//! Read-only: the agent issues a `REPORT calendar-query` for the
//! requested range and computes the gaps between the returned
//! events client-side. It never calls PUT / DELETE — to actually
//! book a suggested slot the user confirms via
//! `caldav_create_event`.
//!
//! The per-user calendar collection URL is stored in the
//! per-user vault under the `caldav` service id.

use async_trait::async_trait;
use chrono::{DateTime, Timelike, Utc};
use serde_json::{Value, json};
use url::Url;

use crate::CalDavAgentConfig;
use crate::agents::caldav::{
    BasicAuth, CalDavClient, Event, build_calendar_query_body, build_egress,
    extract_events_from_multistatus,
};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

#[derive(Clone)]
pub struct SuggestSlotsAgent {
    cfg: CalDavAgentConfig,
}

impl std::fmt::Debug for SuggestSlotsAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SuggestSlotsAgent")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl SuggestSlotsAgent {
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
    SuggestSlotsAgent,
    "caldav_suggest_slots",
    "caldav-agent",
    |cfgs, _pool| { Ok(Box::new(SuggestSlotsAgent::new(cfgs.caldav.clone(),))) }
);

#[async_trait]
impl Agent for SuggestSlotsAgent {
    fn name(&self) -> &str {
        "caldav_suggest_slots"
    }

    fn description(&self) -> &str {
        "Propose free time slots in the user's CalDAV calendar for a given range and duration. \
         The agent lists existing events (REPORT calendar-query) and computes the gaps between \
         them client-side — it is **read-only** and never creates, updates, or deletes \
         anything. Returns JSON with `slots[]` (RFC 3339 `{start, end}` pairs, UTC) capped at \
         `max_suggestions` (default 5, cap 20). Every slot fits inside the range and within \
         the optional `earliest_hour_utc` / `latest_hour_utc` UTC work-hours window (defaults \
         9 / 18). Events overlapping the range boundary are clipped; point-in-time events \
         without an end time block no time. To actually book a suggested slot, use \
         `caldav_create_event` (confirm-on-write)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "start": {
                    "type": "string",
                    "format": "date-time",
                    "description": "Start of the search range (RFC 3339 / ISO 8601, UTC). Required."
                },
                "end": {
                    "type": "string",
                    "format": "date-time",
                    "description": "End of the search range (RFC 3339, UTC). Required."
                },
                "duration_minutes": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 480,
                    "description": "Desired slot length in minutes (1–480). Required."
                },
                "max_suggestions": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 20,
                    "description": "Maximum number of slots to return. Default 5, cap 20."
                },
                "calendar_url": {
                    "type": "string",
                    "description": "Optional override for the calendar collection URL. Must point at the same CalDAV server as the stored `url`. Defaults to the saved `url`."
                },
                "earliest_hour_utc": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 23,
                    "description": "Earliest hour of day for slot starts (UTC). Default 9."
                },
                "latest_hour_utc": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 23,
                    "description": "Latest hour of day for slot ends (UTC). Default 18."
                },
            },
            "required": ["start", "end", "duration_minutes"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        // Synonyms for the natural-language query "when am I
        // free?" / "find a slot to meet". The description has
        // the technical detail (CalDAV, REPORT, …); the
        // keywords add the user-facing vocabulary.
        &[
            "calendar",
            "caldav",
            "slots",
            "slot",
            "free",
            "availability",
            "available",
            "gap",
            "suggest",
            "schedule",
            "meeting",
            "book",
        ]
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Calendar contents are sensitive: even the read that
        // feeds the gap computation hits a third-party service
        // with the user's credentials. Same posture as
        // `caldav_list_events`.
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`{name}` reads the user's CalDAV calendar to compute free slots. Calendar \
                 contents are sensitive (event titles, locations, descriptions). The user \
                 must explicitly confirm the read in chat before this call runs.",
                name = self.name(),
            ),
        }
    }

    fn untrusted_output(&self) -> bool {
        // The slot boundaries are derived from remote event
        // data; the fence wraps the result before the next
        // round (same posture as `caldav_list_events`).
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
        let events = extract_events_from_multistatus(
            std::str::from_utf8(&bytes).unwrap_or(""),
            &client.principal,
        )?;
        let slots = compute_free_slots(
            &events,
            req.start,
            req.end,
            req.duration_minutes,
            req.earliest_hour_utc,
            req.latest_hour_utc,
            req.max_suggestions,
        );
        // Project to the LLM-facing JSON (slot boundaries only —
        // no event titles or descriptions cross the fence).
        let projected: Vec<Value> = slots
            .iter()
            .map(|(start, end)| {
                json!({
                    "start": start.to_rfc3339(),
                    "end": end.to_rfc3339(),
                })
            })
            .collect();
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "slots": projected,
                "count": projected.len(),
            }
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct ParsedArgs {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    duration_minutes: i64,
    max_suggestions: usize,
    calendar_url: String,
    earliest_hour_utc: u32,
    latest_hour_utc: u32,
}

fn parse_rfc3339(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<DateTime<Utc>, AgentError> {
    let raw = obj.get(key).and_then(|v| v.as_str()).ok_or_else(|| {
        AgentError::InvalidArguments(format!("`{key}` (RFC 3339 string) is required"))
    })?;
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| AgentError::InvalidArguments(format!("`{key}` must be RFC 3339: {e}")))
}

fn parse_hour(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: u32,
) -> Result<u32, AgentError> {
    let hour = match obj.get(key) {
        Some(v) => v
            .as_u64()
            .ok_or_else(|| AgentError::InvalidArguments(format!("`{key}` must be an integer")))?
            as u32,
        None => default,
    };
    if hour > 23 {
        return Err(AgentError::InvalidArguments(format!(
            "`{key}` must be between 0 and 23"
        )));
    }
    Ok(hour)
}

fn parse_args(args: &Value) -> Result<ParsedArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let start = parse_rfc3339(obj, "start")?;
    let end = parse_rfc3339(obj, "end")?;
    if end <= start {
        return Err(AgentError::InvalidArguments(
            "`end` must be after `start`".into(),
        ));
    }
    let duration_minutes = obj
        .get("duration_minutes")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| {
            AgentError::InvalidArguments("`duration_minutes` (integer) is required".into())
        })?;
    if !(1..=480).contains(&duration_minutes) {
        return Err(AgentError::InvalidArguments(
            "`duration_minutes` must be between 1 and 480".into(),
        ));
    }
    let max_suggestions = obj
        .get("max_suggestions")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(5)
        .clamp(1, 20);
    let calendar_url = obj
        .get("calendar_url")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let earliest_hour_utc = parse_hour(obj, "earliest_hour_utc", 9)?;
    let latest_hour_utc = parse_hour(obj, "latest_hour_utc", 18)?;
    if earliest_hour_utc > latest_hour_utc {
        return Err(AgentError::InvalidArguments(
            "`earliest_hour_utc` must be <= `latest_hour_utc`".into(),
        ));
    }
    Ok(ParsedArgs {
        start,
        end,
        duration_minutes,
        max_suggestions,
        calendar_url,
        earliest_hour_utc,
        latest_hour_utc,
    })
}

/// Emit candidate slots inside one gap `[gap_start, gap_end)`,
/// honouring the UTC work-hours window and the global cap.
/// Slots are emitted at `duration` increments from the gap
/// start; a slot is kept only when it fits entirely inside the
/// gap, does not cross midnight, and its start / end hours fall
/// within `[earliest_hour_utc, latest_hour_utc]`.
///
/// The midnight check matters because `hour()` wraps: a slot
/// ending at `00:00` next day reports `hour() == 0`, which would
/// otherwise pass `<= latest_hour_utc` for any window and sneak
/// a `23:00–00:00` slot into a 9–18 result set.
fn collect_gap_slots(
    out: &mut Vec<(DateTime<Utc>, DateTime<Utc>)>,
    gap_start: DateTime<Utc>,
    gap_end: DateTime<Utc>,
    duration: chrono::Duration,
    earliest_hour_utc: u32,
    latest_hour_utc: u32,
    max_suggestions: usize,
) {
    let mut slot_start = gap_start;
    while out.len() < max_suggestions && slot_start + duration <= gap_end {
        let slot_end = slot_start + duration;
        if slot_start.hour() >= earliest_hour_utc
            && slot_end.hour() <= latest_hour_utc
            && slot_end.date_naive() == slot_start.date_naive()
        {
            out.push((slot_start, slot_end));
        }
        slot_start += duration;
    }
}

/// Compute candidate free slots of `duration_minutes` within
/// `[range_start, range_end)` between existing events.
///
/// Events are clipped to the range, sorted by start, and the
/// gaps between them are walked. Events without an end time
/// (`dt_end = None`, no `DURATION`) are treated as
/// instantaneous and block no time — a point event (e.g. a
/// birthday) must not collapse every surrounding gap.
///
/// The returned vec is capped at `max_suggestions`
/// (earliest-first). Pure function — the unit-testable core
/// of the agent.
fn compute_free_slots(
    events: &[Event],
    range_start: DateTime<Utc>,
    range_end: DateTime<Utc>,
    duration_minutes: i64,
    earliest_hour_utc: u32,
    latest_hour_utc: u32,
    max_suggestions: usize,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let duration = chrono::Duration::minutes(duration_minutes);
    // Clip each event to the range; keep only the ones that
    // still occupy time after clipping (events fully outside
    // the range and zero-length events drop out).
    let mut busy: Vec<(DateTime<Utc>, DateTime<Utc>)> = events
        .iter()
        .filter_map(|e| {
            let start = e.dt_start.max(range_start);
            let end = e.dt_end.unwrap_or(e.dt_start).max(start).min(range_end);
            (start < end).then_some((start, end))
        })
        .collect();
    busy.sort();
    let mut slots = Vec::new();
    let mut cursor = range_start;
    for (ev_start, ev_end) in &busy {
        if ev_start > &cursor {
            collect_gap_slots(
                &mut slots,
                cursor,
                *ev_start,
                duration,
                earliest_hour_utc,
                latest_hour_utc,
                max_suggestions,
            );
        }
        if ev_end > &cursor {
            cursor = *ev_end;
        }
        if slots.len() >= max_suggestions {
            break;
        }
    }
    if cursor < range_end && slots.len() < max_suggestions {
        collect_gap_slots(
            &mut slots,
            cursor,
            range_end,
            duration,
            earliest_hour_utc,
            latest_hour_utc,
            max_suggestions,
        );
    }
    slots.truncate(max_suggestions);
    slots
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn event(uid: &str, start: &str, end: Option<&str>) -> Event {
        Event {
            uid: uid.to_string(),
            href: String::new(),
            summary: String::new(),
            dt_start: dt(start),
            dt_end: end.map(dt),
            description: None,
            location: None,
            rrule: None,
        }
    }

    fn slots(start: &str, end: &str) -> (DateTime<Utc>, DateTime<Utc>) {
        (dt(start), dt(end))
    }

    #[test]
    fn empty_calendar_returns_full_range_as_slots() {
        let got = compute_free_slots(
            &[],
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T12:00:00Z"),
            60,
            9,
            18,
            5,
        );
        assert_eq!(
            got,
            vec![
                slots("2026-03-02T09:00:00Z", "2026-03-02T10:00:00Z"),
                slots("2026-03-02T10:00:00Z", "2026-03-02T11:00:00Z"),
                slots("2026-03-02T11:00:00Z", "2026-03-02T12:00:00Z"),
            ]
        );
    }

    #[test]
    fn single_event_splits_range_into_two_gaps() {
        let events = vec![event(
            "e1",
            "2026-03-02T10:00:00Z",
            Some("2026-03-02T11:00:00Z"),
        )];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T13:00:00Z"),
            60,
            9,
            18,
            5,
        );
        assert_eq!(
            got,
            vec![
                slots("2026-03-02T09:00:00Z", "2026-03-02T10:00:00Z"),
                slots("2026-03-02T11:00:00Z", "2026-03-02T12:00:00Z"),
                slots("2026-03-02T12:00:00Z", "2026-03-02T13:00:00Z"),
            ]
        );
    }

    #[test]
    fn back_to_back_events_produce_no_gap() {
        let events = vec![
            event("e1", "2026-03-02T09:00:00Z", Some("2026-03-02T10:00:00Z")),
            event("e2", "2026-03-02T10:00:00Z", Some("2026-03-02T11:00:00Z")),
        ];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T11:00:00Z"),
            30,
            9,
            18,
            5,
        );
        assert!(
            got.is_empty(),
            "back-to-back events must leave no gap; got {got:?}"
        );
    }

    #[test]
    fn event_outside_range_is_ignored() {
        let events = vec![event(
            "e1",
            "2026-03-02T15:00:00Z",
            Some("2026-03-02T16:00:00Z"),
        )];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T10:00:00Z"),
            60,
            9,
            18,
            5,
        );
        assert_eq!(
            got,
            vec![slots("2026-03-02T09:00:00Z", "2026-03-02T10:00:00Z")]
        );
    }

    #[test]
    fn event_overlapping_range_start_is_clipped() {
        // The event starts before the range and runs until
        // 10:00 — only its in-range part (09:00–10:00) may
        // block time.
        let events = vec![event(
            "e1",
            "2026-03-02T08:00:00Z",
            Some("2026-03-02T10:00:00Z"),
        )];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T12:00:00Z"),
            60,
            9,
            18,
            5,
        );
        assert_eq!(
            got,
            vec![
                slots("2026-03-02T10:00:00Z", "2026-03-02T11:00:00Z"),
                slots("2026-03-02T11:00:00Z", "2026-03-02T12:00:00Z"),
            ]
        );
    }

    #[test]
    fn point_event_blocks_no_time() {
        // A VEVENT without DTEND / DURATION is instantaneous;
        // it must not collapse the surrounding gaps.
        let events = vec![event("e1", "2026-03-02T10:00:00Z", None)];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T11:00:00Z"),
            60,
            9,
            18,
            5,
        );
        assert_eq!(
            got,
            vec![
                slots("2026-03-02T09:00:00Z", "2026-03-02T10:00:00Z"),
                slots("2026-03-02T10:00:00Z", "2026-03-02T11:00:00Z"),
            ]
        );
    }

    #[test]
    fn duration_longer_than_any_gap_returns_empty() {
        let events = vec![event(
            "e1",
            "2026-03-02T10:00:00Z",
            Some("2026-03-02T10:30:00Z"),
        )];
        let got = compute_free_slots(
            &events,
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T11:00:00Z"),
            120,
            9,
            18,
            5,
        );
        assert!(got.is_empty());
    }

    #[test]
    fn earliest_latest_hour_filter_excludes_evening_slots() {
        // Free all day; the 08:00 slot starts before the
        // window and the 18:00 / 19:00 slots end after it.
        let got = compute_free_slots(
            &[],
            dt("2026-03-02T08:00:00Z"),
            dt("2026-03-02T20:00:00Z"),
            60,
            9,
            18,
            20,
        );
        let expected: Vec<(DateTime<Utc>, DateTime<Utc>)> = (9..18)
            .map(|h| {
                slots(
                    &format!("2026-03-02T{h:02}:00:00Z"),
                    &format!("2026-03-02T{:02}:00:00Z", h + 1),
                )
            })
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn midnight_crossing_slot_is_rejected() {
        // Full-day range with the default 9–18 window: the
        // 23:00–00:00 slot crosses midnight. Its end reports
        // `hour() == 0`, which passes `<= 18` under a naive
        // hour() comparison — the date check must reject it so
        // the result only contains the legitimate 09:00–18:00
        // slots.
        let got = compute_free_slots(
            &[],
            dt("2026-03-02T00:00:00Z"),
            dt("2026-03-03T00:00:00Z"),
            60,
            9,
            18,
            20,
        );
        assert!(
            !got.iter().any(|(start, _)| start.hour() == 23),
            "midnight-crossing slot must be rejected; got {got:?}"
        );
        assert_eq!(got.len(), 9, "expected the 09:00–18:00 slots; got {got:?}");
    }

    #[test]
    fn max_suggestions_caps_output() {
        let got = compute_free_slots(
            &[],
            dt("2026-03-02T09:00:00Z"),
            dt("2026-03-02T18:00:00Z"),
            60,
            9,
            18,
            3,
        );
        assert_eq!(got.len(), 3);
        assert_eq!(
            got[0],
            slots("2026-03-02T09:00:00Z", "2026-03-02T10:00:00Z")
        );
    }

    #[test]
    fn requires_confirmation_is_strict_even_in_same_turn() {
        let agent = SuggestSlotsAgent::new(CalDavAgentConfig::default());
        let mut ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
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
        let agent = SuggestSlotsAgent::new(CalDavAgentConfig::default());
        assert_eq!(agent.name(), "caldav_suggest_slots");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 3);
        assert_eq!(schema["properties"]["duration_minutes"]["maximum"], 480);
        assert_eq!(schema["properties"]["max_suggestions"]["maximum"], 20);
        assert!(agent.untrusted_output());
    }

    #[test]
    fn parse_args_rejects_bad_range() {
        let err = parse_args(&json!({
            "start": "2026-03-02T10:00:00Z",
            "end": "2026-03-02T09:00:00Z",
            "duration_minutes": 30,
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_rejects_duration_out_of_bounds() {
        let err = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
            "duration_minutes": 0,
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
            "duration_minutes": 481,
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_rejects_bad_hours() {
        let err = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
            "duration_minutes": 30,
            "earliest_hour_utc": 20,
            "latest_hour_utc": 18,
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
            "duration_minutes": 30,
            "latest_hour_utc": 24,
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_defaults_are_stable() {
        let args = parse_args(&json!({
            "start": "2026-03-02T09:00:00Z",
            "end": "2026-03-02T18:00:00Z",
            "duration_minutes": 30,
        }))
        .unwrap();
        assert_eq!(args.max_suggestions, 5);
        assert_eq!(args.earliest_hour_utc, 9);
        assert_eq!(args.latest_hour_utc, 18);
        assert!(args.calendar_url.is_empty());
    }

    #[test]
    fn missing_resolver_surfaces_credentials_missing_error() {
        // Same cross-user posture as `caldav_list_events`:
        // the client is built per-call from `ctx.secret(...)`,
        // and a test context with no resolver surfaces the
        // credentials error instead of reaching the network.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let agent = SuggestSlotsAgent::new(CalDavAgentConfig::default());
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
        );
        let err = rt
            .block_on(agent.invoke(
                &ctx,
                json!({
                    "start": "2026-03-02T09:00:00Z",
                    "end": "2026-03-02T18:00:00Z",
                    "duration_minutes": 30,
                }),
            ))
            .unwrap_err();
        assert!(matches!(err, AgentError::CredentialsMissing { .. }));
    }
}

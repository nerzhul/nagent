//! `caldav_update_event` agent — modify an existing VEVENT in
//! place (v1.1 write tool).
//!
//! The agent resolves the event href from its UID (shared
//! `resolve_event_href` helper), fetches the current `.ics`,
//! applies the supplied fields on top of the parsed event, and
//! PUTs the re-rendered body back to the same href with
//! `If-Match: *` (update semantics, never upsert). The UID is
//! preserved so CalDAV clients keep tracking the same event.
//!
//! Confirm-on-write: same strict per-call gate as
//! `caldav_create_event` (plan 1791834996882) — the session
//! override button is the only click-skip path and lives in the
//! tool loop.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use url::Url;

use crate::agents::caldav::{
    parse_vevent, resolve_event_href, BasicAuth, CalDavClient, EventPatch,
};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::egress::EgressClient;
use crate::CalDavAgentConfig;

fn build_egress(cfg: &CalDavAgentConfig) -> EgressClient {
    EgressClient::new(crate::egress::EgressConfig {
        timeout_ms: cfg.timeout_ms,
        allow_public: true,
        allowlist: cfg.allowlist.clone(),
        max_bytes: cfg.max_body_bytes,
        user_agent: format!(
            "nagent-caldav-agent/{} (+https://github.com/nagent/nagent)",
            env!("CARGO_PKG_VERSION")
        ),
    })
}

#[derive(Clone)]
pub struct UpdateEventAgent {
    cfg: CalDavAgentConfig,
}

impl std::fmt::Debug for UpdateEventAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateEventAgent")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl UpdateEventAgent {
    pub fn new(cfg: CalDavAgentConfig) -> Self {
        Self { cfg }
    }

    async fn build_client(&self, ctx: &UserContext) -> Result<CalDavClient, AgentError> {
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

#[async_trait]
impl Agent for UpdateEventAgent {
    fn name(&self) -> &str {
        "caldav_update_event"
    }

    fn description(&self) -> &str {
        "Update an existing VEVENT in the user's CalDAV calendar. Required: `uid` (the value \
         returned by `caldav_list_events` / `caldav_get_event`). Optional fields — `summary`, \
         `start` (RFC 3339), `end` (RFC 3339), `description`, `location` — replace the \
         corresponding property; fields the LLM omits keep their current value. The event's \
         UID is preserved. Returns the updated event. This is a write tool: the user must \
         explicitly confirm the update in chat before the call runs."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "uid": {
                    "type": "string",
                    "description": "The VEVENT UID of the event to update (from `caldav_list_events` / `caldav_get_event`)."
                },
                "summary": {
                    "type": "string",
                    "description": "New event title (iCalendar SUMMARY). Omit to keep the current one."
                },
                "start": {
                    "type": "string",
                    "format": "date-time",
                    "description": "New event start (RFC 3339 / ISO 8601, UTC). Omit to keep the current one."
                },
                "end": {
                    "type": "string",
                    "format": "date-time",
                    "description": "New event end (RFC 3339). Omit to keep the current one."
                },
                "description": {
                    "type": "string",
                    "description": "New long-form description (iCalendar DESCRIPTION). Omit to keep the current one."
                },
                "location": {
                    "type": "string",
                    "description": "New event location (iCalendar LOCATION). Omit to keep the current one."
                }
            },
            "required": ["uid"],
            "additionalProperties": false,
        })
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Strict per-call gate (plan 1791834996882) — same
        // posture as `caldav_create_event`: a write to the
        // user's calendar always surfaces the inline approval
        // card; only the session override skips it.
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`{name}` is a write tool that modifies an existing VEVENT in the user's \
                 CalDAV calendar. The user must explicitly confirm the update in chat before \
                 this call runs. Wait for the user to click \"Autoriser\" in the chat UI; the \
                 tool will execute on their next message and you will see its result then.",
                name = self.name(),
            ),
        }
    }

    fn untrusted_output(&self) -> bool {
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_args(&args)?;
        let client = self.build_client(ctx).await?;
        let href = resolve_event_href(&client, &req.uid).await?;
        // Fetch the current body so omitted fields keep their
        // existing value (true patch semantics, not replace).
        let current_bytes = client.get(&href).await?;
        let current_text = std::str::from_utf8(&current_bytes)
            .map_err(|e| AgentError::AgentFailed(format!("iCalendar body not utf-8: {e}")))?;
        let current = parse_vevent(current_text, &href)?;
        let patch = EventPatch {
            summary: req.summary.unwrap_or(current.summary),
            start: req.start.unwrap_or(current.dt_start),
            end: req.end.or(current.dt_end),
            description: req.description.or(current.description),
            location: req.location.or(current.location),
        };
        if let Some(e) = patch.end {
            if e < patch.start {
                return Err(AgentError::InvalidArguments(
                    "`end` must not be before `start`".into(),
                ));
            }
        }
        let body = patch.to_ical_with_uid(&req.uid);
        client.update(&href, &body).await?;
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "uid": req.uid,
                "href": href,
                "summary": patch.summary,
                "start": patch.start.to_rfc3339(),
                "end": patch.end.map(|d| d.to_rfc3339()),
                "description": patch.description,
                "location": patch.location,
            }
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct ParsedArgs {
    uid: String,
    summary: Option<String>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    description: Option<String>,
    location: Option<String>,
}

fn parse_dt_field(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<DateTime<Utc>>, AgentError> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(|s| {
            DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| AgentError::InvalidArguments(format!("`{key}` must be RFC 3339: {e}")))
        })
        .transpose()
}

fn parse_args(args: &Value) -> Result<ParsedArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let uid = obj
        .get("uid")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`uid` (string) is required".into()))?
        .trim()
        .to_string();
    if uid.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`uid` must not be empty".into(),
        ));
    }
    let summary = obj
        .get("summary")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let start = parse_dt_field(obj, "start")?;
    let end = parse_dt_field(obj, "end")?;
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let location = obj
        .get("location")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(ParsedArgs {
        uid,
        summary,
        start,
        end,
        description,
        location,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::UserContext;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn name_and_schema_are_stable() {
        let agent = UpdateEventAgent::new(CalDavAgentConfig::default());
        assert_eq!(agent.name(), "caldav_update_event");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        let required = schema["required"].as_array().unwrap();
        assert!(required.iter().any(|v| v == "uid"));
        // Every other field is optional — patch semantics.
        assert_eq!(required.len(), 1);
    }

    #[test]
    fn requires_confirmation_is_strict_even_in_same_turn() {
        // Plan 1791834996882: same-turn re-call shortcut is
        // closed for write tools too.
        let agent = UpdateEventAgent::new(CalDavAgentConfig::default());
        let mut ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        );
        let d1 = agent.requires_confirmation(&ctx, &json!({"uid": "x"}));
        assert!(matches!(d1, ConfirmationDecision::NeedsConfirmation { .. }));
        ctx.record_invocation(agent.name());
        let d2 = agent.requires_confirmation(&ctx, &json!({"uid": "x"}));
        assert!(
            matches!(d2, ConfirmationDecision::NeedsConfirmation { .. }),
            "second call in the same turn must STILL require \
             confirmation; got {d2:?}"
        );
    }

    #[test]
    fn parse_args_requires_uid() {
        let err = parse_args(&json!({"summary": "x"})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({"uid": "  "})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_accepts_partial_patch() {
        let args = parse_args(&json!({
            "uid": "abc@nagent",
            "start": "2026-02-01T14:00:00Z",
        }))
        .expect("parse");
        assert_eq!(args.uid, "abc@nagent");
        assert!(args.summary.is_none());
        assert!(args.start.is_some());
        assert!(args.end.is_none());
    }

    #[test]
    fn parse_args_rejects_bad_rfc3339() {
        let err = parse_args(&json!({
            "uid": "x",
            "start": "not-a-date",
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn to_ical_with_uid_preserves_uid() {
        let patch = EventPatch {
            summary: "Moved meeting".to_string(),
            start: Utc::now(),
            end: None,
            description: None,
            location: None,
        };
        let body = patch.to_ical_with_uid("original-uid@nagent");
        assert!(body.contains("UID:original-uid@nagent"));
        // A fresh `to_ical()` must NOT reuse that uid.
        let fresh = patch.to_ical();
        assert!(!fresh.contains("UID:original-uid@nagent"));
        assert!(fresh.contains("@nagent"));
    }
}

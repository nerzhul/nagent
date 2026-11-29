//! `caldav_delete_event` agent — remove an existing VEVENT
//! (v1.1 write tool).
//!
//! The agent resolves the event href from its UID (shared
//! `resolve_event_href` helper) and issues a `DELETE` on that
//! resource. Confirm-on-write: same strict per-call gate as
//! `caldav_create_event` / `caldav_update_event` (plan
//! 1791834996882).

use async_trait::async_trait;
use serde_json::{json, Value};
use url::Url;

use crate::agents::caldav::{resolve_event_href, BasicAuth, CalDavClient};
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
pub struct DeleteEventAgent {
    cfg: CalDavAgentConfig,
}

impl std::fmt::Debug for DeleteEventAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteEventAgent")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl DeleteEventAgent {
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
impl Agent for DeleteEventAgent {
    fn name(&self) -> &str {
        "caldav_delete_event"
    }

    fn description(&self) -> &str {
        "Delete an existing VEVENT from the user's CalDAV calendar. Required: `uid` (the value \
         returned by `caldav_list_events` / `caldav_get_event`). Returns the deleted event's \
         uid and href. This is a destructive write tool: the user must explicitly confirm the \
         deletion in chat before the call runs."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "uid": {
                    "type": "string",
                    "description": "The VEVENT UID of the event to delete (from `caldav_list_events` / `caldav_get_event`)."
                }
            },
            "required": ["uid"],
            "additionalProperties": false,
        })
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Strict per-call gate (plan 1791834996882). Deletion is
        // the most destructive CalDAV verb — the inline approval
        // card fires on every call; only the session override
        // skips it.
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`{name}` is a destructive write tool that permanently deletes a VEVENT from \
                 the user's CalDAV calendar. The user must explicitly confirm the deletion in \
                 chat before this call runs. Wait for the user to click \"Autoriser\" in the \
                 chat UI; the tool will execute on their next message and you will see its \
                 result then.",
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
        match client.delete(&href).await {
            Ok(()) => {}
            Err(AgentError::Upstream { status: 404, .. }) => {
                return Err(AgentError::AgentFailed(format!(
                    "no event with uid `{}` in the configured calendar",
                    req.uid
                )))
            }
            Err(other) => return Err(other),
        }
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "uid": req.uid,
                "href": href,
                "deleted": true,
            }
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct ParsedArgs {
    uid: String,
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
    Ok(ParsedArgs { uid })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::UserContext;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn name_and_schema_are_stable() {
        let agent = DeleteEventAgent::new(CalDavAgentConfig::default());
        assert_eq!(agent.name(), "caldav_delete_event");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        let required = schema["required"].as_array().unwrap();
        assert!(required.iter().any(|v| v == "uid"));
    }

    #[test]
    fn requires_confirmation_is_strict_even_in_same_turn() {
        let agent = DeleteEventAgent::new(CalDavAgentConfig::default());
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
    fn parse_args_rejects_empty_uid() {
        let err = parse_args(&json!({"uid": "  "})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }
}

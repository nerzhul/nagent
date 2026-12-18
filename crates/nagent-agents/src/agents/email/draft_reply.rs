//! `email_draft_reply` agent — compose a reply and save it as an
//! IMAP draft.
//!
//! ## Draft-vs-send posture
//!
//! The agent `APPEND`s a full RFC 5322 message to the user's
//! Drafts folder and **never** contacts the SMTP server: the
//! draft sits in the user's mailbox until they open their mail
//! client and send it manually. That reversibility is the key
//! difference from `email_send`, which is pinned to always-ask
//! because a send leaves the operator's perimeter. A draft can
//! be deleted, so this agent keeps the default session /
//! permanent override allowances.
//!
//! The `from` address is always read from the per-user
//! `email_smtp` vault (the same server-validated `from_address`
//! `email_send` uses) — the LLM never picks the sender. The
//! `recipient_allowlist` check from `email_send` deliberately
//! does **not** apply: a draft is not an outbound message.

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::EmailAgentConfig;
use crate::agents::email::{EmailImap, OutgoingMessage, client_smtp, validate_imap_folder};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::egress::host_matches_allowlist;

use super::list_inbox::build_imap_config;
use super::send::parse_recipient_list;

#[derive(Clone)]
pub struct DraftReplyAgent {
    cfg: std::sync::Arc<EmailAgentConfig>,
    imap: Option<std::sync::Arc<dyn EmailImap>>,
    allowlist: Vec<String>,
}

impl std::fmt::Debug for DraftReplyAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DraftReplyAgent")
            .field("cfg", &self.cfg)
            .field("imap", &self.imap.as_ref().map(|_| "<dyn EmailImap>"))
            .field("allowlist", &self.allowlist)
            .finish()
    }
}

impl DraftReplyAgent {
    pub fn new(
        cfg: std::sync::Arc<EmailAgentConfig>,
        imap: Option<std::sync::Arc<dyn EmailImap>>,
        allowlist: Vec<String>,
    ) -> Self {
        Self {
            cfg,
            imap,
            allowlist,
        }
    }
}

// `email_draft_reply` output policy: the "ok" envelope echoes only
// the folder / recipient / subject the caller supplied plus the
// draft UID — no remote content crosses the fence boundary.
crate::agents::agent_descriptor!(DraftReplyAgent, "email_draft_reply", "email-agent", untrusted: false, |cfgs, _pool| {
    // IMAP-side agent: thread the IMAP allow-list — drafts go
    // through IMAP `APPEND`, never through SMTP.
    Ok(Box::new(DraftReplyAgent::new(
        std::sync::Arc::new(cfgs.email.clone()),
        None,
        cfgs.email.imap_allowlist.clone(),
    )))
});

#[async_trait]
impl Agent for DraftReplyAgent {
    fn name(&self) -> &str {
        "email_draft_reply"
    }

    fn description(&self) -> &str {
        "Save a reply to an existing message as a draft in the user's IMAP Drafts folder (IMAP \
         `APPEND`). The draft is composed with the user's own `from_address` (read from the \
         vault, never from the LLM) and threaded via the optional `in_reply_to` / `references` \
         headers. The agent **never sends**: the user reviews and sends the draft manually from \
         their mail client. That reversibility is why this tool allows the session override \
         while `email_send` (always-ask) does not. The `to` recipients are not checked against \
         the operator `recipient_allowlist` — a draft is not an outbound message. The IMAP wire \
         client connects per call (no persistent state on the server)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "to": {
                    "type": "string",
                    "description": "Recipient address (RFC 5322). Required. Usually the original sender."
                },
                "subject": {
                    "type": "string",
                    "description": "Subject line. Required. Usually `Re: <original subject>`."
                },
                "body": {
                    "type": "string",
                    "description": "Plain-text body. Required."
                },
                "in_reply_to": {
                    "type": "string",
                    "description": "RFC 5322 `In-Reply-To:` value — the `Message-ID` of the message being replied to. Optional."
                },
                "references": {
                    "type": "string",
                    "description": "RFC 5322 `References:` value for threading. Optional."
                },
                "cc": {
                    "type": "string",
                    "description": "Comma-separated CC recipients. Optional."
                },
                "drafts_folder": {
                    "type": "string",
                    "description": "IMAP folder the draft is saved in. Default `Drafts`."
                },
            },
            "required": ["to", "subject", "body"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        // Synonyms for the natural-language query "draft a
        // reply to this mail" / "write a draft answer". See
        // the comment on `list_inbox::keywords` for the full
        // rationale.
        &[
            "email", "emails", "mail", "draft", "drafts", "reply", "compose", "write", "message",
            "imap",
        ]
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Saving a draft mutates the user's mailbox (it adds a
        // message to the Drafts folder), so the inline approval
        // card fires. Unlike `email_send`, the per-session
        // "Always allow" override stays wired: a draft is
        // reversible (the user can delete it from their mail
        // client), a send is not.
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`{name}` saves a draft in the user's IMAP mailbox. Draft contents are \
                 private and the folder is mutated, so the user must confirm in chat before \
                 this call runs. The draft is never sent — the user reviews and sends it \
                 manually from their mail client.",
                name = self.name(),
            ),
        }
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_args(&args)?;
        let config = build_imap_config(ctx).await?;
        if self.allowlist.is_empty() || !host_matches_allowlist(&config.host, &self.allowlist) {
            return Err(AgentError::SandboxDenied(format!(
                "host `{}` is not in the email allowlist",
                config.host
            )));
        }
        let imap = self
            .imap
            .clone()
            .or_else(|| crate::agents::email::email_imap_impl().cloned());
        let Some(imap) = imap else {
            return Err(AgentError::AgentFailed(
                "email: IMAP capability not wired in this context".into(),
            ));
        };
        let from = from_address(ctx).await?;
        let message = build_draft_message(&req, from);
        let raw = client_smtp::build_message(&message)?;
        let uid = imap
            .append_draft(ctx.user_id(), &config, &req.drafts_folder, raw.as_bytes())
            .await?;
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "uid": uid,
                "folder": req.drafts_folder,
                "to": req.to,
                "subject": req.subject,
            }
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct ParsedArgs {
    to: Vec<String>,
    subject: String,
    body: String,
    cc: Vec<String>,
    in_reply_to: Option<String>,
    references: Option<String>,
    drafts_folder: String,
}

fn parse_args(args: &Value) -> Result<ParsedArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let to_raw = obj
        .get("to")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`to` (string) is required".into()))?;
    let to = parse_recipient_list(to_raw)?;
    if to.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`to` must contain at least one recipient".into(),
        ));
    }
    let subject = obj
        .get("subject")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`subject` (string) is required".into()))?
        .to_string();
    let body = obj
        .get("body")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`body` (string) is required".into()))?
        .to_string();
    let cc = obj
        .get("cc")
        .and_then(|v| v.as_str())
        .map(parse_recipient_list)
        .transpose()?
        .unwrap_or_default();
    let in_reply_to = obj
        .get("in_reply_to")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let references = obj
        .get("references")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let drafts_folder = obj
        .get("drafts_folder")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Drafts".to_string());
    // Screen the folder name before it can reach the IMAP wire
    // layer: `append_draft` re-checks it, but failing here keeps
    // the error at the argument-validation stage (before any
    // vault read or connection).
    validate_imap_folder(&drafts_folder)?;
    Ok(ParsedArgs {
        to,
        subject,
        body,
        cc,
        in_reply_to,
        references,
        drafts_folder,
    })
}

/// Assemble the draft envelope. The `from` is the user's
/// vault-validated `from_address`; `bcc` is intentionally empty —
/// a draft is reviewed by the user before it is sent, so a
/// hidden recipient would defeat that review.
fn build_draft_message(req: &ParsedArgs, from: String) -> OutgoingMessage {
    OutgoingMessage {
        from,
        to: req.to.clone(),
        cc: req.cc.clone(),
        bcc: Vec::new(),
        subject: req.subject.clone(),
        body: req.body.clone(),
        in_reply_to: req.in_reply_to.clone(),
        references: req.references.clone(),
    }
}

/// Read the user's `from_address` from the `email_smtp` vault row.
/// The draft's `From:` header must be the user's own validated
/// address (the same value `email_send` uses). Fail closed when
/// the SMTP connector was never saved — a draft without a known
/// sender is not usable.
async fn from_address(ctx: &UserContext) -> Result<String, AgentError> {
    let from = ctx
        .secret("email_smtp", "from_address")
        .await?
        .ok_or_else(|| {
            AgentError::AgentFailed(
                "email_smtp credentials are not configured: set the `from_address` field in \
                 the Integrations page (the draft's `From:` header is read from there)"
                    .into(),
            )
        })?;
    use secrecy::ExposeSecret;
    Ok(from.expose_secret().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ServiceRegistry;
    use std::sync::Arc;
    use uuid::Uuid;

    #[test]
    fn requires_confirmation_is_not_pinned() {
        // Unlike `email_send`, a draft is reversible (the user
        // can delete it from their mail client), so the
        // session / permanent overrides stay allowed. The agent
        // keeps the trait defaults (`true`) — this test locks
        // that in against a future copy-paste of the
        // `email_send` always-ask pins.
        let agent = DraftReplyAgent::new(Arc::new(EmailAgentConfig::default()), None, Vec::new());
        let ctx = UserContext::for_tests(Uuid::new_v4(), Arc::new(ServiceRegistry::empty()));
        let d = agent.requires_confirmation(&ctx, &Value::Null);
        assert!(matches!(d, ConfirmationDecision::NeedsConfirmation { .. }));
        assert!(
            agent.allow_session_override(),
            "email_draft_reply must keep the session-override bypass (a draft is reversible)"
        );
        assert!(
            agent.allow_permanent_override(),
            "email_draft_reply must keep the permanent-override bypass (a draft is reversible)"
        );
    }

    #[test]
    fn parse_args_requires_to_subject_body() {
        let err = parse_args(&json!({})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({"to": "alice@example.com"})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = parse_args(&json!({"to": "alice@example.com", "subject": "hi"})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_rejects_address_without_at() {
        let err = parse_args(&json!({
            "to": "not-an-address",
            "subject": "hi",
            "body": "hello",
        }))
        .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn parse_args_defaults_drafts_folder() {
        let args = parse_args(&json!({
            "to": "bob@example.com",
            "subject": "Re: hi",
            "body": "hello",
        }))
        .unwrap();
        assert_eq!(args.drafts_folder, "Drafts");
        assert!(args.in_reply_to.is_none());
        assert!(args.references.is_none());
        assert!(args.cc.is_empty());
    }

    #[test]
    fn parse_args_rejects_dangerous_drafts_folder() {
        // The folder name reaches the IMAP `APPEND` command; the
        // wire layer would reject these too, but parse_args must
        // fail closed before any vault read or connection.
        for bad in [
            "Drafts\r\nA1 DELETE Trash",
            "Drafts\nA1 DELETE Trash",
            "Drafts\"",
            "Drafts\\",
        ] {
            let err = parse_args(&json!({
                "to": "bob@example.com",
                "subject": "Re: hi",
                "body": "hello",
                "drafts_folder": bad,
            }))
            .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "`{bad}` must be rejected"
            );
        }
    }

    #[test]
    fn draft_message_threads_in_reply_to_and_references() {
        let req = parse_args(&json!({
            "to": "bob@example.com",
            "subject": "Re: hi",
            "body": "hello",
            "in_reply_to": "<abc@example.com>",
            "references": "<abc@example.com>",
        }))
        .unwrap();
        let msg = build_draft_message(&req, "alice@example.com".to_string());
        let raw = client_smtp::build_message(&msg).expect("valid headers");
        assert!(raw.starts_with("From: <alice@example.com>\r\n"));
        assert!(raw.contains("In-Reply-To: <abc@example.com>\r\n"));
        assert!(raw.contains("References: <abc@example.com>\r\n"));
        // A draft must never carry a hidden Bcc recipient.
        assert!(!raw.contains("Bcc:"));
    }

    #[test]
    fn draft_message_rejects_crlf_in_subject() {
        // Header injection: a CRLF in the subject would plant a
        // hidden recipient header in the draft.
        let req = parse_args(&json!({
            "to": "bob@example.com",
            "subject": "Re: hi\r\nBcc: attacker@evil",
            "body": "hello",
        }))
        .unwrap();
        let msg = build_draft_message(&req, "alice@example.com".to_string());
        let err = client_smtp::build_message(&msg).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn name_and_schema_are_stable() {
        let agent = DraftReplyAgent::new(Arc::new(EmailAgentConfig::default()), None, Vec::new());
        assert_eq!(agent.name(), "email_draft_reply");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 3);
        assert!(schema["properties"]["drafts_folder"]["type"].is_string());
        assert!(!agent.untrusted_output());
    }
}

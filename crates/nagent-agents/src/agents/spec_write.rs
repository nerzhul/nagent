//! `spec_write` — the spec-first-loop governed write (plan
//! 1797495944528, HL6 / P1-6 consolidated §2.7).
//!
//! The tool behind the intake → spec → plan → tasks loop: it writes
//! ONE section of the current chat session's spec document through the
//! server-side [`SpecSource`](crate::agents::SpecSource), which:
//!
//! - builds the document path itself (`.nagent/specs/<id>.md` inside
//!   the session's OWN chat worktree — the LLM never sends a path, a
//!   sandbox id or a stage);
//! - enforces the human-gated stage machine (`spec_draft →
//!   spec_review → plan_draft → … → tasked`): only the section open at
//!   the current stage accepts writes, so an APPROVED section is
//!   locked for the rest of the spec's life;
//! - upserts the `specs` lifecycle row and broadcasts the stage change
//!   so the chat renders the gate card.
//!
//! ## Why this is allowed in Plan mode
//!
//! It joins `PLAN_MODE_TOOLS` next to `todo_write` under the same D5
//! justification: a *governed* session-artifact state write, not a
//! general file write. Every general write tool (local_write_file,
//! local_exec, …) stays filtered out and dispatch-gated in Plan mode;
//! this tool's blast radius is one server-built path inside the
//! session's own worktree, it never commits or pushes, and the gate
//! decisions stay human-only (the DB `decide` route).
//!
//! ## Registration
//!
//! `agent_descriptor!` (the `local_git_worktree` precedent): the
//! server-side source arrives through the `UserContext`
//! (`ctx.specs()`), so the agent itself needs no constructor
//! injection. Gated by the `spec-write-agent` cargo feature and
//! refused at build time when `[sandboxes]` is off (the documents
//! live in session worktrees); at runtime it fails closed when the
//! source is not wired (`[specs]` off, no auth DB).

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// Maximum title length (characters).
pub const MAX_TITLE_CHARS: usize = 200;
/// Maximum intake length (characters) — mirrors the 16 KiB DB cap
/// posture (the server re-checks in bytes).
pub const MAX_INTAKE_CHARS: usize = 16 * 1024;

const SECTIONS: [&str; 3] = ["spec", "plan", "tasks"];

#[derive(Clone, Copy, Debug, Default)]
pub struct SpecWriteAgent;

// `spec_write` output policy: the envelope carries the spec id,
// title, stage and the server-built path — plus an echo of the
// model's own section body. No remote content, no secrets: same
// posture as `todo_write`.
crate::agents::agent_descriptor!(
    SpecWriteAgent,
    "spec_write",
    "spec-write-agent",
    untrusted: false,
    |cfgs, _pool| {
        // Same fail-closed posture as `local_git_worktree`: spec
        // documents live inside the session's chat worktree, so the
        // tool is meaningless without the sandboxes subsystem. The
        // server's `SpecSource` wiring (`[specs]` enabled + auth DB)
        // gates actual use at runtime.
        if !cfgs.sandboxes.sandbox_enabled {
            return Err("spec_write disabled: [sandboxes] is off".into());
        }
        Ok(Box::new(SpecWriteAgent))
    }
);

#[async_trait]
impl Agent for SpecWriteAgent {
    fn name(&self) -> &str {
        "spec_write"
    }

    fn description(&self) -> &str {
        "Write one section of the current chat session's spec document \
         (`.nagent/specs/<id>.md` inside the session worktree) — the spec-first \
         loop: draft `spec`, get human approval, then `plan`, then `tasks`; \
         each stage ends in a human review gate.\n\
         \n\
         Use it PROACTIVELY: when the user describes a feature, enhancement, bug \
         fix or any non-trivial change, draft the `spec` section with this tool \
         BEFORE writing any code — do not wait to be asked. In Plan mode this \
         tool IS the planning surface: the plan and the task list go into this \
         document (sections `plan`, `tasks`), never into plain chat text. Skip \
         the loop only for trivial one-line fixes.\n\
         \n\
         Rules:\n\
         - One section per call; `body` REPLACES the whole section.\n\
         - Only the section open at the current stage accepts writes: a \
         rejected gate re-opens its draft, an APPROVED section is locked \
         forever.\n\
         - Set `request_review: true` when the section is ready for the human \
         gate — never on an empty section.\n\
         - Omit `spec_id` only to start a NEW spec (then `title` + `intake` \
         are required); pass it on every later call.\n\
         - Never send paths, sandbox ids or stages — the server builds them \
         from the session.\n\
         - The session's worktree is created automatically on the first write \
         when its sandbox holds a repo clone; when a prerequisite is missing, \
         the tool error names the exact step the user must take.\n\
         - The document is committed to git by the human; this tool never \
         commits or pushes."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "spec_id": {
                    "type": "string",
                    "description": "UUID of the existing spec to update. Omit \
                        ONLY to start a new spec (then `title` + `intake` are \
                        required)."
                },
                "title": {
                    "type": "string",
                    "maxLength": MAX_TITLE_CHARS,
                    "description": "Spec title — required when starting a new \
                        spec, ignored otherwise (titles are immutable in v1)."
                },
                "intake": {
                    "type": "string",
                    "maxLength": MAX_INTAKE_CHARS,
                    "description": "The original ask, verbatim — required \
                        when starting a new spec."
                },
                "section": {
                    "type": "string",
                    "enum": SECTIONS,
                    "description": "Which section to write. Only the section \
                        open at the current stage accepts writes."
                },
                "body": {
                    "type": "string",
                    "description": "The full markdown content of the section \
                        (replaces it; capped server-side)."
                },
                "request_review": {
                    "type": "boolean",
                    "description": "Open the human review gate for this \
                        section once written (default false)."
                }
            },
            "required": ["section", "body"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "spec",
            "specification",
            "plan",
            "tasks",
            "gate",
            "review",
            "feature",
            "proposal",
            "approval",
        ]
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Governed session-artifact write (plan 1797495944528 §4-2/§4-3):
        // one server-built path inside the session's own worktree, the
        // stage machine + approved-section lock enforced server-side,
        // no egress, no secrets, never commits or pushes. Same D5
        // posture as `todo_write` — and the human gate downstream is
        // the actual control point.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let section = args
            .get("section")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`section` (spec | plan | tasks) is required".into())
            })?;
        if !SECTIONS.contains(&section) {
            return Err(AgentError::InvalidArguments(format!(
                "invalid section `{section}` — use spec, plan or tasks"
            )));
        }
        let body = args
            .get("body")
            .and_then(Value::as_str)
            .filter(|b| !b.trim().is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`body` must be a non-empty string".into())
            })?;
        let spec_id =
            match args.get("spec_id") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let raw = v.as_str().ok_or_else(|| {
                        AgentError::InvalidArguments("`spec_id` must be a UUID string".into())
                    })?;
                    Some(uuid::Uuid::parse_str(raw.trim()).map_err(|_| {
                        AgentError::InvalidArguments("`spec_id` is not a UUID".into())
                    })?)
                }
            };
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let intake = args
            .get("intake")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty());
        if spec_id.is_none() {
            // A new spec needs its title + the verbatim ask; the
            // server re-checks the caps in bytes.
            let title = title.ok_or_else(|| {
                AgentError::InvalidArguments(
                    "starting a new spec requires `title` (pass `spec_id` to update \
                     an existing one)"
                        .to_string(),
                )
            })?;
            if title.chars().count() > MAX_TITLE_CHARS {
                return Err(AgentError::InvalidArguments(format!(
                    "title too long ({} > max {MAX_TITLE_CHARS} characters)",
                    title.chars().count()
                )));
            }
            let intake = intake.ok_or_else(|| {
                AgentError::InvalidArguments(
                    "starting a new spec requires `intake` (the original ask, verbatim)"
                        .to_string(),
                )
            })?;
            if intake.chars().count() > MAX_INTAKE_CHARS {
                return Err(AgentError::InvalidArguments(format!(
                    "intake too long ({} > max {MAX_INTAKE_CHARS} characters)",
                    intake.chars().count()
                )));
            }
        }
        let request_review = args
            .get("request_review")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let Some(source) = ctx.specs() else {
            return Err(AgentError::AgentFailed(
                "spec_write: spec source not wired ([specs] disabled, sandboxes off or no auth DB)"
                    .into(),
            ));
        };
        let Some(session_id) = ctx.chat_session_id() else {
            return Err(AgentError::InvalidArguments(
                "spec_write is only available inside a chat session".into(),
            ));
        };
        let value = source
            .write(
                ctx.user_id(),
                session_id,
                spec_id,
                title.unwrap_or(""),
                intake,
                section,
                body,
                request_review,
            )
            .await?;
        Ok(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ServiceRegistry;
    use async_trait::async_trait;
    use uuid::Uuid;

    struct StubSource {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl crate::agents::SpecSource for StubSource {
        async fn write(
            &self,
            _user_id: Uuid,
            _session_id: Uuid,
            spec_id: Option<Uuid>,
            title: &str,
            _intake: Option<&str>,
            section: &str,
            body: &str,
            request_review: bool,
        ) -> Result<Value, AgentError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({
                "ok": true,
                "spec_id": spec_id.unwrap_or(Uuid::nil()).to_string(),
                "title": title,
                "stage": if request_review { "spec_review" } else { "spec_draft" },
                "path": ".nagent/specs/x.md",
                "section": section,
                "body_echo": body,
                "review_opened": request_review,
            }))
        }
    }

    fn chat_ctx() -> UserContext {
        let mut c = UserContext::for_chat_session(
            Uuid::new_v4(),
            ServiceRegistry::empty().into_arc(),
            None,
            None,
            Uuid::new_v4(),
        );
        c.set_specs(Some(std::sync::Arc::new(StubSource {
            calls: std::sync::atomic::AtomicUsize::new(0),
        })));
        c
    }

    #[test]
    fn schema_requires_section_and_body_and_forbids_extras() {
        let agent = SpecWriteAgent;
        let schema = agent.parameters_schema();
        assert_eq!(schema["required"], json!(["section", "body"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let sections = schema["properties"]["section"]["enum"].as_array().unwrap();
        assert_eq!(sections.len(), 3);
    }

    #[tokio::test]
    async fn refuses_unknown_sections_and_empty_bodies() {
        let agent = SpecWriteAgent;
        let ctx = chat_ctx();
        let err = agent
            .invoke(&ctx, json!({ "section": "readme", "body": "x" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid section"), "got {err:?}");
        let err = agent
            .invoke(&ctx, json!({ "section": "spec", "body": "   " }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-empty"), "got {err:?}");
    }

    #[tokio::test]
    async fn new_spec_requires_title_and_intake() {
        let agent = SpecWriteAgent;
        let ctx = chat_ctx();
        let err = agent
            .invoke(&ctx, json!({ "section": "spec", "body": "x" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("requires `title`"), "got {err:?}");
        let err = agent
            .invoke(
                &ctx,
                json!({ "section": "spec", "body": "x", "title": "t" }),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("requires `intake`"), "got {err:?}");
    }

    #[tokio::test]
    async fn happy_path_reaches_the_source() {
        let agent = SpecWriteAgent;
        let ctx = chat_ctx();
        let out = agent
            .invoke(
                &ctx,
                json!({
                    "title": "CSV export",
                    "intake": "add CSV export to the budget tool",
                    "section": "spec",
                    "body": "## goals\n…",
                    "request_review": true,
                }),
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["stage"], "spec_review");
        assert_eq!(value["title"], "CSV export");
    }

    #[tokio::test]
    async fn fails_closed_without_a_session_or_source() {
        let agent = SpecWriteAgent;
        let mut c = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
        c.set_specs(Some(std::sync::Arc::new(StubSource {
            calls: std::sync::atomic::AtomicUsize::new(0),
        })));
        let err = agent
            .invoke(
                &c,
                json!({ "section": "spec", "body": "x", "title": "t", "intake": "i" }),
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("chat session"),
            "expected the session fail-closed error, got {err:?}"
        );

        let ctx_no_source = UserContext::for_chat_session(
            Uuid::new_v4(),
            ServiceRegistry::empty().into_arc(),
            None,
            None,
            Uuid::new_v4(),
        );
        let err = agent
            .invoke(
                &ctx_no_source,
                json!({ "section": "spec", "body": "x", "title": "t", "intake": "i" }),
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("spec source not wired"),
            "expected the source fail-closed error, got {err:?}"
        );
    }

    #[test]
    fn confirmation_policy_is_allow() {
        let ctx = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
        let agent = SpecWriteAgent;
        assert!(agent.requires_confirmation(&ctx, &json!({})).is_allowed());
    }
}

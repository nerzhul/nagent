//! Two `load_skill` / `save_skill` chat agents (plan 1796053196518
//! phase 2).
//!
//! - `load_skill` — read-only: returns the full markdown body of one
//!   of the user's skills so the model can follow it. `Allow` (no
//!   side effect) and `untrusted_output() = false`.
//! - `save_skill` — confirm-on-write: lets the model persist a skill
//!   when the user explicitly asks in chat. Always-ask pin
//!   (locked 2026-12-21): `allow_session_override() = false` AND
//!   `allow_permanent_override() = false`, so no session-wide or
//!   permanent "always allow" can skip its approval card.
//!
//! Both are stateless: every call round-trips through
//! [`UserContext::skills()`]; when the source is not wired the
//! agents fail closed with
//! `AgentError::AgentFailed("skills: source not wired in this
//! context")`.

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agents::{
    Agent, AgentError, ConfirmationDecision, SaveSkillOutcome, SkillWrite, UserContext,
};

/// Slug rule for skill names: `[a-z0-9][a-z0-9-_]{0,40}` — kept in
/// sync with `nagent_db::skills::is_valid_skill_name` (the agents
/// crate must not depend on `nagent_db`, same layering rule as
/// `MemoryWriteRequest`). The repository re-validates on write.
fn is_valid_slug(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > 41 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn source_unavailable() -> AgentError {
    AgentError::AgentFailed("skills: source not wired in this context".to_string())
}

fn str_arg(args: &Value, key: &str) -> Result<String, AgentError> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AgentError::InvalidArguments(format!("`{key}` must be a non-empty string")))
}

/// `load_skill` — pull the full body of one of the user's skills.
pub struct LoadSkillAgent;

impl std::fmt::Debug for LoadSkillAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadSkillAgent").finish()
    }
}

impl Default for LoadSkillAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadSkillAgent {
    pub fn new() -> Self {
        Self
    }
}

// `load_skill` output policy: the body is user-authored — the same
// trust level as the user's own chat messages and the "Additional
// instructions" textarea — so it is not fenced. If a future phase
// imports skills from a URL / MCP server, that path MUST fence the
// content (untrusted) and require confirmation.
crate::agents::agent_descriptor!(
    LoadSkillAgent,
    "load_skill",
    "skills-agent",
    untrusted: false,
    |cfgs, _pool| {
        if !cfgs.skills.enabled {
            return Err("skills subsystem disabled (SKILLS_ENABLED=false)".into());
        }
        Ok(Box::new(LoadSkillAgent::new()))
    }
);

crate::agents::agent_descriptor!(
    SaveSkillAgent,
    "save_skill",
    "skills-agent",
    |cfgs, _pool| {
        if !cfgs.skills.enabled {
            return Err("skills subsystem disabled (SKILLS_ENABLED=false)".into());
        }
        Ok(Box::new(SaveSkillAgent::new()))
    }
);

#[async_trait]
impl Agent for LoadSkillAgent {
    fn name(&self) -> &str {
        "load_skill"
    }

    fn description(&self) -> &str {
        "Load the full markdown body of one of the user's skills. Call it with the \
         skill's `name` exactly as listed in the \"The user has the following skills\" \
         system block, BEFORE following the skill's instructions. Never invent a \
         skill name — if none matches, answer without one."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Skill name (slug), exactly as listed in the skills block."
                }
            },
            "required": ["name"],
            "additionalProperties": false,
        })
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let name = str_arg(&args, "name")?;
        let Some(src) = ctx.skills() else {
            return Err(source_unavailable());
        };
        match src.load(ctx.user_id, &name).await? {
            Some(skill) => Ok(json!({
                "name": skill.name,
                "description": skill.description,
                "body": skill.body,
            })
            .to_string()),
            None => {
                // Recoverable: list the available names so the LLM
                // can pick the right one (same posture as the
                // unknown tool-call path in the tool loop).
                let available = src
                    .list_enabled(ctx.user_id)
                    .await?
                    .iter()
                    .map(|m| m.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(AgentError::AgentFailed(format!(
                    "no skill named `{name}`. Available skills: {available}"
                )))
            }
        }
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }
}

/// `save_skill` — persist a skill on the user's behalf, behind the
/// approval card (always-ask pin, see module doc).
pub struct SaveSkillAgent;

impl std::fmt::Debug for SaveSkillAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveSkillAgent").finish()
    }
}

impl Default for SaveSkillAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl SaveSkillAgent {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Agent for SaveSkillAgent {
    fn name(&self) -> &str {
        "save_skill"
    }

    fn description(&self) -> &str {
        "Save a skill (a named bundle of markdown instructions) for the user. Call this \
         ONLY when the user explicitly asks to save/create a skill in the current \
         conversation — never proactively. Args: `name` (slug [a-z0-9][a-z0-9-_]{0,40}), \
         `description` (one line), `body` (markdown), `overwrite` (default false; true \
         replaces an existing skill with the same name). Every save requires the user's \
         approval; the card shows the full body."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Slug: 1-41 chars, [a-z0-9][a-z0-9-_]{0,40}."
                },
                "description": {
                    "type": "string",
                    "description": "One-line description shown in the skills block (<= 512 bytes)."
                },
                "body": {
                    "type": "string",
                    "description": "Markdown instructions (<= 32 KiB)."
                },
                "overwrite": {
                    "type": "boolean",
                    "default": false,
                    "description": "Replace an existing skill with the same name."
                }
            },
            "required": ["name", "body"],
            "additionalProperties": false,
        })
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let name = str_arg(&args, "name")?;
        if !is_valid_slug(&name) {
            return Err(AgentError::InvalidArguments(format!(
                "`name` `{name}` is not a valid slug (1-41 chars, starts with a \
                 lowercase letter or digit, then [a-z0-9-_])"
            )));
        }
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let body = str_arg(&args, "body")?;
        let overwrite = args
            .get("overwrite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let Some(src) = ctx.skills() else {
            return Err(source_unavailable());
        };
        let write = SkillWrite {
            name: name.clone(),
            description,
            body,
            enabled: true,
            overwrite,
        };
        // Byte caps are enforced by the source (repository) before
        // any row is written.
        match src.save(ctx.user_id, write).await? {
            SaveSkillOutcome::Created => {
                Ok(json!({ "name": name, "status": "created" }).to_string())
            }
            SaveSkillOutcome::Replaced => {
                Ok(json!({ "name": name, "status": "replaced" }).to_string())
            }
            SaveSkillOutcome::Conflict => Err(AgentError::AgentFailed(format!(
                "a skill named `{name}` already exists; pass `overwrite: true` to \
                 replace it, or pick another name"
            ))),
        }
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "save_skill persists a skill the model wants to store; the approval \
                     card shows name + description + body for review"
                .into(),
        }
    }

    fn allow_session_override(&self) -> bool {
        // Always-ask pin (locked 2026-12-21): a skill write changes
        // what the model does in every future round, so even the
        // session-wide "always for this session" must not skip the
        // card. Same pin as `email_send`.
        false
    }

    fn allow_permanent_override(&self) -> bool {
        // A permanent grant is impossible for `save_skill` — see the
        // module doc; the tool loop honours this flag before
        // consulting any persisted `tool_permissions` row.
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Skill, SkillMeta, SkillSource};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    struct MockSource {
        skills: Mutex<HashMap<String, Skill>>,
    }

    impl MockSource {
        fn new() -> Self {
            let mut skills = HashMap::new();
            skills.insert(
                "pr-review".to_string(),
                Skill {
                    name: "pr-review".to_string(),
                    description: "review a PR like a senior Rust dev".to_string(),
                    body: "# checklist\n- tests pass".to_string(),
                },
            );
            Self {
                skills: Mutex::new(skills),
            }
        }
    }

    #[async_trait]
    impl SkillSource for MockSource {
        async fn list_enabled(&self, _user_id: Uuid) -> Result<Vec<SkillMeta>, AgentError> {
            Ok(self
                .skills
                .lock()
                .unwrap()
                .values()
                .map(|s| SkillMeta {
                    name: s.name.clone(),
                    description: s.description.clone(),
                })
                .collect())
        }

        async fn load(&self, _user_id: Uuid, name: &str) -> Result<Option<Skill>, AgentError> {
            Ok(self.skills.lock().unwrap().get(name).cloned())
        }

        async fn save(
            &self,
            _user_id: Uuid,
            skill: SkillWrite,
        ) -> Result<SaveSkillOutcome, AgentError> {
            let mut guard = self.skills.lock().unwrap();
            if guard.contains_key(&skill.name) && !skill.overwrite {
                return Ok(SaveSkillOutcome::Conflict);
            }
            let outcome = if guard.contains_key(&skill.name) {
                SaveSkillOutcome::Replaced
            } else {
                SaveSkillOutcome::Created
            };
            guard.insert(
                skill.name.clone(),
                Skill {
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    body: skill.body.clone(),
                },
            );
            Ok(outcome)
        }
    }

    fn ctx_with(src: Arc<MockSource>) -> UserContext {
        let mut ctx =
            UserContext::for_tests(Uuid::new_v4(), crate::ServiceRegistry::empty().into_arc());
        ctx.set_skills(Some(src));
        ctx
    }

    #[tokio::test]
    async fn load_skill_happy_path_and_unknown_lists_available() {
        let src = Arc::new(MockSource::new());
        let ctx = ctx_with(src.clone());
        let agent = LoadSkillAgent::new();

        let out = agent
            .invoke(&ctx, json!({ "name": "pr-review" }))
            .await
            .expect("load");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["name"], "pr-review");
        assert_eq!(v["body"], "# checklist\n- tests pass");

        let err = agent
            .invoke(&ctx, json!({ "name": "nope" }))
            .await
            .expect_err("unknown name must error");
        let msg = err.to_string();
        assert!(
            msg.contains("pr-review"),
            "error must list available names: {msg}"
        );
    }

    #[tokio::test]
    async fn load_skill_fails_closed_without_source() {
        let ctx =
            UserContext::for_tests(Uuid::new_v4(), crate::ServiceRegistry::empty().into_arc());
        let agent = LoadSkillAgent::new();
        let err = agent
            .invoke(&ctx, json!({ "name": "x" }))
            .await
            .expect_err("must fail closed");
        assert!(err.to_string().contains("source not wired"));
        assert!(matches!(
            agent.requires_confirmation(&ctx, &json!({})),
            ConfirmationDecision::Allow
        ));
        assert!(!agent.untrusted_output());
    }

    #[tokio::test]
    async fn save_skill_conflict_then_overwrite_and_pins() {
        let src = Arc::new(MockSource::new());
        let ctx = ctx_with(src.clone());
        let agent = SaveSkillAgent::new();

        let err = agent
            .invoke(&ctx, json!({ "name": "pr-review", "body": "# v2" }))
            .await
            .expect_err("duplicate without overwrite must conflict");
        assert!(err.to_string().contains("already exists"));

        let out = agent
            .invoke(
                &ctx,
                json!({ "name": "pr-review", "body": "# v2", "overwrite": true }),
            )
            .await
            .expect("overwrite");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], "replaced");
        assert_eq!(src.skills.lock().unwrap()["pr-review"].body, "# v2");

        let out = agent
            .invoke(
                &ctx,
                json!({ "name": "deploy", "description": "ship it", "body": "# runbook" }),
            )
            .await
            .expect("create");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], "created");

        let bad = agent
            .invoke(&ctx, json!({ "name": "Bad Name", "body": "x" }))
            .await;
        assert!(matches!(bad, Err(AgentError::InvalidArguments(_))));

        assert!(matches!(
            agent.requires_confirmation(&ctx, &json!({})),
            ConfirmationDecision::NeedsConfirmation { .. }
        ));
        assert!(!agent.allow_session_override());
        assert!(!agent.allow_permanent_override());
    }
}

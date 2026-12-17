//! `local_git_worktree` agent (plan 1797899000000 W1 phase 2) — the
//! chat-session worktree lifecycle: `create` / `list` / `remove` over
//! the server-side [`ChatWorktreeSource`](crate::agents::ChatWorktreeSource).
//!
//! This is **not** a raw git escape hatch: the argv is built
//! server-side from validated inputs only (`dest` must resolve to an
//! existing clone under the sandbox `git/` dir, `base` passes the
//! diff validator), and the session id is resolved from the
//! `UserContext` — the LLM never sends one, so it cannot target
//! another user's session. Every call surfaces the inline approval
//! card like the other `local_*` tools (the session-wide "always
//! allow" override applies).
//!
//! Local git verbs only through the scrubbed spawns of
//! `sandboxes/worktree.rs`; the branch is never pushed (AGENTS.md
//! §7 product invariant). No `worktree` verb is added to
//! `[sandboxes].git_write_verbs` — this tool is the only way chat
//! worktrees come into existence, so policy stays auditable in one
//! place.

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agents::{Agent, AgentError, UserContext};

#[derive(Clone, Copy, Debug, Default)]
pub struct GitWorktreeAgent;

// `local_git_worktree` output policy: the envelope carries metadata
// only (paths, branch, sizes) — never file contents — so it is not
// untrusted input.
crate::agents::agent_descriptor!(
    GitWorktreeAgent,
    "local_git_worktree",
    "local-write-agent",
    untrusted: false,
    |cfgs, _pool| {
        // Same fail-closed posture as the other `local-write-agent`
        // tools: refused when `[agents.local_fs].allowed_roots` is
        // empty AND `[sandboxes]` is off. Chat worktrees live inside
        // a per-user dev sandbox, so the runtime `ChatWorktreeSource`
        // wiring (auth DB + session sandbox binding) still gates
        // actual use — the tool fails closed without it.
        if cfgs.local_fs.allowed_roots.is_empty() && !cfgs.sandboxes.sandbox_enabled {
            return Err(
                "local_git_worktree disabled: [agents.local_fs].allowed_roots is empty and \
                 [sandboxes] is off"
                    .into(),
            );
        }
        Ok(Box::new(GitWorktreeAgent))
    }
);

#[async_trait]
impl Agent for GitWorktreeAgent {
    fn name(&self) -> &str {
        "local_git_worktree"
    }

    fn description(&self) -> &str {
        "Create, list or remove the git worktree of the current chat session inside its \
         attached dev sandbox (`create` needs the repo `dest` — one of the clones listed by \
         the `list` action — and an optional `base` ref; `remove` deletes it). The worktree \
         lives under `worktrees/<session>` on a local branch and is never pushed. Work \
         inside it with the `local_*` file tools like any other directory. Every call \
         requires explicit confirmation in chat."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["create", "list", "remove"],
                    "description": "`create` makes the session worktree from a clone, `list` \
                        shows the sandbox's chat worktrees + the available `dest` repos, \
                        `remove` deletes the session worktree."
                },
                "dest": {
                    "type": "string",
                    "description": "Repo clone directory under the sandbox `git/` dir (from \
                        the `list` action's `repos`). Required for `create`."
                },
                "base": {
                    "type": "string",
                    "description": "Optional git ref to base the new worktree on (default: \
                        the clone HEAD). Only used by `create`."
                }
            },
            "required": ["action"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "git", "worktree", "branch", "isolate", "sandbox", "repo", "checkout",
        ]
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let Some(source) = ctx.chat_worktrees() else {
            return Err(AgentError::AgentFailed(
                "local_git_worktree: chat worktree source not wired (sandboxes disabled \
                 or no auth DB)"
                    .into(),
            ));
        };
        let Some(session_id) = ctx.chat_session_id() else {
            return Err(AgentError::InvalidArguments(
                "local_git_worktree is only available inside a chat session".into(),
            ));
        };
        let value = match action {
            "create" => {
                let dest = args
                    .get("dest")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::InvalidArguments(
                            "`dest` (string) is required for create — see the `list` action \
                             for the available repos"
                                .into(),
                        )
                    })?;
                let base = args
                    .get("base")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                source.create(ctx.user_id(), session_id, dest, base).await?
            }
            "list" => source.list(ctx.user_id(), session_id).await?,
            "remove" => source.remove(ctx.user_id(), session_id).await?,
            other => {
                return Err(AgentError::InvalidArguments(format!(
                    "unknown action `{other}` (expected create, list or remove)"
                )));
            }
        };
        Ok(value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::agents::{ConfirmationDecision, ServiceRegistry};
    use async_trait::async_trait;

    struct StubSource;

    #[async_trait]
    impl crate::agents::ChatWorktreeSource for StubSource {
        async fn create(
            &self,
            _user_id: uuid::Uuid,
            session_id: uuid::Uuid,
            dest: &str,
            _base: Option<&str>,
        ) -> Result<Value, AgentError> {
            Ok(
                json!({ "ok": true, "action": "create", "dest": dest, "session": session_id.to_string() }),
            )
        }
        async fn list(
            &self,
            _user_id: uuid::Uuid,
            _session_id: uuid::Uuid,
        ) -> Result<Value, AgentError> {
            Ok(json!({ "ok": true, "action": "list", "repos": [] }))
        }
        async fn remove(
            &self,
            _user_id: uuid::Uuid,
            _session_id: uuid::Uuid,
        ) -> Result<Value, AgentError> {
            Ok(json!({ "ok": true, "action": "remove", "removed": true }))
        }
    }

    /// A chat-session context with the stub source wired.
    fn chat_ctx() -> UserContext {
        let mut c = UserContext::for_chat_session(
            uuid::Uuid::new_v4(),
            ServiceRegistry::empty().into_arc(),
            None,
            None,
            uuid::Uuid::new_v4(),
        );
        c.set_chat_worktrees(Some(Arc::new(StubSource)));
        c
    }

    #[test]
    fn schema_requires_the_action_and_forbids_extra_keys() {
        let agent = GitWorktreeAgent;
        let schema = agent.parameters_schema();
        assert_eq!(schema["required"], json!(["action"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
        assert_eq!(actions.len(), 3);
    }

    #[tokio::test]
    async fn fails_closed_without_a_session() {
        let agent = GitWorktreeAgent;
        let mut c =
            UserContext::for_tests(uuid::Uuid::new_v4(), ServiceRegistry::empty().into_arc());
        c.set_chat_worktrees(Some(Arc::new(StubSource)));
        let err = agent
            .invoke(&c, json!({ "action": "list" }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "expected InvalidArguments, got {err:?}"
        );
    }

    #[tokio::test]
    async fn refuses_unknown_actions() {
        let agent = GitWorktreeAgent;
        let err = agent
            .invoke(&chat_ctx(), json!({ "action": "explode" }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn create_needs_a_dest() {
        let agent = GitWorktreeAgent;
        let c = chat_ctx();
        let err = agent
            .invoke(&c, json!({ "action": "create" }))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        let out = agent
            .invoke(&c, json!({ "action": "create", "dest": "demo" }))
            .await
            .unwrap();
        assert!(out.contains("\"dest\":\"demo\""), "got {out}");
    }

    #[test]
    fn every_call_requires_confirmation() {
        let agent = GitWorktreeAgent;
        let c = UserContext::for_tests(uuid::Uuid::new_v4(), ServiceRegistry::empty().into_arc());
        assert!(matches!(
            agent.requires_confirmation(&c, &json!({ "action": "list" })),
            ConfirmationDecision::NeedsConfirmation { .. }
        ));
    }
}

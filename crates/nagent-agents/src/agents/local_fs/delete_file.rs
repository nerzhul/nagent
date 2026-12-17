//! `local_delete_file` agent (plan 1796759253278 §3.7) — delete ONE
//! file under an allowed root.
//!
//! Directories are refused (use `git rm` or an exec'd command for
//! those); a symlink target is refused too — the symlink itself is
//! never deleted through `remove_file` after canonicalisation, the
//! final component is explicitly checked with `symlink_metadata`.
//! The path goes through [`FsSandbox::resolve_target`], so the same
//! four layers (lexical validation, symlink refusal, canonical
//! confinement) apply as for reads. Inside an active dev sandbox the
//! effective write capability is required (deletion is a write-class
//! operation), but the disk quota is not checked — deleting only
//! frees space.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{LocalFs, display_root, ok, parse_common, resolve_root_arg, root_param_description};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

#[derive(Clone)]
pub struct DeleteFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for DeleteFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .finish()
    }
}

impl DeleteFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

// `local_delete_file` output policy: the result envelope carries
// metadata only (path, former size) — never file contents — so it is
// not untrusted input.
crate::agents::agent_descriptor!(
    DeleteFileAgent,
    "local_delete_file",
    "local-write-agent",
    untrusted: false,
    |cfgs, _pool| {
        if cfgs.local_fs.allowed_roots.is_empty() && !cfgs.sandboxes.sandbox_enabled {
            return Err(
                        "local-fs disabled: [agents.local_fs].allowed_roots is empty and [sandboxes] is off"
                            .into(),
                    );
        }
        Ok(Box::new(DeleteFileAgent::from_config(
            cfgs.local_fs.clone(),
        )))
    }
);

#[async_trait]
impl Agent for DeleteFileAgent {
    fn name(&self) -> &str {
        "local_delete_file"
    }

    fn description(&self) -> &str {
        "Delete ONE file under one of the server's allowed local roots. The `path` is relative \
         to `root` — absolute paths and `..` are refused, and any path that resolves outside \
         the allowed root (symlink included) is refused. Directories are refused (use `git \
         rm` via `local_exec` for those), and symlinks are refused. Inside an active dev \
         sandbox the write capability is required. Every call requires explicit confirmation \
         in chat."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "root": {
                    "type": "string",
                    "description": root_param_description(&self.inner.sandbox),
                },
                "path": {
                    "type": "string",
                    "description": "Path of the file to delete, relative to `root` (e.g. \"src/old.rs\"). Must not be absolute and must not contain `..`; the resolved path must stay inside `root`. Must be an existing regular file — directories and symlinks are refused."
                }
            },
            "required": ["path"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "delete",
            "supprimer",
            "remove",
            "rm",
            "fichier",
            "file",
            "effacer",
            "détruire",
        ]
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        let root = display_root(ctx, args.get("root").and_then(|v| v.as_str()).unwrap_or(""));
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("<path>");
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`local_delete_file` permanently deletes the file `{path}` under `{root}` on \
                 the server's local filesystem. The user must explicitly confirm in chat \
                 before this call runs. Wait for the user to click \"Autoriser\" in the chat \
                 UI; the tool will execute on their next message and you will see its \
                 result then."
            ),
        }
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let parsed = parse_common(&args)?;
        let path_arg = parsed.path.ok_or_else(|| {
            AgentError::InvalidArguments("`path` (string, relative to `root`) is required".into())
        })?;
        let (sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;

        // Plan 1796759253278: deleting inside the active dev sandbox
        // requires the effective write capability. The quota is not
        // checked — deletion frees space.
        let in_sandbox = ctx.sandbox_root().is_some_and(|r| r == root);
        if in_sandbox && !ctx.sandbox_write_allowed() {
            return Err(AgentError::SandboxDenied(
                "delete inside the active dev sandbox is disabled for this user \
                 (sandboxes.write_enabled / user preference)"
                    .into(),
            ));
        }

        let target = sandbox.resolve_target(&root, &path_arg)?;
        // A symlink final component is refused even when
        // follow_symlinks = true: never delete through a symlink.
        if let Ok(meta) = std::fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` is a symlink; refusing to delete it"
            )));
        }
        let meta = std::fs::symlink_metadata(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot stat `{path_arg}`: {e}")))?;
        if meta.is_dir() {
            return Err(AgentError::InvalidArguments(format!(
                "`{path_arg}` is a directory; local_delete_file only deletes files \
                 (use `git rm` via local_exec for tracked removals)"
            )));
        }
        let size = meta.len();
        std::fs::remove_file(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot delete `{path_arg}`: {e}")))?;

        Ok(ok(json!({
            "root": root.display().to_string(),
            "path": path_arg,
            "deleted": true,
            "size_bytes": size,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ServiceRegistry;
    use std::sync::Arc;

    struct Tmp(std::path::PathBuf);
    impl Tmp {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("nagent-del-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(d.join("src")).unwrap();
            std::fs::write(d.join("src/old.rs"), "pub fn old() {}\n").unwrap();
            std::fs::write(d.join("keep.txt"), "keep\n").unwrap();
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink("keep.txt", d.join("link.txt")).unwrap();
            }
            Self(d)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ctx() -> UserContext {
        UserContext::for_tests(uuid::Uuid::new_v4(), Arc::new(ServiceRegistry::empty()))
    }

    fn agent(root: &std::path::Path) -> DeleteFileAgent {
        DeleteFileAgent::from_config(LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn delete_removes_a_file_and_reports_size() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "path": "src/old.rs"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["deleted"], true);
        assert_eq!(v["data"]["size_bytes"], 16);
        assert!(!tmp.0.join("src/old.rs").exists());
        assert!(tmp.0.join("keep.txt").exists());
    }

    #[tokio::test]
    async fn delete_refuses_dir_traversal_and_missing() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        for (args, expect_sandbox) in [
            (
                json!({"root": tmp.0.to_string_lossy(), "path": "src"}),
                false,
            ),
            (
                json!({"root": tmp.0.to_string_lossy(), "path": "../outside.txt"}),
                false,
            ),
            (
                json!({"root": tmp.0.to_string_lossy(), "path": "nope.txt"}),
                false,
            ),
        ] {
            let err = a.invoke(&ctx(), args).await.unwrap_err();
            assert!(
                matches!(
                    err,
                    AgentError::InvalidArguments(_) | AgentError::SandboxDenied(_)
                ),
                "got {err:?}"
            );
            let _ = expect_sandbox;
        }
        assert!(tmp.0.join("src").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_refuses_symlink() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let err = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "path": "link.txt"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        assert!(tmp.0.join("link.txt").symlink_metadata().is_ok());
        assert!(tmp.0.join("keep.txt").exists());
    }

    #[tokio::test]
    async fn delete_requires_confirmation() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let decision = a.requires_confirmation(
            &ctx(),
            &json!({"root": tmp.0.to_string_lossy(), "path": "src/old.rs"}),
        );
        match decision {
            ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("local_delete_file"));
                assert!(reason.contains("src/old.rs"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert!(!a.untrusted_output());
    }
}

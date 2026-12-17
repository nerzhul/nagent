//! `local_write_file` agent — create or overwrite one text file
//! under an allowed root, byte-capped and confirmation-gated.
//!
//! Same sandbox as the read tools, but resolving a WRITE target
//! that may not exist yet goes through
//! [`FsSandbox::resolve_new_target`]: lexical validation, symlink
//! refusal on existing components, canonical confinement of the
//! deepest existing ancestor, and a final component that is never
//! a symlink. The write itself is atomic (temp file in the same
//! directory + `rename`), so a crash mid-write cannot leave a
//! half-written file. Binary extensions are refused, and existing
//! files are only replaced when `overwrite: true` is passed
//! explicitly. Error strings carry only the caller-supplied path
//! and sizes — never file contents.

use std::path::Path;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::sandbox::is_binary_path;
use super::{
    LocalFs, atomic_write, confirm_write_reason, display_root, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// Maximum number of content characters echoed in the confirmation
/// card preview. The content is caller-supplied (not read from
/// disk), but it is still capped so the card stays readable.
const CONFIRM_PREVIEW_CHARS: usize = 512;

#[derive(Clone)]
pub struct WriteFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for WriteFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .field("max_write_bytes", &self.inner.cfg.max_write_bytes)
            .finish()
    }
}

impl WriteFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

// `local_write_file` output policy: the result envelope carries
// metadata only (path, sizes) — never the written content — so it is
// not untrusted input.
crate::agents::agent_descriptor!(
    WriteFileAgent,
    "local_write_file",
    "local-write-agent",
    untrusted: false,
    |cfgs, _pool| {
        // Plan 1796759253278: the local_* tools also register
        // when [sandboxes] is enabled with empty allowed_roots —
        // they then only work inside an active per-user sandbox.
        if cfgs.local_fs.allowed_roots.is_empty() && !cfgs.sandboxes.sandbox_enabled {
            return Err(
                        "local-fs disabled: [agents.local_fs].allowed_roots is empty and [sandboxes] is off"
                            .into(),
                    );
        }
        Ok(Box::new(WriteFileAgent::from_config(cfgs.local_fs.clone())))
    }
);

#[async_trait]
impl Agent for WriteFileAgent {
    fn name(&self) -> &str {
        "local_write_file"
    }

    fn description(&self) -> &str {
        "Create one text file under one of the server's allowed local roots, or overwrite an \
         existing one when `overwrite: true` is passed. The `path` is relative to `root` — \
         absolute paths and `..` are refused, and any path that resolves outside the allowed \
         root (symlink included) is refused. The write is atomic (temp file + rename) and \
         capped at max_write_bytes. Binary extensions are refused. Every call requires \
         explicit confirmation in chat. Use `local_edit_file` for targeted edits of an \
         existing file instead of rewriting it whole."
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
                    "description": "Path of the file relative to `root` (e.g. \"src/new.rs\"). Parent directories are created as needed. Must not be absolute and must not contain `..`; the resolved path must stay inside `root`."
                },
                "content": {
                    "type": "string",
                    "description": "Full UTF-8 content to write. Capped at max_write_bytes."
                },
                "overwrite": {
                    "type": "boolean",
                    "description": "Must be true to replace an existing file. Default false — an existing target without `overwrite: true` is refused."
                }
            },
            "required": ["path", "content"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "file",
            "write",
            "create",
            "save",
            "new file",
            "overwrite",
            "repo",
            "project",
            "source",
            "code",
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
        let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let preview: String = content.chars().take(CONFIRM_PREVIEW_CHARS).collect();
        let preview = if content.chars().count() > CONFIRM_PREVIEW_CHARS {
            format!("{preview}…")
        } else {
            preview
        };
        confirm_write_reason(self.name(), &root, path, &preview)
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let parsed = parse_common(&args)?;
        let path_arg = parsed.path.ok_or_else(|| {
            AgentError::InvalidArguments("`path` (string, relative to `root`) is required".into())
        })?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AgentError::InvalidArguments("`content` (string) is required".into()))?;
        let overwrite = args
            .get("overwrite")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let (sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;

        // Plan 1796759253278: writes inside the active dev sandbox
        // require the effective write capability + the per-user disk
        // quota.
        let in_sandbox = ctx.sandbox_root().is_some_and(|r| r == root);
        if in_sandbox {
            if !ctx.sandbox_write_allowed() {
                return Err(AgentError::SandboxDenied(
                    "write inside the active dev sandbox is disabled for this user \
                     (sandboxes.write_enabled / user preference)"
                        .into(),
                ));
            }
            ctx.check_sandbox_write_quota(content.len() as u64).await?;
        }

        // Binary skip list — checked on the caller-supplied path
        // before any filesystem access.
        if is_binary_path(Path::new(&path_arg)) {
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` has a binary extension and is not writable via local_write_file"
            )));
        }

        // Cap check before touching the disk. Sizes only — the
        // content never appears in an error string.
        let cap = self.inner.cfg.max_write_bytes.max(1);
        let size = content.len();
        if size > cap {
            return Err(AgentError::InvalidArguments(format!(
                "`content` is {size} bytes, over the {cap}-byte write cap \
                 (max_write_bytes); split the write or raise LOCAL_FS_MAX_WRITE_BYTES"
            )));
        }

        // Sandbox resolution for a possibly-new target.
        let target = sandbox.resolve_new_target(&root, &path_arg)?;

        let existed = match std::fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.is_dir() {
                    return Err(AgentError::InvalidArguments(format!(
                        "`{path_arg}` is an existing directory; choose a file path"
                    )));
                }
                if !overwrite {
                    return Err(AgentError::InvalidArguments(format!(
                        "`{path_arg}` already exists ({} bytes); pass `overwrite: true` to replace it",
                        meta.len()
                    )));
                }
                true
            }
            Err(_) => false,
        };

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                AgentError::AgentFailed(format!(
                    "cannot create parent directories of `{path_arg}`: {e}"
                ))
            })?;
        }
        atomic_write(&target, content.as_bytes(), existed)?;

        Ok(ok(json!({
            "root": root.display().to_string(),
            "path": path_arg,
            "created": !existed,
            "overwritten": existed,
            "size_bytes": size,
            "max_write_bytes": cap,
        })))
    }
}

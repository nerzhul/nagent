//! `local_edit_file` agent — targeted string replacement in one
//! text file under an allowed root.
//!
//! Reads the target through [`FsSandbox::resolve_target`] (the
//! read-side confinement: the file must exist, must stay inside
//! the root, and must not be a symlink component when
//! `follow_symlinks` is false), refuses binary extensions and
//! files over the read cap, requires `old_string` to be present —
//! and unique unless `replace_all: true` — then rewrites the file
//! atomically (temp file + `rename`, preserving the original
//! permissions). The rewritten size is capped at `max_write_bytes`.
//! Error strings carry only the caller-supplied path and sizes /
//! occurrence counts — never file contents.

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

/// Maximum number of characters of `old_string` / `new_string`
/// echoed in the confirmation card preview. Both are
/// caller-supplied (not read from disk), but capped so the card
/// stays readable.
const CONFIRM_PREVIEW_CHARS: usize = 256;

#[derive(Clone)]
pub struct EditFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for EditFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .field("max_file_bytes", &self.inner.cfg.max_file_bytes)
            .field("max_write_bytes", &self.inner.cfg.max_write_bytes)
            .finish()
    }
}

impl EditFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

// `local_edit_file` output policy: the result envelope carries
// metadata only (path, sizes, replacement count) — never file
// contents — so it is not untrusted input.
crate::agents::agent_descriptor!(
    EditFileAgent,
    "local_edit_file",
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
        Ok(Box::new(EditFileAgent::from_config(cfgs.local_fs.clone())))
    }
);

#[async_trait]
impl Agent for EditFileAgent {
    fn name(&self) -> &str {
        "local_edit_file"
    }

    fn description(&self) -> &str {
        "Replace an exact string (`old_string`) with `new_string` in one text file under one \
         of the server's allowed local roots (use `local_read_file` first to see the exact \
         content). `old_string` must occur at least once; if it occurs more than once the call \
         is refused unless `replace_all: true` is passed. The `path` is relative to `root` — \
         absolute paths and `..` are refused, and any path that resolves outside the allowed \
         root (symlink included) is refused. Binary files and files over the read cap are \
         refused; the rewritten file is capped at max_write_bytes. The write is atomic \
         (temp file + rename). Every call requires explicit confirmation in chat."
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
                    "description": "Path of the existing file relative to `root` (e.g. \"src/main.rs\"). Must not be absolute and must not contain `..`; the canonicalised path must stay inside `root`."
                },
                "old_string": {
                    "type": "string",
                    "description": "Exact text to replace. Must be non-empty and must occur in the file."
                },
                "new_string": {
                    "type": "string",
                    "description": "Replacement text. May be empty (deletion)."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence of `old_string`. Default false — multiple occurrences without this flag are refused."
                }
            },
            "required": ["path", "old_string", "new_string"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local", "file", "edit", "replace", "patch", "modify", "string", "repo", "project",
            "source", "code",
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
        let preview = |key: &str| {
            let s = args.get(key).and_then(|v| v.as_str()).unwrap_or("");
            let t: String = s.chars().take(CONFIRM_PREVIEW_CHARS).collect();
            if s.chars().count() > CONFIRM_PREVIEW_CHARS {
                format!("{t}…")
            } else {
                t
            }
        };
        let detail = format!(
            "old_string preview: {} / new_string preview: {}",
            preview("old_string"),
            preview("new_string")
        );
        confirm_write_reason(self.name(), &root, path, &detail)
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let parsed = parse_common(&args)?;
        let path_arg = parsed.path.ok_or_else(|| {
            AgentError::InvalidArguments("`path` (string, relative to `root`) is required".into())
        })?;
        let old_string = args
            .get("old_string")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`old_string` (non-empty string) is required".into())
            })?;
        let new_string = args
            .get("new_string")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                AgentError::InvalidArguments(
                    "`new_string` (string, may be empty) is required".into(),
                )
            })?;
        let replace_all = args
            .get("replace_all")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let (sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;

        // Plan 1796759253278: edits inside the active dev sandbox
        // require the effective write capability + the per-user quota
        // (checked with the resulting size below, once known).
        let in_sandbox = ctx.sandbox_root().is_some_and(|r| r == root);
        if in_sandbox && !ctx.sandbox_write_allowed() {
            return Err(AgentError::SandboxDenied(
                "write inside the active dev sandbox is disabled for this user \
                 (sandboxes.write_enabled / user preference)"
                    .into(),
            ));
        }

        // Binary skip list — checked on the caller-supplied path
        // before any filesystem access.
        if is_binary_path(Path::new(&path_arg)) {
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` has a binary extension and is not editable via local_edit_file"
            )));
        }

        let target = sandbox.resolve_target(&root, &path_arg)?;

        let meta = std::fs::metadata(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot stat `{path_arg}`: {e}")))?;
        if meta.is_dir() {
            return Err(AgentError::InvalidArguments(format!(
                "`{path_arg}` is a directory; local_edit_file only edits files"
            )));
        }
        let size_before = meta.len() as usize;
        let read_cap = self
            .inner
            .cfg
            .max_file_bytes
            .min(self.inner.cfg.max_total_bytes)
            .max(1);
        if size_before > read_cap {
            return Err(AgentError::AgentFailed(format!(
                "`{path_arg}` is {size_before} bytes, over the {read_cap}-byte edit cap \
                 (max_file_bytes / max_total_bytes); use local_write_file to rewrite it whole \
                 or raise the cap"
            )));
        }

        let raw = std::fs::read(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot read `{path_arg}`: {e}")))?;
        let content = String::from_utf8(raw).map_err(|_| {
            AgentError::AgentFailed(format!(
                "`{path_arg}` is not valid UTF-8 and cannot be edited as text"
            ))
        })?;

        let occurrences = content.matches(old_string).count();
        if occurrences == 0 {
            return Err(AgentError::InvalidArguments(format!(
                "`old_string` does not occur in `{path_arg}` — read the file with \
                 local_read_file and copy the exact text"
            )));
        }
        if occurrences > 1 && !replace_all {
            return Err(AgentError::InvalidArguments(format!(
                "`old_string` occurs {occurrences} times in `{path_arg}`; pass \
                 `replace_all: true` to replace all of them, or provide a longer, unique \
                 `old_string`"
            )));
        }

        let updated = if replace_all {
            content.replace(old_string, new_string)
        } else {
            content.replacen(old_string, new_string, 1)
        };
        let size_after = updated.len();
        let write_cap = self.inner.cfg.max_write_bytes.max(1);
        if size_after > write_cap {
            return Err(AgentError::InvalidArguments(format!(
                "the edit would grow `{path_arg}` to {size_after} bytes, over the \
                 {write_cap}-byte write cap (max_write_bytes); aborted before writing"
            )));
        }
        // Quota uses the growth, not the whole file: the existing
        // bytes are already accounted for in the user's total.
        if in_sandbox {
            let growth = size_after.saturating_sub(size_before);
            ctx.check_sandbox_write_quota(growth as u64).await?;
        }

        atomic_write(&target, updated.as_bytes(), true)?;

        Ok(ok(json!({
            "root": root.display().to_string(),
            "path": path_arg,
            "replacements": occurrences,
            "replace_all": replace_all,
            "size_before": size_before,
            "size_after": size_after,
            "max_write_bytes": write_cap,
        })))
    }
}

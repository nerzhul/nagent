//! `local_read_file` agent — read one text file under an allowed
//! root, byte-capped.
//!
//! Read-only: only `metadata` + `open` + `read`. The path goes
//! through [`FsSandbox::resolve_target`], so `..` traversal and
//! symlink escapes are refused before the file is ever opened.
//! Binary extensions are refused outright. The content is returned
//! with a lossy UTF-8 conversion under
//! `min(max_file_bytes, max_total_bytes)`; error strings never
//! contain file contents — only the caller-supplied path and sizes.

use std::io::Read;
use std::path::Path;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::sandbox::is_binary_path;
use super::{
    LocalFs, confirm_reason, display_root, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

#[derive(Clone)]
pub struct ReadFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for ReadFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .field("max_file_bytes", &self.inner.cfg.max_file_bytes)
            .finish()
    }
}

impl ReadFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

crate::agents::agent_descriptor!(
    ReadFileAgent,
    "local_read_file",
    "local-fs-agent",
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
        Ok(Box::new(ReadFileAgent::from_config(cfgs.local_fs.clone())))
    }
);

#[async_trait]
impl Agent for ReadFileAgent {
    fn name(&self) -> &str {
        "local_read_file"
    }

    fn description(&self) -> &str {
        "Read the text content of one file under one of the server's allowed local roots \
         (use `local_list_files` first to discover paths). The `path` is relative to `root` — \
         absolute paths and `..` are refused, and any path that resolves outside the allowed \
         root (symlink included) is refused. Binary files are not readable. Read-only: \
         never writes. The content is capped at max_file_bytes / max_total_bytes and returned \
         as lossy UTF-8; pass `start_line` / `max_lines` to read only a line window of a large \
         file (the cap then applies to the window, and `total_lines` reports the file's line \
         count when the whole file was scanned)."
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
                    "description": "Path of the file relative to `root` (e.g. \"src/main.rs\"). Must not be absolute and must not contain `..`; the canonicalised path must stay inside `root`."
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based first line to return. Default 1. Use with `max_lines` to read a window of a large file instead of the whole file (the byte cap then applies to the returned window, not the whole file)."
                },
                "max_lines": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of lines returned starting at `start_line`. Omit to read from `start_line` to the end of the (scanned) file."
                }
            },
            "required": ["path"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "fichier",
            "file",
            "lire",
            "read",
            "lire un fichier",
            "contenu",
            "content",
            "repo",
            "dépôt",
            "projet",
            "source",
            "code",
            "voir",
            "afficher",
        ]
    }

    /// File contents are untrusted (a cloned repo can embed prompt
    /// injection), so the tool loop wraps the result in the
    /// untrusted-input fence — the default.
    fn untrusted_output(&self) -> bool {
        true
    }

    fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        let root = display_root(ctx, args.get("root").and_then(|v| v.as_str()).unwrap_or(""));
        let path = args.get("path").and_then(|v| v.as_str());
        confirm_reason(self.name(), &root, path)
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let parsed = parse_common(&args)?;
        let path_arg = parsed.path.ok_or_else(|| {
            AgentError::InvalidArguments("`path` (string, relative to `root`) is required".into())
        })?;
        let start_line = args
            .get("start_line")
            .and_then(|v| v.as_u64())
            .filter(|n| *n >= 1)
            .unwrap_or(1);
        let max_lines = args
            .get("max_lines")
            .and_then(|v| v.as_u64())
            .map(|n| n.max(1) as usize);
        // Window mode (start_line > 1 or max_lines given) reads a line
        // window of files of any size; without it the legacy
        // byte-exact whole-file read applies and over-cap files are
        // an error.
        let windowed = start_line > 1 || max_lines.is_some();
        let (sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;

        // Binary skip list — checked on the caller-supplied path
        // before any filesystem access.
        if is_binary_path(Path::new(&path_arg)) {
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` has a binary extension and is not readable via local_read_file"
            )));
        }

        let target = sandbox.resolve_target(&root, &path_arg)?;

        let meta = std::fs::metadata(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot stat `{path_arg}`: {e}")))?;
        if meta.is_dir() {
            return Err(AgentError::InvalidArguments(format!(
                "`{path_arg}` is a directory; use local_list_files to list it"
            )));
        }
        let size = meta.len();
        let cap = self
            .inner
            .cfg
            .max_file_bytes
            .min(self.inner.cfg.max_total_bytes)
            .max(1);
        let total_cap = self.inner.cfg.max_total_bytes.max(1);
        if !windowed && size > cap as u64 {
            return Err(AgentError::AgentFailed(format!(
                "`{path_arg}` is {size} bytes, over the {cap}-byte read cap \
                 (max_file_bytes / max_total_bytes); pass `start_line` / `max_lines` to read \
                 a line window instead"
            )));
        }

        // Read at most scan+1 bytes so a file that grew between the
        // stat and the read is detected as truncated instead of
        // silently over-read. Window mode scans up to max_total_bytes
        // to number the lines; the legacy mode reads cap+1.
        let scan = if windowed {
            total_cap as u64 + 1
        } else {
            cap as u64 + 1
        };
        let file = std::fs::File::open(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot open `{path_arg}`: {e}")))?;
        let mut buf = Vec::new();
        file.take(scan)
            .read_to_end(&mut buf)
            .map_err(|e| AgentError::AgentFailed(format!("cannot read `{path_arg}`: {e}")))?;
        let scanned_all = (buf.len() as u64) < scan;

        if !windowed {
            let truncated = buf.len() > cap;
            buf.truncate(cap);
            let content = String::from_utf8_lossy(&buf).into_owned();
            let returned_lines = content.lines().count() as u64;
            return Ok(ok(json!({
                "root": root.display().to_string(),
                "path": path_arg,
                "size_bytes": size,
                "returned_bytes": buf.len(),
                "truncated": truncated,
                "encoding": "utf-8-lossy",
                "content": content,
                "start_line": 1,
                "returned_lines": returned_lines,
                "total_lines": returned_lines,
            })));
        }

        let text = String::from_utf8_lossy(&buf).into_owned();
        let all: Vec<&str> = text.lines().collect();
        let total_lines: Option<u64> = if scanned_all {
            Some(all.len() as u64)
        } else {
            None
        };
        let start = (start_line - 1) as usize;
        let end = match max_lines {
            Some(m) => start.saturating_add(m).min(all.len()),
            None => all.len(),
        };
        let mut content = String::new();
        let mut returned_lines = 0u64;
        // `truncated` also means "the file was larger than the scanned
        // prefix, so line numbers beyond it are unknown".
        let mut truncated = !scanned_all;
        if start < all.len() {
            for l in &all[start..end] {
                let add = l.len() + usize::from(!content.is_empty());
                if content.len() + add > cap {
                    truncated = true;
                    break;
                }
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(l);
                returned_lines += 1;
            }
        }

        Ok(ok(json!({
            "root": root.display().to_string(),
            "path": path_arg,
            "size_bytes": size,
            "returned_bytes": content.len(),
            "truncated": truncated,
            "encoding": "utf-8-lossy",
            "content": content,
            "start_line": start_line,
            "max_lines": max_lines,
            "returned_lines": returned_lines,
            "total_lines": total_lines,
        })))
    }
}

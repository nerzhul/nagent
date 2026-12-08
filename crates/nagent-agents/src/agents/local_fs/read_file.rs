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
    LocalFs, confirm_reason, display_root, ensure_enabled, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// `local_read_file` agent. Holds the shared sandbox + caps.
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
         as lossy UTF-8."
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
        ensure_enabled(&self.inner.sandbox)?;
        let parsed = parse_common(&args)?;
        let path_arg = parsed.path.ok_or_else(|| {
            AgentError::InvalidArguments("`path` (string, relative to `root`) is required".into())
        })?;
        let (sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;

        // Binary skip list — checked on the caller-supplied path
        // before any filesystem access.
        if is_binary_path(Path::new(&path_arg)) {
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` has a binary extension and is not readable via local_read_file"
            )));
        }

        // The sandbox: lexical check → symlink-component check →
        // canonicalise + confine inside the root.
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
        if size > cap as u64 {
            return Err(AgentError::AgentFailed(format!(
                "`{path_arg}` is {size} bytes, over the {cap}-byte read cap \
                 (max_file_bytes / max_total_bytes); split or narrow the request"
            )));
        }

        // Read at most cap+1 bytes so a file that grew between the
        // stat and the read is detected as truncated instead of
        // silently over-read.
        let file = std::fs::File::open(&target)
            .map_err(|e| AgentError::AgentFailed(format!("cannot open `{path_arg}`: {e}")))?;
        let mut buf = Vec::new();
        file.take(cap as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| AgentError::AgentFailed(format!("cannot read `{path_arg}`: {e}")))?;
        let truncated = buf.len() > cap;
        buf.truncate(cap);
        let content = String::from_utf8_lossy(&buf).into_owned();

        Ok(ok(json!({
            "root": root.display().to_string(),
            "path": path_arg,
            "size_bytes": size,
            "returned_bytes": buf.len(),
            "truncated": truncated,
            "encoding": "utf-8-lossy",
            "content": content,
        })))
    }
}

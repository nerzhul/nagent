//! `local_list_files` agent — recursive, capped listing of one
//! allowed root with an optional glob filter.
//!
//! Read-only: only `read_dir` + `symlink_metadata` / `metadata`.
//! The listing never returns file contents, and entries whose
//! extension is on the binary skip list are counted under
//! `skipped_binary` rather than listed. Entries on the walk skip
//! set (`.git`, auto-detected project build dirs, `skip_dirs`,
//! `.gitignore` patterns) are counted under `skipped_entries`.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::sandbox::{glob_match, is_binary_path};
use super::walk::{self, WalkItem};
use super::{
    LocalFs, confirm_reason, display_root, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

#[derive(Clone)]
pub struct ListFilesAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for ListFilesAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListFilesAgent")
            .field("roots", &self.inner.sandbox.roots())
            .field("max_files", &self.inner.cfg.max_files)
            .finish()
    }
}

impl ListFilesAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

crate::agents::agent_descriptor!(
    ListFilesAgent,
    "local_list_files",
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
        Ok(Box::new(ListFilesAgent::from_config(cfgs.local_fs.clone())))
    }
);

#[async_trait]
impl Agent for ListFilesAgent {
    fn name(&self) -> &str {
        "local_list_files"
    }

    fn description(&self) -> &str {
        "List files and directories under one of the server's allowed local roots (a project \
         checkout, a docs folder, …), recursively, with an optional glob filter. Read-only: \
         it never reads file contents. Use `local_read_file` to read a listed file. Binary \
         files (images, archives, .so, …) are skipped and only counted. The result is \
         capped at max_files entries."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "root": {
                    "type": "string",
                    "description": root_param_description(&self.inner.sandbox),
                },
                "glob": {
                    "type": "string",
                    "description": "Optional glob matched against the root-relative path (`/`-separated). `*` and `?` stay within one segment, `**` crosses segments, `[abc]` is a char class. Example: `**/*.rs` lists only Rust files. Omit to list everything."
                }
            },
            "required": [],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "fichier",
            "fichiers",
            "file",
            "files",
            "repo",
            "dépôt",
            "projet",
            "source",
            "code",
            "arborescence",
            "tree",
            "listing",
            "explorer",
            "explore",
            "lister",
            "list",
            "dossier",
            "répertoire",
        ]
    }

    /// File contents are untrusted (a cloned repo can embed prompt
    /// injection), so the tool loop wraps the result in the
    /// untrusted-input fence — the default.
    fn untrusted_output(&self) -> bool {
        true
    }

    fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        // Plan 1796759253278 P6: sandbox-relative display when a dev
        // sandbox is active.
        let root = display_root(ctx, args.get("root").and_then(|v| v.as_str()).unwrap_or(""));
        confirm_reason(self.name(), &root, None)
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let parsed = parse_common(&args)?;
        let (_sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;
        let max_files = self.inner.cfg.max_files.max(1);

        let rules = walk::WalkRules::from_config(&self.inner.cfg);
        let mut stats = walk::WalkStats::default();
        let mut entries: Vec<Value> = Vec::new();
        let mut skipped_binary = 0usize;
        let mut truncated = false;
        walk::walk(&root, &rules, &mut stats, &mut |item| {
            if entries.len() >= max_files {
                truncated = true;
                return false;
            }
            match item {
                // The walker always descends into directories; the
                // glob filter applies to the listing only.
                WalkItem::Dir { rel } => {
                    if glob_matches(&parsed.glob, &rel) {
                        entries.push(json!({
                            "path": rel,
                            "kind": "dir",
                        }));
                    }
                }
                WalkItem::File { path, rel } => {
                    if !glob_matches(&parsed.glob, &rel) {
                        return true;
                    }
                    if is_binary_path(&path) {
                        skipped_binary += 1;
                        return true;
                    }
                    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    entries.push(json!({
                        "path": rel,
                        "kind": "file",
                        "size_bytes": size,
                    }));
                }
            }
            true
        });

        entries.sort_by(|a, b| {
            a.get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .cmp(b.get("path").and_then(|v| v.as_str()).unwrap_or(""))
        });

        Ok(ok(json!({
            "root": root.display().to_string(),
            "glob": parsed.glob,
            "count": entries.len(),
            "truncated": truncated,
            "max_files": max_files,
            "skipped_binary": skipped_binary,
            "skipped_entries": stats.skipped_entries,
            "skipped_symlink": stats.skipped_symlink,
            "skipped_unreadable": stats.skipped_unreadable,
            "hint": if truncated {
                json!("listing hit the max_files cap; narrow with a `glob` filter or read individual files with local_read_file")
            } else {
                json!("use local_read_file with the same `root` and a listed `path` to read a file")
            },
            "entries": entries,
        })))
    }
}

fn glob_matches(glob: &Option<String>, rel: &str) -> bool {
    match glob {
        None => true,
        Some(g) => glob_match(g, rel),
    }
}

#[cfg(test)]
mod tests {
    // Filesystem-level security tests live in `super::tests`
    // (mod.rs) so they can share the tempdir fixture across both
    // agents.
    use super::*;

    #[test]
    fn schema_root_optional_and_documents_glob() {
        let cfg = LocalFsAgentConfig::default();
        let agent = ListFilesAgent::from_config(cfg);
        let schema = agent.parameters_schema();
        // Plan 1796759253278: `root` is optional when a dev sandbox is
        // active — the schema must not require it, and its
        // description must say so.
        assert_eq!(schema["required"], json!([]));
        let root_desc = schema["properties"]["root"]["description"]
            .as_str()
            .expect("root description");
        assert!(root_desc.contains("OPTIONAL"), "got: {root_desc}");
        assert!(root_desc.contains("sandbox"), "got: {root_desc}");
        let glob_desc = schema["properties"]["glob"]["description"]
            .as_str()
            .expect("glob description");
        assert!(glob_desc.contains("**/*.rs"));
    }
}

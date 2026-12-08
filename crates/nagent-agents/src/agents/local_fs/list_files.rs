//! `local_list_files` agent — recursive, capped listing of one
//! allowed root with an optional glob filter.
//!
//! Read-only: only `read_dir` + `symlink_metadata` / `metadata`.
//! The listing never returns file contents, and entries whose
//! extension is on the binary skip list are counted under
//! `skipped_binary` rather than listed.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::sandbox::{MAX_LIST_DEPTH, glob_match, is_binary_path};
use super::{
    LocalFs, confirm_reason, display_root, ensure_enabled, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// `local_list_files` agent. Holds the shared sandbox + caps.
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
        ensure_enabled(&self.inner.sandbox)?;
        let parsed = parse_common(&args)?;
        let (_sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;
        let max_files = self.inner.cfg.max_files.max(1);
        let follow = self.inner.cfg.follow_symlinks;

        // Iterative DFS so a deep tree cannot blow the stack.
        // Each stack item: (absolute dir, root-relative dir, depth).
        let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
        let mut entries: Vec<Value> = Vec::new();
        let mut skipped_binary = 0usize;
        let mut skipped_symlink = 0usize;
        let mut skipped_unreadable = 0usize;
        let mut truncated = false;

        while let Some((dir, rel_dir, depth)) = stack.pop() {
            if entries.len() >= max_files {
                truncated = true;
                break;
            }
            let read_dir = match std::fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(_) => {
                    skipped_unreadable += 1;
                    continue;
                }
            };
            for entry in read_dir.flatten() {
                if entries.len() >= max_files {
                    truncated = true;
                    break;
                }
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                // Hidden files/dirs (`.git`, `.env`…) are listed
                // but the LLM is told they exist; `.git` is skipped
                // wholesale to keep listings small — its contents are
                // never useful to an analysis. Decision: skip `.git`
                // only, keep everything else visible.
                if name_str == ".git" {
                    continue;
                }
                let rel = if rel_dir.is_empty() {
                    name_str.to_string()
                } else {
                    format!("{rel_dir}/{name_str}")
                };
                let file_type = match entry.file_type() {
                    Ok(ft) => ft,
                    Err(_) => {
                        skipped_unreadable += 1;
                        continue;
                    }
                };
                if file_type.is_symlink() {
                    if !glob_matches(&parsed.glob, &rel) {
                        continue;
                    }
                    if follow {
                        // Resolve and confine before following.
                        // Symlinked dirs are listed but NOT
                        // descended into (loop protection); the
                        // canonical confinement still applies.
                        let target = entry.path();
                        match target.canonicalize() {
                            Ok(canon) if canon.starts_with(&root) => {
                                push_entry(
                                    &mut entries,
                                    &rel,
                                    &canon,
                                    &target,
                                    &mut skipped_binary,
                                );
                            }
                            _ => skipped_symlink += 1,
                        }
                    } else {
                        skipped_symlink += 1;
                    }
                    continue;
                }
                if file_type.is_dir() {
                    // Directories are always descended (the glob
                    // filter applies to files only — otherwise
                    // `**/*.rs` would hide the `src/` dir itself and
                    // match nothing).
                    if depth < MAX_LIST_DEPTH {
                        stack.push((entry.path(), rel.clone(), depth + 1));
                    }
                    if glob_matches(&parsed.glob, &rel) {
                        entries.push(json!({
                            "path": rel,
                            "kind": "dir",
                        }));
                    }
                    continue;
                }
                // Regular file — the glob filter applies here.
                if !glob_matches(&parsed.glob, &rel) {
                    continue;
                }
                let path = entry.path();
                if is_binary_path(&path) {
                    skipped_binary += 1;
                    continue;
                }
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                entries.push(json!({
                    "path": rel,
                    "kind": "file",
                    "size_bytes": size,
                }));
            }
        }

        // Stable, path-sorted output.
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
            "skipped_symlink": skipped_symlink,
            "skipped_unreadable": skipped_unreadable,
            "hint": if truncated {
                json!("listing hit the max_files cap; narrow with a `glob` filter or read individual files with local_read_file")
            } else {
                json!("use local_read_file with the same `root` and a listed `path` to read a file")
            },
            "entries": entries,
        })))
    }
}

/// `true` when `glob` is absent or matches `rel`.
fn glob_matches(glob: &Option<String>, rel: &str) -> bool {
    match glob {
        None => true,
        Some(g) => glob_match(g, rel),
    }
}

/// Helper for the `follow_symlinks = true` branch: push a resolved
/// symlink entry (dir or file) when its canonical target is inside
/// the root.
fn push_entry(
    entries: &mut Vec<Value>,
    rel: &str,
    canon: &Path,
    original: &Path,
    skipped_binary: &mut usize,
) {
    let meta = match std::fs::metadata(canon) {
        Ok(m) => m,
        Err(_) => return,
    };
    if meta.is_dir() {
        entries.push(json!({ "path": rel, "kind": "dir" }));
        return;
    }
    if is_binary_path(original) {
        *skipped_binary += 1;
        return;
    }
    entries.push(json!({
        "path": rel,
        "kind": "file",
        "size_bytes": meta.len(),
    }));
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

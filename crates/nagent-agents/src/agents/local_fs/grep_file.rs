//! `local_grep` agent (plan 1796759253278 §3.7) — literal substring
//! search in file CONTENTS under one allowed root, with an optional
//! path glob filter, line numbers and caps.
//!
//! Read-only. The walk reuses the `local_list_files` bounds (depth
//! cap, `.git` skipped, symlink policy, binary skip list) plus a
//! per-call total-bytes cap so a huge tree cannot blow memory. The
//! `pattern` is a LITERAL substring — no regex (no new dependency in
//! v1). Each match reports the root-relative path, the 1-based line
//! number and the line itself (capped at 200 chars). Results are
//! capped at `max_matches` (default 200).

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

/// Default cap on the number of matches returned.
const DEFAULT_MAX_MATCHES: usize = 200;
/// Maximum characters of a matched line echoed per match.
const MAX_LINE_CHARS: usize = 200;

/// `local_grep` agent. Holds the shared sandbox + caps.
#[derive(Clone)]
pub struct GrepFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for GrepFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrepFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .field("max_file_bytes", &self.inner.cfg.max_file_bytes)
            .field("max_total_bytes", &self.inner.cfg.max_total_bytes)
            .finish()
    }
}

impl GrepFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

#[async_trait]
impl Agent for GrepFileAgent {
    fn name(&self) -> &str {
        "local_grep"
    }

    fn description(&self) -> &str {
        "Search file CONTENTS under one of the server's allowed local roots for a LITERAL \
         substring (`pattern` is plain text, not a regex). An optional `glob` filters which \
         files are searched by their root-relative path (`**/*.rs`). Returns each match with \
         its path, 1-based line number and the line text (capped). Binary files are skipped, \
         the walk is depth-capped, and both the matches and the total bytes read are capped. \
         Read-only. Use `local_read_file` to read a whole matched file."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "root": {
                    "type": "string",
                    "description": root_param_description(&self.inner.sandbox),
                },
                "pattern": {
                    "type": "string",
                    "description": "Literal substring to search for in file contents (plain text, NOT a regex). Must be non-empty."
                },
                "glob": {
                    "type": "string",
                    "description": "Optional glob matched against the root-relative path of each file before reading it (`*`/`?` stay within one segment, `**` crosses segments). Example: `**/*.rs` searches only Rust files. Omit to search every text file."
                },
                "max_matches": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of matches returned. Default 200."
                }
            },
            "required": ["pattern"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "grep",
            "chercher",
            "rechercher",
            "search",
            "texte",
            "contenu",
            "content",
            "substring",
            "mot",
            "chaîne",
            "string",
            "occurrence",
        ]
    }

    /// File contents are untrusted (a cloned repo can embed prompt
    /// injection), so the result is fence-wrapped — the default.
    fn untrusted_output(&self) -> bool {
        true
    }

    fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        let root = display_root(ctx, args.get("root").and_then(|v| v.as_str()).unwrap_or(""));
        let pattern = args.get("pattern").and_then(|v| v.as_str());
        confirm_reason(self.name(), &root, pattern)
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        ensure_enabled(&self.inner.sandbox)?;
        let parsed = parse_common(&args)?;
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments(
                    "`pattern` (literal substring, non-empty string) is required".into(),
                )
            })?;
        let max_matches = args
            .get("max_matches")
            .and_then(|v| v.as_u64())
            .map(|n| n.max(1) as usize)
            .unwrap_or(DEFAULT_MAX_MATCHES);
        let (_sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;
        let follow = self.inner.cfg.follow_symlinks;
        let per_file_cap = self.inner.cfg.max_file_bytes.max(1);
        let total_cap = self.inner.cfg.max_total_bytes.max(1);

        let mut matches: Vec<Value> = Vec::new();
        let mut files_searched = 0usize;
        let mut files_skipped_binary = 0usize;
        let mut files_skipped_symlink = 0usize;
        let mut files_unreadable = 0usize;
        let mut bytes_read = 0usize;
        let mut bytes_capped = false;
        let mut truncated = false;

        // Iterative DFS collecting file paths first (bounded by the
        // total-bytes budget as we go).
        let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        while let Some((dir, rel_dir, depth)) = stack.pop() {
            let read_dir = match std::fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(_) => continue,
            };
            for entry in read_dir.flatten() {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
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
                    Err(_) => continue,
                };
                if file_type.is_symlink() {
                    if follow {
                        let target = entry.path();
                        match target.canonicalize() {
                            Ok(canon) if canon.starts_with(&root) && canon.is_file() => {
                                if glob_matches(&parsed.glob, &rel) && !is_binary_path(&canon) {
                                    files.push((canon, rel));
                                } else if is_binary_path(&canon) {
                                    files_skipped_binary += 1;
                                }
                            }
                            _ => files_skipped_symlink += 1,
                        }
                    } else {
                        files_skipped_symlink += 1;
                    }
                    continue;
                }
                if file_type.is_dir() {
                    if depth < MAX_LIST_DEPTH {
                        stack.push((entry.path(), rel, depth + 1));
                    }
                    continue;
                }
                if !glob_matches(&parsed.glob, &rel) {
                    continue;
                }
                if is_binary_path(&entry.path()) {
                    files_skipped_binary += 1;
                    continue;
                }
                files.push((entry.path(), rel));
            }
        }

        // Search each file until the match cap or the byte budget is
        // hit.
        for (path, rel) in files {
            if matches.len() >= max_matches || bytes_read >= total_cap {
                truncated = true;
                break;
            }
            let want = (total_cap - bytes_read).min(per_file_cap);
            let Ok(meta) = std::fs::metadata(&path) else {
                files_unreadable += 1;
                continue;
            };
            let read_len = meta.len().min(want as u64) as usize;
            let buf = match read_prefix(&path, read_len) {
                Ok(b) => b,
                Err(_) => {
                    files_unreadable += 1;
                    continue;
                }
            };
            let file_truncated = (meta.len() as usize) > read_len;
            if file_truncated {
                bytes_capped = true;
            }
            bytes_read += buf.len();
            files_searched += 1;
            let text = String::from_utf8_lossy(&buf);
            for (idx, line) in text.lines().enumerate() {
                if let Some(_at) = line.find(pattern) {
                    let line_capped: String = line.chars().take(MAX_LINE_CHARS).collect();
                    let line_out = if line.chars().count() > MAX_LINE_CHARS {
                        format!("{line_capped}…")
                    } else {
                        line_capped
                    };
                    matches.push(json!({
                        "path": rel,
                        "line": idx + 1,
                        "text": line_out,
                    }));
                    if matches.len() >= max_matches {
                        truncated = true;
                        break;
                    }
                }
            }
        }

        Ok(ok(json!({
            "root": root.display().to_string(),
            "pattern": pattern,
            "glob": parsed.glob,
            "matches": matches.len(),
            "truncated": truncated,
            "max_matches": max_matches,
            "files_searched": files_searched,
            "files_skipped_binary": files_skipped_binary,
            "files_skipped_symlink": files_skipped_symlink,
            "files_unreadable": files_unreadable,
            "bytes_read": bytes_read,
            "bytes_capped": bytes_capped,
            "max_total_bytes": total_cap,
            "results": matches,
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

/// Read at most `cap` bytes of a file (binary-safe prefix read).
fn read_prefix(path: &Path, cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(cap.min(1 << 20));
    f.take(cap as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ServiceRegistry;
    use std::sync::Arc;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("nagent-grep-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(d.join("src")).unwrap();
            std::fs::create_dir_all(d.join("docs")).unwrap();
            std::fs::write(
                d.join("src/main.rs"),
                "fn main() {\n    let needle = 1;\n}\n",
            )
            .unwrap();
            std::fs::write(d.join("src/lib.rs"), "pub fn needle() {}\n").unwrap();
            std::fs::write(d.join("docs/guide.md"), "no match here\nneedle in docs\n").unwrap();
            std::fs::write(d.join("blob.bin"), [0u8, 159, 146, 150]).unwrap();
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

    fn agent(root: &Path) -> GrepFileAgent {
        GrepFileAgent::from_config(LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn grep_finds_literal_substring_with_line_numbers() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "needle"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["matches"], 3);
        let results = v["data"]["results"].as_array().unwrap();
        let main = results.iter().find(|r| r["path"] == "src/main.rs").unwrap();
        assert_eq!(main["line"], 2);
        assert!(main["text"].as_str().unwrap().contains("let needle = 1;"));
        // Binary skipped.
        assert_eq!(v["data"]["files_skipped_binary"], 1);
    }

    #[tokio::test]
    async fn grep_glob_filters_paths_and_max_caps_matches() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({
                    "root": tmp.0.to_string_lossy(),
                    "pattern": "needle",
                    "glob": "**/*.rs",
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["matches"], 2);
        assert!(
            v["data"]["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["path"].as_str().unwrap().ends_with(".rs"))
        );

        let out = a
            .invoke(
                &ctx(),
                json!({
                    "root": tmp.0.to_string_lossy(),
                    "pattern": "needle",
                    "max_matches": 1,
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["matches"], 1);
        assert_eq!(v["data"]["truncated"], true);
    }

    #[tokio::test]
    async fn grep_pattern_is_literal_not_regex() {
        let tmp = Tmp::new();
        std::fs::write(tmp.0.join("re.txt"), "a.b and axb\n").unwrap();
        let a = agent(&tmp.0);
        // `a.b` as a regex would match `axb`; as a literal it must
        // match only the literal `a.b` line occurrence.
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "a.b"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let results = v["data"]["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0]["text"].as_str().unwrap().contains("a.b and axb"));
    }

    #[tokio::test]
    async fn grep_requires_non_empty_pattern() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        for bad in [
            json!({"root": tmp.0.to_string_lossy()}),
            json!({"root": tmp.0.to_string_lossy(), "pattern": ""}),
        ] {
            let err = a.invoke(&ctx(), bad).await.unwrap_err();
            assert!(matches!(err, AgentError::InvalidArguments(_)));
        }
    }
}

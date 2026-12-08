//! `local_find` agent (plan 1796759253278 §3.7) — find files by
//! **basename glob** under one allowed root, sorted by mtime
//! descending, capped.
//!
//! Read-only: only `read_dir` + `metadata`. Unlike
//! `local_list_files` (whose glob matches the whole relative path),
//! the `pattern` here matches the **file name only** (`*.rs`,
//! `Foo*`, `test_?.py`), so there is no need to construct a `**/`
//! prefix. Binary files are included BY NAME (the point is finding
//! them, not reading them). `.git` is skipped wholesale, depth is
//! capped at [`MAX_LIST_DEPTH`], symlinks are not followed (counted
//! as skipped unless `follow_symlinks = true`, in which case the
//! canonical target must stay inside the root).

use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::sandbox::{MAX_LIST_DEPTH, glob_match};
use super::{
    LocalFs, confirm_reason, display_root, ensure_enabled, ok, parse_common, resolve_root_arg,
    root_param_description,
};
use crate::LocalFsAgentConfig;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// Default cap on the number of matches returned.
const DEFAULT_MAX_MATCHES: usize = 1000;
/// Hard bound on collected matches during the walk, so the mtime
/// sort stays memory-bounded on huge trees (the walk stops there).
const HARD_COLLECT_CAP: usize = 10_000;

/// `local_find` agent. Holds the shared sandbox + caps.
#[derive(Clone)]
pub struct FindFileAgent {
    inner: LocalFs,
}

impl std::fmt::Debug for FindFileAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindFileAgent")
            .field("roots", &self.inner.sandbox.roots())
            .finish()
    }
}

impl FindFileAgent {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            inner: LocalFs::from_config(cfg),
        }
    }
}

#[async_trait]
impl Agent for FindFileAgent {
    fn name(&self) -> &str {
        "local_find"
    }

    fn description(&self) -> &str {
        "Find files by NAME under one of the server's allowed local roots: `pattern` is a glob \
         matched against the file's basename only (e.g. `*.rs`, `test_*.py`, `Cargo.*`), not \
         the whole path — no `**/` prefix needed. Results are sorted by modification time, \
         most recent first, and capped (default 1000). Returns the root-relative path, size \
         and mtime of each match — never file contents. Read-only. Use `local_read_file` to \
         read a found file."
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
                    "description": "Basename glob matched against each file's name only. `*` and `?` stay within the name, `[abc]` is a char class. Examples: `*.rs`, `test_*.py`, `Makefile`."
                },
                "max": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of matches returned (after the mtime sort). Default 1000."
                }
            },
            "required": ["pattern"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local", "find", "chercher", "search", "fichier", "file", "nom", "name", "basename",
            "glob", "récent", "recent", "mtime", "modifié",
        ]
    }

    /// File names come from disk and can carry prompt-injection
    /// content (a cloned repo), so the result is fence-wrapped —
    /// the default.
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
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`pattern` (basename glob, string) is required".into())
            })?;
        let max = args
            .get("max")
            .and_then(|v| v.as_u64())
            .map(|n| n.max(1) as usize)
            .unwrap_or(DEFAULT_MAX_MATCHES);
        let (_sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;
        let follow = self.inner.cfg.follow_symlinks;

        struct Match {
            rel: String,
            size: u64,
            mtime_secs: u64,
        }

        // Iterative DFS; collect matches until the hard cap so the
        // mtime sort below stays bounded.
        let mut matches: Vec<Match> = Vec::new();
        let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
        let mut skipped_symlink = 0usize;
        let mut skipped_unreadable = 0usize;
        let mut walk_stopped_early = false;

        while let Some((dir, rel_dir, depth)) = stack.pop() {
            if matches.len() >= HARD_COLLECT_CAP {
                walk_stopped_early = true;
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
                if matches.len() >= HARD_COLLECT_CAP {
                    walk_stopped_early = true;
                    break;
                }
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
                    Err(_) => {
                        skipped_unreadable += 1;
                        continue;
                    }
                };
                if file_type.is_symlink() {
                    if follow {
                        let target = entry.path();
                        match target.canonicalize() {
                            Ok(canon) if canon.starts_with(&root) && canon.is_file() => {
                                if glob_match(pattern, name_str)
                                    && let Ok(meta) = std::fs::metadata(&canon)
                                {
                                    matches.push(Match {
                                        rel,
                                        size: meta.len(),
                                        mtime_secs: mtime_secs(&meta),
                                    });
                                }
                            }
                            _ => skipped_symlink += 1,
                        }
                    } else {
                        skipped_symlink += 1;
                    }
                    continue;
                }
                if file_type.is_dir() {
                    if depth < MAX_LIST_DEPTH {
                        stack.push((entry.path(), rel, depth + 1));
                    }
                    continue;
                }
                // Regular file — basename glob applies here. Binary
                // files are included by name.
                if !glob_match(pattern, name_str) {
                    continue;
                }
                match std::fs::metadata(entry.path()) {
                    Ok(meta) => matches.push(Match {
                        rel,
                        size: meta.len(),
                        mtime_secs: mtime_secs(&meta),
                    }),
                    Err(_) => skipped_unreadable += 1,
                }
            }
        }

        // Most recently modified first.
        matches.sort_by(|a, b| b.mtime_secs.cmp(&a.mtime_secs).then(a.rel.cmp(&b.rel)));
        let collected = matches.len();
        let truncated = collected > max || walk_stopped_early;
        matches.truncate(max);

        let entries: Vec<Value> = matches
            .into_iter()
            .map(|m| {
                json!({
                    "path": m.rel,
                    "size_bytes": m.size,
                    "mtime": m.mtime_secs,
                })
            })
            .collect();

        Ok(ok(json!({
            "root": root.display().to_string(),
            "pattern": pattern,
            "returned": entries.len(),
            "collected": collected,
            "truncated": truncated,
            "max": max,
            "skipped_symlink": skipped_symlink,
            "skipped_unreadable": skipped_unreadable,
            "hint": if truncated {
                json!("more matches exist than returned; raise `max` or narrow `pattern`")
            } else {
                json!("use local_read_file with the same `root` and a found `path` to read a file")
            },
            "matches": entries,
        })))
    }
}

/// Modification time as unix seconds (0 when unavailable).
fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ServiceRegistry;
    use std::path::Path;
    use std::sync::Arc;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("nagent-find-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(d.join("src")).unwrap();
            std::fs::create_dir_all(d.join("docs")).unwrap();
            std::fs::write(d.join("src/main.rs"), "fn main() {}\n").unwrap();
            std::fs::write(d.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
            std::fs::write(d.join("docs/guide.md"), "guide\n").unwrap();
            std::fs::write(d.join("Cargo.toml"), "[package]\n").unwrap();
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

    fn agent(root: &Path) -> FindFileAgent {
        FindFileAgent::from_config(LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn find_by_basename_glob_returns_all_matches() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "*.rs"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = v["data"]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"src/main.rs") && paths.contains(&"src/lib.rs"));
    }

    #[tokio::test]
    async fn find_includes_binaries_by_name_and_respects_max() {
        let tmp = Tmp::new();
        std::fs::write(tmp.0.join("blob.bin"), [0u8, 1, 2]).unwrap();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "blob.*", "max": 5}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["returned"], 1);
        assert_eq!(v["data"]["matches"][0]["path"], "blob.bin");

        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "*", "max": 2}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["returned"], 2);
        assert_eq!(v["data"]["truncated"], true);
        assert_eq!(v["data"]["collected"], 5);
    }

    #[tokio::test]
    async fn find_sorts_by_mtime_desc() {
        let tmp = Tmp::new();
        std::fs::write(tmp.0.join("old.txt"), "old\n").unwrap();
        // Ensure a different mtime.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(tmp.0.join("new.txt"), "new\n").unwrap();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({"root": tmp.0.to_string_lossy(), "pattern": "*.txt"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let first = &v["data"]["matches"][0];
        assert_eq!(first["path"], "new.txt");
        assert!(
            first["mtime"].as_u64().unwrap() >= v["data"]["matches"][1]["mtime"].as_u64().unwrap()
        );
    }

    #[tokio::test]
    async fn find_requires_pattern() {
        let tmp = Tmp::new();
        let a = agent(&tmp.0);
        let err = a
            .invoke(&ctx(), json!({"root": tmp.0.to_string_lossy()}))
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }
}

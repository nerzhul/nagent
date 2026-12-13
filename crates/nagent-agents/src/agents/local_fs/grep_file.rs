//! `local_grep` agent (plan 1796759253278 §3.7) — literal substring
//! search in file CONTENTS under one allowed root, with an optional
//! path glob filter, line numbers, optional context lines and caps.
//!
//! Read-only. The walk is the shared `walk` module (depth
//! cap, skip set, symlink policy, binary skip list) plus a per-call
//! total-bytes cap so a huge tree cannot blow memory. The `pattern`
//! is a LITERAL substring — no regex (no new dependency in v1). Each
//! match reports the root-relative path, the 1-based line number and
//! the line itself (capped at 200 chars); `context: N` adds N lines
//! around each match, merged into blocks like `rg -C`. Matching
//! lines are capped at `max_matches` (default 200).

use std::path::{Path, PathBuf};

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

const DEFAULT_MAX_MATCHES: usize = 200;
const MAX_LINE_CHARS: usize = 200;
/// Hard cap on the `context` argument (lines of context per side).
const MAX_CONTEXT_LINES: usize = 50;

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

crate::agents::agent_descriptor!(
    GrepFileAgent,
    "local_grep",
    "local-fs-agent",
    |cfgs, _pool| {
        if cfgs.local_fs.allowed_roots.is_empty() && !cfgs.sandboxes.sandbox_enabled {
            return Err(
                        "local-fs disabled: [agents.local_fs].allowed_roots is empty and [sandboxes] is off"
                            .into(),
                    );
        }
        Ok(Box::new(GrepFileAgent::from_config(cfgs.local_fs.clone())))
    }
);

#[async_trait]
impl Agent for GrepFileAgent {
    fn name(&self) -> &str {
        "local_grep"
    }

    fn description(&self) -> &str {
        "Search file CONTENTS under one of the server's allowed local roots for a LITERAL \
         substring (`pattern` is plain text, not a regex). An optional `glob` filters which \
         files are searched by their root-relative path (`**/*.rs`). Returns each match with \
         its path, 1-based line number and the line text (capped); `context: N` adds N lines \
         around each match (merged blocks, like `rg -C N`). Binary files are skipped, \
         the walk is depth-capped, and both the matches and the total bytes read are capped. \
         Read-only. Use `local_read_file` to read a whole matched file (it accepts \
         `start_line` / `max_lines` to read a line window)."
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
                    "description": "Maximum number of matching lines counted. Default 200."
                },
                "context": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Lines of context around each match (like `rg -C N`). Overlapping blocks are merged into one result with a `context_lines` array (`{line, text, is_match}`). Default 0 (match line only). Capped at 50."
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
        let context = args
            .get("context")
            .and_then(|v| v.as_u64())
            .map(|n| (n as usize).min(MAX_CONTEXT_LINES))
            .unwrap_or(0);
        let (_sandbox, root) = resolve_root_arg(ctx, &self.inner.sandbox, parsed.root.as_deref())?;
        let per_file_cap = self.inner.cfg.max_file_bytes.max(1);
        let total_cap = self.inner.cfg.max_total_bytes.max(1);

        let rules = walk::WalkRules::from_config(&self.inner.cfg);
        let mut stats = walk::WalkStats::default();
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        let mut files_skipped_binary = 0usize;
        walk::walk(&root, &rules, &mut stats, &mut |item| {
            if let WalkItem::File { path, rel } = item {
                if !glob_matches(&parsed.glob, &rel) {
                    return true;
                }
                if is_binary_path(&path) {
                    files_skipped_binary += 1;
                    return true;
                }
                files.push((path, rel));
            }
            true
        });

        let mut results: Vec<Value> = Vec::new();
        let mut match_count = 0usize;
        let mut files_searched = 0usize;
        let mut files_unreadable = 0usize;
        let mut bytes_read = 0usize;
        let mut bytes_capped = false;
        let mut truncated = false;

        for (path, rel) in files {
            if match_count >= max_matches || bytes_read >= total_cap {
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
            let lines: Vec<&str> = text.lines().collect();
            let mut idxs: Vec<usize> = Vec::new();
            for (idx, line) in lines.iter().enumerate() {
                if line.contains(pattern) {
                    idxs.push(idx);
                    match_count += 1;
                    if match_count >= max_matches {
                        truncated = true;
                        break;
                    }
                }
            }
            if idxs.is_empty() {
                continue;
            }
            if context == 0 {
                for i in idxs {
                    results.push(json!({
                        "path": rel,
                        "line": i + 1,
                        "text": cap_line(lines[i]),
                    }));
                }
            } else {
                // Merge matches whose context windows overlap or
                // touch into one block (like rg -C).
                let mut blocks: Vec<(usize, usize, usize)> = Vec::new();
                for &i in &idxs {
                    let start = i.saturating_sub(context);
                    let end = (i + context).min(lines.len() - 1);
                    match blocks.last_mut() {
                        Some(b) if start <= b.1 + 1 => b.1 = b.1.max(end),
                        _ => blocks.push((start, end, i)),
                    }
                }
                for (start, end, first) in blocks {
                    let context_lines: Vec<Value> = (start..=end)
                        .map(|n| {
                            json!({
                                "line": n + 1,
                                "text": cap_line(lines[n]),
                                "is_match": idxs.contains(&n),
                            })
                        })
                        .collect();
                    results.push(json!({
                        "path": rel,
                        "line": first + 1,
                        "text": cap_line(lines[first]),
                        "context_lines": context_lines,
                    }));
                }
            }
        }

        Ok(ok(json!({
            "root": root.display().to_string(),
            "pattern": pattern,
            "glob": parsed.glob,
            "context": context,
            "matches": match_count,
            "truncated": truncated,
            "max_matches": max_matches,
            "files_searched": files_searched,
            "files_skipped_binary": files_skipped_binary,
            "skipped_entries": stats.skipped_entries,
            "files_skipped_symlink": stats.skipped_symlink,
            "files_unreadable": files_unreadable + stats.skipped_unreadable,
            "bytes_read": bytes_read,
            "bytes_capped": bytes_capped,
            "max_total_bytes": total_cap,
            "results": results,
        })))
    }
}

fn glob_matches(glob: &Option<String>, rel: &str) -> bool {
    match glob {
        None => true,
        Some(g) => glob_match(g, rel),
    }
}

fn read_prefix(path: &Path, cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(cap.min(1 << 20));
    f.take(cap as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

fn cap_line(line: &str) -> String {
    let capped: String = line.chars().take(MAX_LINE_CHARS).collect();
    if line.chars().count() > MAX_LINE_CHARS {
        format!("{capped}…")
    } else {
        capped
    }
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
    async fn grep_context_merges_overlapping_blocks() {
        let tmp = Tmp::new();
        // main.rs: line 2 has the needle; lib.rs: line 1; guide.md: line 2.
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({
                    "root": tmp.0.to_string_lossy(),
                    "pattern": "needle",
                    "glob": "src/*.rs",
                    "context": 1,
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["matches"], 2);
        let results = v["data"]["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        let main = results.iter().find(|r| r["path"] == "src/main.rs").unwrap();
        assert_eq!(main["line"], 2);
        let ctx = main["context_lines"].as_array().unwrap();
        assert_eq!(ctx.len(), 3); // lines 1..=3
        assert_eq!(ctx[0]["line"], 1);
        assert_eq!(ctx[0]["is_match"], false);
        assert_eq!(ctx[1]["line"], 2);
        assert_eq!(ctx[1]["is_match"], true);
        assert_eq!(ctx[2]["line"], 3);
    }

    #[tokio::test]
    async fn grep_context_merges_close_matches_into_one_block() {
        let tmp = Tmp::new();
        std::fs::write(tmp.0.join("two.rs"), "needle\nmid\nneedle\nend\n").unwrap();
        let a = agent(&tmp.0);
        let out = a
            .invoke(
                &ctx(),
                json!({
                    "root": tmp.0.to_string_lossy(),
                    "pattern": "needle",
                    "glob": "two.rs",
                    "context": 1,
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["matches"], 2);
        let results = v["data"]["results"].as_array().unwrap();
        // lines 1 and 3 with context 1 → blocks [0..2] and [2..3] touch → merged
        assert_eq!(results.len(), 1);
        let ctx = results[0]["context_lines"].as_array().unwrap();
        assert_eq!(ctx.len(), 4);
        assert_eq!(ctx[0]["is_match"], true);
        assert_eq!(ctx[2]["is_match"], true);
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

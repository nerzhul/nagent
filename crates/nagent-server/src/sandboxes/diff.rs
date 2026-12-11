//! Read-only `git diff` runner + unified-diff parser for the sandbox /
//! run diff endpoints (plan 1797854580000 phase 1).
//!
//! Git is only ever invoked with read-only verbs (`diff`, `numstat`,
//! `rev-parse`) — no remote verb, no credential (local reads need
//! none, AGENTS.md §6). The child env is scrubbed exactly like
//! `clone.rs::git_read`: `PATH` + `HOME` only.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

pub const MAX_DIFF_FILES: usize = 200;
pub const MAX_HUNKS_PER_FILE: usize = 50;
pub const MAX_DIFF_BYTES: usize = 256 * 1024;
pub const MAX_PATCH_BYTES: usize = 1024 * 1024;
const GIT_DIFF_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, Serialize)]
pub struct DiffLine {
    /// ' ', '+' or '-'.
    pub prefix: char,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffHunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// "modified" | "added" | "deleted" | "renamed".
    pub status: String,
    pub added: u64,
    pub deleted: u64,
    pub hunks: Vec<DiffHunk>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffStats {
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffResult {
    pub repo: String,
    pub base: String,
    pub files: Vec<DiffFile>,
    pub stats: DiffStats,
    pub truncated: bool,
}

/// Run one git call in `dir` with a scrubbed env and a capped stdout.
async fn git_capture(dir: &Path, args: &[&str], cap: usize) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", std::env::var_os("HOME").unwrap_or_default());
    let mut child = cmd.spawn().map_err(|e| format!("git spawn failed: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let read = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = tokio::io::AsyncReadExt::read(&mut stdout, &mut chunk).await?;
            if n == 0 {
                break;
            }
            if buf.len() + n > cap {
                buf.extend_from_slice(&chunk[..cap - buf.len()]);
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok::<Vec<u8>, std::io::Error>(buf)
    };
    let out = tokio::time::timeout(Duration::from_millis(GIT_DIFF_TIMEOUT_MS), async {
        let buf = read.await?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((buf, status))
    })
    .await
    .map_err(|_| "git timed out".to_string())?
    .map_err(|e| format!("git failed: {e}"))?;
    if !out.1.success() {
        return Err("git exited non-zero".to_string());
    }
    String::from_utf8(out.0).map_err(|e| format!("git output not utf-8: {e}"))
}

/// A `base` ref must be a single non-flag token; it is verified with
/// `rev-parse` before use so a bogus value can never reach the diff.
pub fn validate_base(base: &str) -> Result<(), String> {
    if base.is_empty() || base.starts_with('-') {
        return Err("invalid base ref".to_string());
    }
    if base.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("invalid base ref".to_string());
    }
    Ok(())
}

/// Resolve the diff base: explicit `base` (validated + verified),
/// else the clone-time commit, else `HEAD`.
pub async fn resolve_base(
    repo_dir: &Path,
    requested: Option<&str>,
    clone_commit: Option<&str>,
) -> Result<String, String> {
    if let Some(b) = requested {
        validate_base(b)?;
        let ok = git_capture(
            repo_dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{b}^{{commit}}"),
            ],
            4096,
        )
        .await
        .is_ok();
        if !ok {
            return Err(format!("base `{b}` does not resolve to a commit"));
        }
        return Ok(b.to_string());
    }
    if let Some(c) = clone_commit
        && git_capture(
            repo_dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{c}^{{commit}}"),
            ],
            4096,
        )
        .await
        .is_ok()
    {
        return Ok(c.to_string());
    }
    Ok("HEAD".to_string())
}

fn numstat_map(numstat: &str) -> std::collections::HashMap<String, (u64, u64)> {
    let mut map = std::collections::HashMap::new();
    for line in numstat.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let a = added.parse::<u64>().unwrap_or(0);
        let d = deleted.parse::<u64>().unwrap_or(0);
        map.insert(path.to_string(), (a, d));
    }
    map
}

/// Parse a unified diff into files/hunks/lines, applying the caps.
/// Over-cap content is dropped and `truncated` is set — never an error.
fn parse_unified_diff(patch: &str, numstat: &str) -> (Vec<DiffFile>, DiffStats, bool) {
    let stats_by_path = numstat_map(numstat);
    let mut files: Vec<DiffFile> = Vec::new();
    let mut truncated = false;
    let mut cur: Option<DiffFile> = None;
    let mut cur_hunk: Option<DiffHunk> = None;
    let mut total_bytes = 0usize;

    for line in patch.lines() {
        total_bytes += line.len() + 1;
        if total_bytes > MAX_DIFF_BYTES {
            truncated = true;
            break;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let (Some(h), Some(f)) = (cur_hunk.take(), cur.as_mut()) {
                if f.hunks.len() < MAX_HUNKS_PER_FILE {
                    f.hunks.push(h);
                } else {
                    truncated = true;
                }
            }
            if let Some(f) = cur.take() {
                files.push(f);
                if files.len() >= MAX_DIFF_FILES {
                    truncated = true;
                }
            }
            let mut parts = rest.splitn(2, ' ');
            let a = parts.next().unwrap_or("").trim_start_matches("a/");
            let b = parts.next().unwrap_or("").trim_start_matches("b/");
            cur = Some(DiffFile {
                path: b.to_string(),
                old_path: if a == b { None } else { Some(a.to_string()) },
                status: "modified".to_string(),
                added: 0,
                deleted: 0,
                hunks: Vec::new(),
            });
            continue;
        }
        let Some(f) = cur.as_mut() else { continue };
        if line.starts_with("new file mode") {
            f.status = "added".to_string();
        } else if line.starts_with("deleted file mode") {
            f.status = "deleted".to_string();
        } else if let Some(rest) = line.strip_prefix("rename from ") {
            f.status = "renamed".to_string();
            f.old_path = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("@@") {
            if let Some(h) = cur_hunk.take() {
                if f.hunks.len() < MAX_HUNKS_PER_FILE {
                    f.hunks.push(h);
                } else {
                    truncated = true;
                }
            }
            cur_hunk = Some(DiffHunk {
                header: format!("@@{rest}"),
                lines: Vec::new(),
            });
        } else if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("index ")
        {
            // file headers, not hunk content
        } else if let Some(h) = cur_hunk.as_mut() {
            let (prefix, text) = match line.chars().next() {
                Some(p @ ('+' | '-' | ' ')) => (p, &line[1..]),
                Some('\\') => ('\\', &line[1..]),
                _ => (' ', line),
            };
            h.lines.push(DiffLine {
                prefix,
                text: text.to_string(),
            });
        }
    }
    if let (Some(h), Some(f)) = (cur_hunk.take(), cur.as_mut()) {
        f.hunks.push(h);
    }
    if let Some(f) = cur.take() {
        files.push(f);
    }
    let mut added = 0u64;
    let mut deleted = 0u64;
    for f in &mut files {
        let (a, d) = stats_by_path.get(&f.path).copied().unwrap_or((0, 0));
        f.added = a;
        f.deleted = d;
        added += a;
        deleted += d;
    }
    let stats = DiffStats {
        files: files.len(),
        added,
        deleted,
    };
    (files, stats, truncated)
}

/// JSON diff of the working tree against `base` in `repo_dir`.
pub async fn git_diff_json(
    repo_dir: &Path,
    base: &str,
    repo_name: &str,
) -> Result<DiffResult, String> {
    let numstat = git_capture(
        repo_dir,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--numstat",
            base,
            "--",
        ],
        MAX_DIFF_BYTES,
    )
    .await?;
    let patch = git_capture(
        repo_dir,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=3",
            base,
            "--",
        ],
        MAX_DIFF_BYTES,
    )
    .await?;
    let (files, stats, truncated) = parse_unified_diff(&patch, &numstat);
    Ok(DiffResult {
        repo: repo_name.to_string(),
        base: base.to_string(),
        files,
        stats,
        truncated,
    })
}

/// Raw patch download (`format=patch`), capped at `MAX_PATCH_BYTES`.
pub async fn git_diff_patch(repo_dir: &Path, base: &str) -> Result<(String, bool), String> {
    let patch = git_capture(
        repo_dir,
        &["diff", "--no-color", "--no-ext-diff", base, "--"],
        MAX_PATCH_BYTES,
    )
    .await?;
    let truncated = patch.len() >= MAX_PATCH_BYTES;
    Ok((patch, truncated))
}

/// Canonical repo dir for `dest` under the sandbox's `git/` dir,
/// refusing symlinks and escapes (same rules as repo deletion).
pub fn resolve_repo_dir(git_canon: &Path, dest: &str) -> Result<PathBuf, String> {
    crate::sandboxes::clone::resolve_repo_for_delete(git_canon, dest)
}

/// Outcome of a diff request, turned into an HTTP response by the
/// route layer (JSON body or patch download).
#[derive(Debug)]
pub enum DiffOutcome {
    Json(DiffResult),
    Patch {
        body: String,
        truncated: bool,
        filename: String,
    },
}

/// Compute the diff for one repo of a sandbox. `git_canon` is the
/// canonical `<root>/git` dir (the caller has already checked it
/// stays under the canonical sandbox `root`).
pub async fn diff_for_repo(
    git_canon: &Path,
    dest: &str,
    base: Option<&str>,
    format: Option<&str>,
) -> Result<DiffOutcome, String> {
    let repo_dir = resolve_repo_dir(git_canon, dest)?;
    let repos = crate::sandboxes::clone::list_repos(git_canon).await;
    let info = repos.iter().find(|r| r.dest == dest);
    diff_for_dir(
        &repo_dir,
        dest,
        base,
        info.and_then(|r| r.commit.as_deref()),
        format,
    )
    .await
}

/// Compute the diff for an explicit repo/worktree directory (the
/// caller has already confined it under the sandbox root — e.g. a
/// per-run worktree, plan 1797854580000 phase 3). `clone_commit` is
/// the clone-time commit used as the default base when `base` is
/// `None`.
pub async fn diff_for_dir(
    repo_dir: &Path,
    repo_name: &str,
    base: Option<&str>,
    clone_commit: Option<&str>,
    format: Option<&str>,
) -> Result<DiffOutcome, String> {
    let base = resolve_base(repo_dir, base, clone_commit).await?;
    if format == Some("patch") {
        let (patch, truncated) = git_diff_patch(repo_dir, &base).await?;
        let short_base: String = base.chars().take(12).collect();
        let mut body = patch;
        if truncated {
            body.push_str("\n# truncated at cap\n");
        }
        Ok(DiffOutcome::Patch {
            body,
            truncated,
            filename: format!("{repo_name}-{short_base}.patch"),
        })
    } else {
        Ok(DiffOutcome::Json(
            git_diff_json(repo_dir, &base, repo_name).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_base_rejects_flags_and_whitespace() {
        assert!(validate_base("main").is_ok());
        assert!(validate_base("--upload-pack=x").is_err());
        assert!(validate_base("").is_err());
        assert!(validate_base("ma in").is_err());
    }

    #[test]
    fn parse_simple_diff() {
        let numstat = "2\t1\tsrc/main.rs\n";
        let patch = "diff --git a/src/main.rs b/src/main.rs\nindex 111..222 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n line1\n-removed\n+added1\n+added2\n line3\n";
        let (files, stats, truncated) = parse_unified_diff(patch, numstat);
        assert!(!truncated);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/main.rs");
        assert_eq!(files[0].added, 2);
        assert_eq!(files[0].deleted, 1);
        assert_eq!(files[0].hunks.len(), 1);
        let prefixes: Vec<char> = files[0].hunks[0].lines.iter().map(|l| l.prefix).collect();
        assert_eq!(prefixes, vec![' ', '-', '+', '+', ' ']);
        assert_eq!(stats.files, 1);
        assert_eq!(stats.added, 2);
        assert_eq!(stats.deleted, 1);
    }

    #[test]
    fn parse_marks_new_and_deleted_files() {
        let patch = "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hello\ndiff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        let (files, _, _) = parse_unified_diff(patch, "");
        assert_eq!(files[0].status, "added");
        assert_eq!(files[1].status, "deleted");
    }

    #[test]
    fn parse_truncates_over_byte_cap() {
        let mut patch = String::from("diff --git a/big b/big\n@@ -1 +1 @@\n");
        while patch.len() <= MAX_DIFF_BYTES + 10 {
            patch.push_str("+xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
        }
        let (_, _, truncated) = parse_unified_diff(&patch, "");
        assert!(truncated);
    }
}

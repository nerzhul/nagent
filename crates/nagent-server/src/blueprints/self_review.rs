//! HL7 — automatic self-review pass over a run's diff.
//!
//! Runs after a successful blueprint run that executed in a per-run
//! worktree, before the run row is finalized (and therefore before
//! any draft-PR creation node downstream could carry the result).
//! The pass checks two things:
//!
//! 1. **Doc sync** (AGENTS.md §5): code / config files changed in the
//!    worktree while `docs/` was not touched.
//! 2. **Verify command**: the `[sandboxes].verify_command` configured
//!    for the run's sandbox (e.g. `cargo test`), run inside the
//!    worktree; a non-zero exit becomes a finding.
//!
//! Findings are returned as a markdown string the run route appends
//! to the run result under `self_review`. The review NEVER fails or
//! blocks the run — the run stays human-approved either way.

use std::path::Path;
use std::time::Duration;

/// Wall-clock cap for the verify command. The run engine already
/// enforced `max_run_seconds` on the run itself; the review gets its
/// own generous bound so a hanging verify command cannot wedge the
/// run-finalization task forever.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(600);

/// Outcome of a self-review pass.
#[derive(Debug)]
pub struct SelfReviewResult {
    /// Markdown-formatted findings, empty when no issues were found.
    pub findings: String,
    /// True when all checks passed.
    pub passed: bool,
}

/// Run the self-review checks against a run's worktree.
///
/// `worktree` is the path to the run's git worktree (where the diff
/// lives). `verify_command` is the sandbox's configured verify
/// command (e.g. `"cargo test"`); `None` skips check 2.
pub async fn run_self_review(worktree: &Path, verify_command: Option<&str>) -> SelfReviewResult {
    let mut findings: Vec<String> = Vec::new();

    // Check 1: doc-sync — code/config files changed while `docs/`
    // stayed untouched. The heuristic is coarse by design (every
    // `.md` counts as "code"); a finding is informational, never a
    // verdict.
    if let Ok(diff_files) = git_diff_files(worktree).await {
        let code_changed = diff_files
            .iter()
            .any(|f| f.ends_with(".rs") || f.ends_with(".toml") || f.ends_with(".md"));
        let docs_changed = diff_files.iter().any(|f| f.starts_with("docs/"));
        if code_changed && !docs_changed {
            findings.push(
                "- **Doc sync**: code/config files changed but `docs/` was not \
                 updated (AGENTS.md §5 requires same-commit doc sync)."
                    .to_string(),
            );
        }
    }

    // Check 2: run the verify command if configured.
    if let Some(cmd) = verify_command {
        match run_verify_command(worktree, cmd).await {
            Ok(output) => {
                if !output.status.success() {
                    findings.push(format!(
                        "- **Verify command failed**: `{cmd}` exited with {}.\n\
                         ```\n{}\n```",
                        output.status.code().unwrap_or(-1),
                        truncate_output(&output.stdout, 2048),
                    ));
                }
            }
            Err(e) => {
                findings.push(format!(
                    "- **Verify command error**: `{cmd}` could not run: {e}"
                ));
            }
        }
    }

    let passed = findings.is_empty();
    let findings_text = if findings.is_empty() {
        String::new()
    } else {
        format!("## Self-review findings\n\n{}", findings.join("\n"))
    };

    SelfReviewResult {
        findings: findings_text,
        passed,
    }
}

/// List files changed in the worktree vs its HEAD commit. An empty
/// list (including the "git failed" case) skips the doc-sync check —
/// the review must never fail the run.
async fn git_diff_files(worktree: &Path) -> Result<Vec<String>, std::io::Error> {
    let output = tokio::process::Command::new("git")
        .args(["diff", "--name-only", "HEAD"])
        .current_dir(worktree)
        .output()
        .await?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().map(str::to_string).collect())
}

/// Run the verify command in the worktree, bounded by
/// [`VERIFY_TIMEOUT`].
///
/// The command is split on whitespace — no shell quoting support.
/// Verify commands are operator-configured (`[sandboxes]`), so a
/// value with embedded quotes or pipes is a misconfiguration that
/// surfaces as a verify error finding, not a silent surprise.
async fn run_verify_command(
    worktree: &Path,
    cmd: &str,
) -> Result<std::process::Output, std::io::Error> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty verify command",
        ));
    }
    let child = tokio::process::Command::new(parts[0])
        .args(&parts[1..])
        .current_dir(worktree)
        .output();
    match tokio::time::timeout(VERIFY_TIMEOUT, child).await {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "verify command exceeded the {}s cap",
                VERIFY_TIMEOUT.as_secs()
            ),
        )),
    }
}

/// Truncate raw command output for the findings block, slicing at a
/// char boundary so a multi-byte UTF-8 sequence is never split.
fn truncate_output(s: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(s);
    if text.len() <= max {
        return text.into_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated]", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a git command in `dir`, asserting success. The `-c user.*`
    /// overrides on commits keep the fixture commits isolated from
    /// whatever identity the test host has configured — the fixture
    /// repo is a tempdir and is never pushed anywhere.
    async fn git(root: &Path, args: &[&str]) {
        let output = tokio::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .await
            .expect("git must run");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    async fn write_file(dir: &Path, name: &str, content: &str) {
        if let Some((parent, _)) = name.rsplit_once('/') {
            tokio::fs::create_dir_all(dir.join(parent)).await.unwrap();
        }
        tokio::fs::write(dir.join(name), content).await.unwrap();
    }

    /// Init a throwaway git repo with one seed commit so `HEAD` exists
    /// (`git diff HEAD` needs a commit to compare against).
    async fn init_repo(dir: &Path) {
        write_file(dir, "seed.txt", "seed\n").await;
        git(dir, &["init", "-q"]).await;
        git(dir, &["add", "."]).await;
        git(
            dir,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "init",
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn self_review_detects_missing_doc_sync() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init_repo(root).await;
        write_file(root, "src/main.rs", "fn main() {}\n").await;
        git(root, &["add", "."]).await;
        git(
            root,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "add main",
            ],
        )
        .await;
        // Modify the code file without touching docs/.
        write_file(
            root,
            "src/main.rs",
            "fn main() { println!(\"changed\"); }\n",
        )
        .await;

        let result = run_self_review(root, None).await;
        assert!(!result.passed);
        assert!(
            result.findings.contains("Doc sync"),
            "findings must mention the doc-sync gap: {}",
            result.findings
        );
    }

    #[tokio::test]
    async fn self_review_passes_when_no_issues() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init_repo(root).await;
        // Clean worktree + no verify command → nothing to report.
        let result = run_self_review(root, None).await;
        assert!(result.passed);
        assert!(result.findings.is_empty());
    }

    #[tokio::test]
    async fn self_review_passes_when_docs_cover_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init_repo(root).await;
        write_file(root, "src/main.rs", "fn main() {}\n").await;
        write_file(root, "docs/architecture.md", "# arch\n").await;
        git(root, &["add", "."]).await;
        git(
            root,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "add code + docs",
            ],
        )
        .await;
        // Modify both the code file and the docs file.
        write_file(root, "src/main.rs", "fn main() { println!(\"x\"); }\n").await;
        write_file(root, "docs/architecture.md", "# arch\nupdated\n").await;

        let result = run_self_review(root, None).await;
        assert!(
            result.passed,
            "docs changed alongside code: {}",
            result.findings
        );
    }

    #[tokio::test]
    async fn self_review_reports_verify_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init_repo(root).await;
        // `git rev-parse` on a missing ref exits non-zero — a
        // deterministic failing "verify command" that needs no
        // external binary beyond git itself.
        let result = run_self_review(root, Some("git rev-parse --verify no-such-ref-xyz")).await;
        assert!(!result.passed);
        assert!(
            result.findings.contains("Verify command failed"),
            "{}",
            result.findings
        );
    }

    #[tokio::test]
    async fn self_review_passes_when_verify_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        init_repo(root).await;
        let result = run_self_review(root, Some("git status")).await;
        assert!(result.passed, "{}", result.findings);
    }

    #[test]
    fn truncate_output_respects_char_boundary() {
        // "héllo": h@0, é@1..2, l@3, l@4, o@5. A cap of 2 lands
        // inside the two-byte é — the truncation must back off to
        // the previous boundary instead of panicking.
        let s = "héllo".as_bytes().to_vec();
        let t = truncate_output(&s, 2);
        assert_eq!(t, "h…[truncated]");
        assert!(std::str::from_utf8(t.as_bytes()).is_ok());
    }

    #[test]
    fn truncate_output_leaves_short_text_alone() {
        let s = b"short".to_vec();
        assert_eq!(truncate_output(&s, 100), "short");
    }
}

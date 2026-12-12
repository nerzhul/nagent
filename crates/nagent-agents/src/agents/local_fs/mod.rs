//! `local_fs` agent family (plan 1795894436141 residual §2, plus
//! the P0-4 write tools) — chat tools over the server's local
//! filesystem:
//!
//! | Tool | Purpose | Feature |
//! | --- | --- | --- |
//! | `local_list_files` | Recursively list files under an allowed root (optional glob filter), capped. | `local-fs-agent` |
//! | `local_read_file` | Read one text file under an allowed root, byte-capped; `start_line`/`max_lines` read a line window. | `local-fs-agent` |
//! | `local_find` | Find files by basename glob, mtime-sorted, capped. | `local-fs-agent` |
//! | `local_grep` | Literal content search with line numbers, optional `context` lines, capped. | `local-fs-agent` |
//! | `local_write_file` | Create / overwrite one text file under an allowed root, byte-capped, atomic write. | `local-write-agent` |
//! | `local_edit_file` | Exact string replacement in one existing text file, byte-capped, atomic write. | `local-write-agent` |
//!
//! The read tools only `read_dir` / `metadata` / `open`+`read`. The
//! write tools (the `local-write-agent` cargo feature, part of
//! `all-agents`) add `write`+`rename` through the same
//! sandbox, always behind per-call confirmation; there is no
//! shell and no delete.
//!
//! ## Sandbox (the security model)
//!
//! Every path goes through [`sandbox::FsSandbox`]: the `root`
//! argument must be exactly one of the operator-configured
//! `[agents.local_fs].allowed_roots`, and the `path` argument is
//! validated lexically (no `..`, no absolute paths), checked for
//! symlink components (refused unless `follow_symlinks = true`), and
//! finally canonicalised and required to stay inside the canonical
//! root. Writes to a not-yet-existing target go through
//! [`sandbox::FsSandbox::resolve_new_target`], which anchors the
//! canonical check on the deepest existing ancestor and never lets
//! the final component be a symlink. A path that escapes the root
//! at any layer is refused with [`AgentError::SandboxDenied`] —
//! the tools can never touch anything outside the configured
//! sandbox, even via `../` traversal or a symlink planted inside
//! the root. An empty `allowed_roots` disables the feature
//! entirely (the descriptor table refuses to register the agents).
//!
//! ## Caps
//!
//! `max_file_bytes` per file read, `max_total_bytes` per call,
//! `max_files` per listing, `max_write_bytes` per write/edit, plus
//! a hard recursion depth ([`sandbox::MAX_LIST_DEPTH`]). Extensions
//! on the binary skip list ([`sandbox::BINARY_EXTENSIONS`]) are
//! never returned as content nor written/edited. The three walkers
//! share the `walk` module and its skip set (`.git`, operator `skip_dirs`,
//! auto-detected project build dirs and slash-less `.gitignore`
//! patterns when `detect_project_dirs` is on); the skip applies to
//! walking only, an explicit `path` stays readable.
//!
//! ## Confirmation posture
//!
//! Every tool touches the user's disk, so every call surfaces the
//! inline approval card (strict per-call; the session-wide override
//! applies). Read output is treated as untrusted (a file in a
//! cloned repo can carry prompt injection), so the tool loop wraps
//! read results in the untrusted-input fence; write results are
//! metadata-only envelopes and are not fenced.

#[cfg(feature = "local-write-agent")]
pub mod delete_file;
#[cfg(feature = "local-write-agent")]
pub mod edit_file;
pub mod find_file;
pub mod grep_file;
pub mod list_files;
pub mod read_file;
pub mod sandbox;
pub(crate) mod walk;
#[cfg(feature = "local-write-agent")]
pub mod write_file;

#[cfg(feature = "local-write-agent")]
pub use delete_file::DeleteFileAgent;
#[cfg(feature = "local-write-agent")]
pub use edit_file::EditFileAgent;
pub use find_file::FindFileAgent;
pub use grep_file::GrepFileAgent;
pub use list_files::ListFilesAgent;
pub use read_file::ReadFileAgent;
pub use sandbox::FsSandbox;
#[cfg(feature = "local-write-agent")]
pub use write_file::WriteFileAgent;

use serde_json::{Value, json};

use crate::LocalFsAgentConfig;
use crate::agents::{AgentError, ConfirmationDecision};

/// Shared argument parsing for the tools: the optional `root`
/// string (plan 1796759253278: omitted = the active dev sandbox, when
/// one is attached to the session/task) and the optional `path` /
/// `glob` strings.
pub(crate) struct CommonArgs {
    pub root: Option<String>,
    pub path: Option<String>,
    pub glob: Option<String>,
}

pub(crate) fn parse_common(args: &Value) -> Result<CommonArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let root = obj
        .get("root")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let path = obj
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let glob = obj
        .get("glob")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(CommonArgs { root, path, glob })
}

/// Resolve the `root` argument against the effective sandbox (plan
/// 1796759253278): when the caller omits `root`, the active dev
/// sandbox root from the `UserContext` is used; without an active
/// sandbox the argument is required. An explicit `root` is validated
/// against the *extended* sandbox (operator `allowed_roots` ∪ the
/// active sandbox root), so passing the sandbox root explicitly keeps
/// working. The "feature disabled" check also runs on the extended
/// sandbox: with an active dev sandbox its root alone is enough, the
/// operator does not have to list the sandbox base dir in
/// [agents.local_fs].allowed_roots.
pub(crate) fn resolve_root_arg(
    ctx: &crate::agents::UserContext,
    sandbox: &FsSandbox,
    root: Option<&str>,
) -> Result<(FsSandbox, std::path::PathBuf), AgentError> {
    let effective = match ctx.sandbox_root() {
        Some(r) => sandbox.extend(r.to_path_buf()),
        None => sandbox.clone(),
    };
    if !effective.is_enabled() {
        return Err(AgentError::AgentFailed(
            "local-fs is disabled: [agents.local_fs].allowed_roots is empty and no dev \
             sandbox is active"
                .into(),
        ));
    }
    match root {
        Some(r) => Ok((effective.clone(), effective.resolve_root(r)?)),
        None => match ctx.sandbox_root() {
            Some(r) => Ok((effective, r.to_path_buf())),
            None => Err(AgentError::InvalidArguments(
                "`root` (string) is required when no dev sandbox is active — one of the \
                 configured allowed_roots"
                    .into(),
            )),
        },
    }
}

/// "Feature disabled" guard for the no-sandbox path of `local_exec`
/// (the fs read/write tools check the *effective* sandbox — operator
/// roots ∪ active dev sandbox root — inside [`resolve_root_arg`]
/// instead, so an active sandbox root suffices even when
/// `allowed_roots` is empty). A directly-constructed agent (tests)
/// still fails closed with a clear error instead of
/// reading the whole disk. Gated on `local-exec-agent`: it is the
/// only caller.
#[cfg(feature = "local-exec-agent")]
pub(crate) fn ensure_enabled(sandbox: &FsSandbox) -> Result<(), AgentError> {
    if sandbox.is_enabled() {
        Ok(())
    } else {
        Err(AgentError::AgentFailed(
            "local-fs is disabled: [agents.local_fs].allowed_roots is empty".into(),
        ))
    }
}

/// Confirmation reason shared by both tools — names the tool, the
/// root and (for reads) the path so the approval card is specific.
/// Never contains file contents.
pub(crate) fn confirm_reason(tool: &str, root: &str, path: Option<&str>) -> ConfirmationDecision {
    let target = match path {
        Some(p) => format!("`{p}` under `{root}`"),
        None => format!("the tree under `{root}`"),
    };
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` reads the server's local filesystem ({target}). The user must \
             explicitly confirm in chat before this call runs. Wait for the user to click \
             \"Autoriser\" in the chat UI; the tool will execute on their next message and \
             you will see its result then."
        ),
    }
}

/// Confirmation reason shared by the write tools — names the tool,
/// the root, the path and a caller-capped content preview so the
/// approval card shows exactly what will be written. Never
/// contains anything read back from disk.
#[cfg(feature = "local-write-agent")]
pub(crate) fn confirm_write_reason(
    tool: &str,
    root: &str,
    path: &str,
    preview: &str,
) -> ConfirmationDecision {
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` writes to the server's local filesystem (`{path}` under `{root}`) \
             with this content: {preview}. The user must explicitly confirm in chat \
             before this call runs. Wait for the user to click \"Allow\" in the chat \
             UI; the tool will execute on their next message and you will see its \
             result then."
        ),
    }
}

/// Atomic file write: write to a uniquely-named temp file in the
/// SAME directory (so `rename` stays on the same filesystem), then
/// `rename` over the target. A crash mid-write leaves either the
/// old file or the new one, never a truncated mix. When
/// `preserve_permissions` is set and the target already exists, the
/// target's permissions are copied to the temp file first so an
/// overwrite (e.g. `local_edit_file`) does not drop the executable
/// bit. On any error the temp file is removed best-effort.
#[cfg(feature = "local-write-agent")]
pub(crate) fn atomic_write(
    target: &std::path::Path,
    content: &[u8],
    preserve_permissions: bool,
) -> Result<(), AgentError> {
    let file_name = target.file_name().ok_or_else(|| {
        AgentError::AgentFailed(format!(
            "cannot write `{}`: not a file path",
            target.display()
        ))
    })?;
    let tmp = target.with_file_name(format!(
        ".{}.nagent-tmp-{}",
        file_name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let result = (|| -> std::io::Result<()> {
        std::fs::write(&tmp, content)?;
        if preserve_permissions && let Ok(meta) = std::fs::metadata(target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, target)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(AgentError::AgentFailed(format!(
            "cannot write `{}`: {e}",
            target.display()
        )));
    }
    Ok(())
}

/// The LLM-facing description of the configured roots, embedded in
/// both tools' `root` parameter description so the model knows which
/// roots exist without a discovery call.
pub(crate) fn roots_description(sandbox: &FsSandbox) -> String {
    let list = sandbox
        .roots()
        .iter()
        .map(|r| format!("`{}`", r.display()))
        .collect::<Vec<_>>()
        .join(", ");
    if list.is_empty() {
        // The tools still register when [sandboxes] is on — the
        // active dev sandbox root is then the only usable root.
        "No operator-configured allowed roots; only the active dev sandbox root is usable"
            .to_string()
    } else {
        format!("One of the operator-configured allowed roots: {list}")
    }
}

/// LLM-facing description of the `root` parameter (plan 1796759253278):
/// optional when a dev sandbox is attached to the session/task — it
/// then defaults to the sandbox root; required otherwise.
pub(crate) fn root_param_description(sandbox: &FsSandbox) -> String {
    format!(
        "{} OPTIONAL when a dev sandbox is attached to the session/task — it then defaults to \
         the sandbox root (and an explicit value must equal it); required otherwise.",
        roots_description(sandbox)
    )
}

/// Render the root for the approval card (plan 1796759253278 P6):
/// when a dev sandbox is active, a root that is the sandbox root is
/// shown as `<sandbox>`; without a sandbox the raw argument is shown.
/// Display only — enforcement stays on absolute paths.
pub(crate) fn display_root(ctx: &crate::agents::UserContext, root_arg: &str) -> String {
    match ctx.sandbox_root() {
        Some(sr) => {
            if root_arg.is_empty() {
                "<sandbox>".to_string()
            } else {
                match std::path::Path::new(root_arg).strip_prefix(sr) {
                    Ok(rel) if !rel.as_os_str().is_empty() => {
                        format!("<sandbox>/{}", rel.display())
                    }
                    _ => "<sandbox>".to_string(),
                }
            }
        }
        None => {
            if root_arg.is_empty() {
                "<root>".to_string()
            } else {
                root_arg.to_string()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LocalFs {
    pub sandbox: std::sync::Arc<FsSandbox>,
    pub cfg: LocalFsAgentConfig,
}

impl LocalFs {
    pub fn from_config(cfg: LocalFsAgentConfig) -> Self {
        Self {
            sandbox: std::sync::Arc::new(FsSandbox::new(&cfg)),
            cfg,
        }
    }
}

pub(crate) fn ok(data: Value) -> String {
    serde_json::to_string(&json!({ "ok": true, "data": data })).expect("json encode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Agent, ServiceRegistry, UserContext};
    use serde_json::json;
    use std::path::PathBuf;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("nagent-localfs-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Build the fixture tree:
    /// ```text
    /// <tmp>/root/            (the allowed root)
    ///   src/main.rs          "fn main() { println!(\"hello\"); }\n"
    ///   src/lib.rs           "pub fn x() {}\n"
    ///   README.md            "# demo\n"
    ///   docs/guide.md        "guide\n"
    ///   bin/app.exe          binary blob
    ///   big.txt              64 bytes of 'A'
    ///   link_inside -> src   (symlink, stays inside)
    ///   link_escape -> <tmp>/outside  (symlink, escapes)
    /// <tmp>/outside/evil.txt "TOP SECRET OUTSIDE\n"
    /// ```
    struct Fixture {
        tmp: TempRoot,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = TempRoot::new();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            root.join("src/main.rs"),
            "fn main() { println!(\"hello\"); }\n",
        )
        .unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        std::fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
        std::fs::write(root.join("bin/app.exe"), [0u8, 159, 146, 150]).unwrap();
        std::fs::write(root.join("big.txt"), "A".repeat(64)).unwrap();
        std::fs::write(outside.join("evil.txt"), "TOP SECRET OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("src", root.join("link_inside")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("link_escape")).unwrap();
        }
        Fixture { tmp, root }
    }

    fn cfg_for(root: &std::path::Path) -> LocalFsAgentConfig {
        LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    fn ctx() -> UserContext {
        UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(ServiceRegistry::empty()),
        )
    }

    #[tokio::test]
    async fn list_happy_path_lists_files_and_skips_binary_and_git() {
        let fx = fixture();
        let agent = ListFilesAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(&ctx(), json!({"root": fx.root.to_string_lossy()}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        let entries = v["data"]["entries"].as_array().unwrap();
        let paths: Vec<&str> = entries
            .iter()
            .filter(|e| e["kind"] == "file")
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"src/main.rs"));
        assert!(paths.contains(&"README.md"));
        assert!(paths.contains(&"docs/guide.md"));
        assert!(
            !paths.iter().any(|p| p.ends_with(".exe")),
            "binary not listed"
        );
        assert_eq!(v["data"]["skipped_binary"], 1);
        assert_eq!(v["data"]["count"], entries.len() as u64);
    }

    #[tokio::test]
    async fn list_glob_filters_rs_files_only() {
        let fx = fixture();
        let agent = ListFilesAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "glob": "**/*.rs"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let entries = v["data"]["entries"].as_array().unwrap();
        let paths: Vec<&str> = entries
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"src/main.rs") && paths.contains(&"src/lib.rs"));
    }

    #[tokio::test]
    async fn list_respects_max_files_cap() {
        let fx = fixture();
        let mut cfg = cfg_for(&fx.root);
        cfg.max_files = 2;
        let agent = ListFilesAgent::from_config(cfg);
        let out = agent
            .invoke(&ctx(), json!({"root": fx.root.to_string_lossy()}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["truncated"], true);
        assert_eq!(v["data"]["max_files"], 2);
    }

    #[tokio::test]
    async fn read_happy_path_returns_content() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "src/main.rs"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["content"], "fn main() { println!(\"hello\"); }\n");
        assert_eq!(v["data"]["truncated"], false);
        assert_eq!(v["data"]["size_bytes"], 33);
    }

    #[tokio::test]
    async fn read_rejects_dotdot_traversal_before_any_read() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        for bad in [
            "../outside/evil.txt",
            "src/../../outside/evil.txt",
            "..",
            "../",
        ] {
            let err = agent
                .invoke(
                    &ctx(),
                    json!({"root": fx.root.to_string_lossy(), "path": bad}),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "expected InvalidArguments for {bad:?}, got {err:?}"
            );
            let msg = err.to_string();
            assert!(
                !msg.contains("TOP SECRET OUTSIDE"),
                "error must never contain file contents: {msg}"
            );
        }
    }

    #[tokio::test]
    async fn read_rejects_absolute_path() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "/etc/passwd"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_refuses_symlink_escape_and_symlink_inside_by_default() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        // Symlink pointing outside the root: refused by the
        // symlink-component check (follow_symlinks = false).
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "link_escape/evil.txt"
                }),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::SandboxDenied(_)),
            "symlink escape must be SandboxDenied, got {err:?}"
        );
        assert!(!err.to_string().contains("TOP SECRET OUTSIDE"));
        // Symlink that stays inside the root is also refused while
        // follow_symlinks = false.
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "link_inside/main.rs"
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn follow_symlinks_true_still_refuses_escape_but_allows_inside() {
        let fx = fixture();
        let mut cfg = cfg_for(&fx.root);
        cfg.follow_symlinks = true;
        let agent = ReadFileAgent::from_config(cfg);
        // Escape: canonical confinement catches it even with
        // follow_symlinks = true.
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "link_escape/evil.txt"
                }),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::SandboxDenied(_)),
            "canonical confinement must hold with follow_symlinks=true, got {err:?}"
        );
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "link_inside/main.rs"
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["data"]["content"].as_str().unwrap().contains("fn main"));
    }

    #[tokio::test]
    async fn root_must_be_one_of_the_allowed_roots() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.tmp.path().to_string_lossy(),
                    "path": "outside/evil.txt"
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": format!("{}/root/..", fx.tmp.path().to_string_lossy()),
                    "path": "src/main.rs"
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = agent
            .invoke(
                &ctx(),
                json!({
                    "root": format!("{}/nope", fx.tmp.path().to_string_lossy()),
                    "path": "src/main.rs"
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn read_binary_extension_refused() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "bin/app.exe"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)));
    }

    #[tokio::test]
    async fn read_directory_and_missing_file_errors() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "src"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "nope.txt"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn read_over_cap_errors_without_leaking_content() {
        let fx = fixture();
        let mut cfg = cfg_for(&fx.root);
        cfg.max_file_bytes = 8;
        let agent = ReadFileAgent::from_config(cfg);
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "big.txt"}),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("64 bytes"),
            "size metadata is safe to surface: {msg}"
        );
        assert!(
            !msg.contains("AAAA"),
            "file contents must never appear in an error: {msg}"
        );
    }

    #[tokio::test]
    async fn read_window_returns_line_range_with_total_lines() {
        let fx = fixture();
        std::fs::write(fx.root.join("lines.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "lines.txt",
                    "start_line": 2,
                    "max_lines": 2
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["content"], "l2\nl3");
        assert_eq!(v["data"]["returned_lines"], 2);
        assert_eq!(v["data"]["total_lines"], 5);
        assert_eq!(v["data"]["truncated"], false);
        // start beyond EOF: empty window, exact total.
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "lines.txt",
                    "start_line": 50
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["content"], "");
        assert_eq!(v["data"]["returned_lines"], 0);
        assert_eq!(v["data"]["total_lines"], 5);
    }

    #[tokio::test]
    async fn read_window_allows_over_cap_files_and_caps_the_window() {
        let fx = fixture();
        std::fs::write(fx.root.join("many.txt"), "a\n".repeat(100)).unwrap();
        let mut cfg = cfg_for(&fx.root);
        cfg.max_file_bytes = 8;
        let agent = ReadFileAgent::from_config(cfg);
        // Legacy whole-file read: over the 8-byte cap → error naming
        // the window escape hatch.
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "many.txt"}),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("start_line"), "got: {err}");
        // Window mode: the file is 200 bytes > 8-byte file cap, but
        // window mode scans up to max_total_bytes to number lines.
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "many.txt",
                    "start_line": 1,
                    "max_lines": 10
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["total_lines"], 100);
        // The returned window is still byte-capped at 8 bytes.
        assert_eq!(v["data"]["returned_bytes"], 7);
        assert_eq!(v["data"]["returned_lines"], 4);
        assert_eq!(v["data"]["truncated"], true);
        assert_eq!(v["data"]["content"], "a\na\na\na");
    }

    #[tokio::test]
    async fn list_skips_build_dirs_of_detected_projects() {
        let fx = fixture();
        // Turn the fixture root into a "Rust project": Cargo.toml
        // makes target/ skippable; a target/ outside a project is not.
        std::fs::write(fx.root.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::create_dir_all(fx.root.join("target/debug")).unwrap();
        std::fs::write(fx.root.join("target/debug/app"), "bin\n").unwrap();
        std::fs::create_dir_all(fx.tmp.path().join("outside/target")).unwrap();
        std::fs::write(fx.tmp.path().join("outside/target/x.txt"), "x\n").unwrap();
        let agent = ListFilesAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(&ctx(), json!({"root": fx.root.to_string_lossy()}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = v["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert!(
            !paths.iter().any(|p| p.starts_with("target/")),
            "got: {paths:?}"
        );
        assert!(paths.contains(&"Cargo.toml"));
        assert_eq!(v["data"]["skipped_entries"], 1);
        // Same tree with detection off: target/ is listed.
        let mut cfg = cfg_for(&fx.root);
        cfg.detect_project_dirs = false;
        let agent = ListFilesAgent::from_config(cfg);
        let out = agent
            .invoke(&ctx(), json!({"root": fx.root.to_string_lossy()}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = v["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert!(
            paths.iter().any(|p| p.starts_with("target/")),
            "got: {paths:?}"
        );
        assert_eq!(v["data"]["skipped_entries"], 0);
    }

    #[tokio::test]
    async fn grep_skips_target_of_rust_project_but_reads_it_explicitly() {
        let fx = fixture();
        std::fs::write(fx.root.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::create_dir_all(fx.root.join("target/debug")).unwrap();
        std::fs::write(fx.root.join("target/debug/gen.rs"), "needle in build dir\n").unwrap();
        std::fs::write(fx.root.join("src/needle.rs"), "needle in src\n").unwrap();
        let agent = GrepFileAgent::from_config(cfg_for(&fx.root));
        let out = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "pattern": "needle"}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = v["data"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["src/needle.rs"]);
        assert_eq!(v["data"]["skipped_entries"], 1);
        // Explicit read of a file under target/ still works.
        let reader = ReadFileAgent::from_config(cfg_for(&fx.root));
        let out = reader
            .invoke(
                &ctx(),
                json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "target/debug/gen.rs"
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["data"]["content"].as_str().unwrap().contains("needle"));
    }

    #[tokio::test]
    async fn empty_allowed_roots_disables_the_feature() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(LocalFsAgentConfig::default());
        assert!(!FsSandbox::new(&LocalFsAgentConfig::default()).is_enabled());
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": fx.root.to_string_lossy(), "path": "src/main.rs"}),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("disabled"));
    }

    // ---- plan 1796759253278: optional root with an active sandbox ----

    fn ctx_with_sandbox(root: &std::path::Path) -> UserContext {
        let mut c = ctx();
        c.set_sandbox(root.to_path_buf(), true, true, None);
        c
    }

    #[test]
    fn resolve_root_arg_requires_root_without_sandbox() {
        let fx = fixture();
        let sb = FsSandbox::new(&cfg_for(&fx.root));
        let err = resolve_root_arg(&ctx(), &sb, None).unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        assert!(err.to_string().contains("no dev sandbox"), "got {err}");
    }

    #[test]
    fn resolve_root_arg_defaults_to_active_sandbox_root() {
        let fx = fixture();
        let sb = FsSandbox::new(&cfg_for(&fx.root));
        let canonical = fx.root.canonicalize().unwrap();
        let c = ctx_with_sandbox(&canonical);
        // Omitted root → the sandbox root; the returned sandbox is
        // the extended one (operator roots ∪ sandbox root).
        let (extended, root) = resolve_root_arg(&c, &sb, None).unwrap();
        assert_eq!(root, canonical);
        assert!(extended.roots().contains(&canonical));
        let (_e, root2) = resolve_root_arg(&c, &sb, Some(&canonical.to_string_lossy())).unwrap();
        assert_eq!(root2, canonical);
        let outside = fx.tmp.path().join("outside").canonicalize().unwrap();
        assert!(resolve_root_arg(&c, &sb, Some(&outside.to_string_lossy())).is_err());
        let (_e, root3) =
            resolve_root_arg(&ctx(), &sb, Some(&canonical.to_string_lossy())).unwrap();
        assert_eq!(root3, canonical);
    }

    #[test]
    fn resolve_root_arg_allows_active_sandbox_with_empty_allowed_roots() {
        // Operator configured NO allowed_roots ([sandboxes] on, so
        // the tools still register): with an active dev sandbox the
        // sandbox root alone must enable the effective sandbox — the
        // sandbox path must NOT have to be listed in local-fs.
        let fx = fixture();
        let empty = FsSandbox::new(&LocalFsAgentConfig::default());
        assert!(!empty.is_enabled());
        let canonical = fx.root.canonicalize().unwrap();
        let c = ctx_with_sandbox(&canonical);
        let (extended, root) = resolve_root_arg(&c, &empty, None).unwrap();
        assert_eq!(root, canonical);
        assert!(extended.is_enabled());
        assert!(extended.roots().contains(&canonical));
        // Without an active sandbox the empty config still fails
        // closed, with or without an explicit root argument.
        let err = resolve_root_arg(&ctx(), &empty, None).unwrap_err();
        assert!(err.to_string().contains("disabled"), "got {err}");
        let err = resolve_root_arg(&ctx(), &empty, Some(&canonical.to_string_lossy())).unwrap_err();
        assert!(err.to_string().contains("disabled"), "got {err}");
    }

    #[tokio::test]
    async fn read_works_in_active_sandbox_with_empty_allowed_roots() {
        // End-to-end version of the operator complaint: empty
        // [agents.local_fs].allowed_roots + [sandboxes] enabled —
        // `root` omitted resolves to the sandbox root and the read
        // succeeds without any local-fs allowed_roots entry.
        let fx = fixture();
        let agent = ReadFileAgent::from_config(LocalFsAgentConfig::default());
        let canonical = fx.root.canonicalize().unwrap();
        let c = ctx_with_sandbox(&canonical);
        let out = agent
            .invoke(&c, json!({ "path": "src/main.rs" }))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert!(
            v["data"]["content"].as_str().unwrap().contains("fn main"),
            "got: {v}"
        );
        assert_eq!(v["data"]["root"], canonical.display().to_string());
        // Same call without an active sandbox still fails closed.
        let err = agent
            .invoke(&ctx(), json!({ "path": "src/main.rs" }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("disabled"), "got {err}");
    }

    #[test]
    fn confirmation_is_required_per_call() {
        let fx = fixture();
        let agent = ReadFileAgent::from_config(cfg_for(&fx.root));
        let decision = agent.requires_confirmation(
            &ctx(),
            &json!({"root": fx.root.to_string_lossy(), "path": "src/main.rs"}),
        );
        match decision {
            ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("local_read_file"));
                assert!(reason.contains("src/main.rs"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert!(agent.allow_session_override());
    }

    #[cfg(feature = "local-write-agent")]
    mod write {
        use super::*;

        #[tokio::test]
        async fn write_creates_new_file_and_nested_parents() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let out = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/nested/deep/new.rs",
                        "content": "pub fn new() {}\n"
                    }),
                )
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["data"]["created"], true);
            assert_eq!(v["data"]["overwritten"], false);
            assert_eq!(v["data"]["size_bytes"], 16);
            assert_eq!(
                std::fs::read_to_string(fx.root.join("src/nested/deep/new.rs")).unwrap(),
                "pub fn new() {}\n"
            );
        }

        #[tokio::test]
        async fn write_refuses_existing_without_overwrite_then_allows() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/main.rs",
                        "content": "evil\n"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            assert!(!err.to_string().contains("fn main"));
            assert!(
                std::fs::read_to_string(fx.root.join("src/main.rs"))
                    .unwrap()
                    .contains("fn main")
            );
            let out = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/main.rs",
                        "content": "replaced\n",
                        "overwrite": true
                    }),
                )
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["data"]["overwritten"], true);
            assert_eq!(
                std::fs::read_to_string(fx.root.join("src/main.rs")).unwrap(),
                "replaced\n"
            );
        }

        #[tokio::test]
        async fn write_rejects_traversal_absolute_binary_and_dir() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            for bad in ["../outside/evil.txt", "src/../../outside/x", "/abs/x", ""] {
                let err = agent
                    .invoke(
                        &ctx(),
                        json!({
                            "root": fx.root.to_string_lossy(),
                            "path": bad,
                            "content": "x"
                        }),
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, AgentError::InvalidArguments(_)),
                    "expected InvalidArguments for {bad:?}, got {err:?}"
                );
            }
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "bin/new.exe",
                        "content": "x"
                    }),
                )
                .await
                .unwrap_err();
            assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src",
                        "content": "x",
                        "overwrite": true
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            assert_eq!(
                std::fs::read_to_string(fx.tmp.path().join("outside/evil.txt")).unwrap(),
                "TOP SECRET OUTSIDE\n"
            );
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn write_never_goes_through_a_symlink() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            for bad in ["link_escape/evil.txt", "link_inside/new.rs"] {
                let err = agent
                    .invoke(
                        &ctx(),
                        json!({
                            "root": fx.root.to_string_lossy(),
                            "path": bad,
                            "content": "x",
                            "overwrite": true
                        }),
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, AgentError::SandboxDenied(_)),
                    "expected SandboxDenied for {bad:?}, got {err:?}"
                );
            }
            assert_eq!(
                std::fs::read_to_string(fx.tmp.path().join("outside/evil.txt")).unwrap(),
                "TOP SECRET OUTSIDE\n",
                "outside file must be untouched"
            );
            assert!(!fx.root.join("src/new.rs").exists());
        }

        #[tokio::test]
        async fn write_over_cap_errors_without_leaking_content() {
            let fx = fixture();
            let mut cfg = cfg_for(&fx.root);
            cfg.max_write_bytes = 8;
            let agent = WriteFileAgent::from_config(cfg);
            let secret = "SUPERSECRET-PAYLOAD";
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "new.txt",
                        "content": secret
                    }),
                )
                .await
                .unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("19 bytes"), "size metadata is safe: {msg}");
            assert!(
                !msg.contains(secret),
                "content must never appear in an error: {msg}"
            );
            assert!(!fx.root.join("new.txt").exists());
        }

        // ---- plan 1796759253278: sandbox write gating + quota ----

        struct RefusingQuota;

        #[async_trait::async_trait]
        impl crate::agents::SandboxQuotaSource for RefusingQuota {
            async fn check_write(&self, _user: uuid::Uuid, incoming: u64) -> Result<(), String> {
                Err(format!("quota exceeded (incoming {incoming} bytes)"))
            }
        }

        #[tokio::test]
        async fn write_in_sandbox_requires_write_capability() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let root = fx.root.canonicalize().unwrap();
            let mut c = ctx();
            c.set_sandbox(root, false, true, None);
            // `root` omitted → resolves to the sandbox root → the
            // write capability gate fires.
            let err = agent
                .invoke(&c, json!({"path": "new.txt", "content": "x"}))
                .await
                .unwrap_err();
            assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
            assert!(err.to_string().contains("write"), "got {err}");
            assert!(!fx.root.join("new.txt").exists());
        }

        #[tokio::test]
        async fn write_in_sandbox_checks_quota_before_writing() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let root = fx.root.canonicalize().unwrap();
            let mut c = ctx();
            c.set_sandbox(root, true, true, Some(std::sync::Arc::new(RefusingQuota)));
            let err = agent
                .invoke(&c, json!({"path": "new.txt", "content": "x"}))
                .await
                .unwrap_err();
            assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
            assert!(err.to_string().contains("quota"), "got {err}");
            assert!(!fx.root.join("new.txt").exists());
        }

        #[tokio::test]
        async fn write_in_sandbox_allowed_when_caps_ok() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let root = fx.root.canonicalize().unwrap();
            let mut c = ctx();
            c.set_sandbox(root, true, true, None);
            let out = agent
                .invoke(&c, json!({"path": "sandbox-file.txt", "content": "ok\n"}))
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["data"]["created"], true);
            assert_eq!(
                std::fs::read_to_string(fx.root.join("sandbox-file.txt")).unwrap(),
                "ok\n"
            );
        }

        #[tokio::test]
        async fn write_requires_confirmation_with_capped_preview() {
            let fx = fixture();
            let agent = WriteFileAgent::from_config(cfg_for(&fx.root));
            let decision = agent.requires_confirmation(
                &ctx(),
                &json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "src/new.rs",
                    "content": "abc"
                }),
            );
            match decision {
                ConfirmationDecision::NeedsConfirmation { reason } => {
                    assert!(reason.contains("local_write_file"));
                    assert!(reason.contains("src/new.rs"));
                    assert!(reason.contains("abc"));
                }
                other => panic!("expected NeedsConfirmation, got {other:?}"),
            }
            // Write output is a metadata-only envelope: not fenced.
            assert!(!agent.untrusted_output());
        }
    }

    #[cfg(feature = "local-write-agent")]
    mod edit {
        use super::*;

        #[tokio::test]
        async fn edit_replaces_single_occurrence() {
            let fx = fixture();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let out = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/main.rs",
                        "old_string": "hello",
                        "new_string": "goodbye"
                    }),
                )
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["data"]["replacements"], 1);
            assert_eq!(v["data"]["size_before"], 33);
            let on_disk = std::fs::read_to_string(fx.root.join("src/main.rs")).unwrap();
            assert!(on_disk.contains("goodbye"));
            assert!(!on_disk.contains("hello"));
        }

        #[tokio::test]
        async fn edit_multiple_occurrences_needs_replace_all() {
            let fx = fixture();
            std::fs::write(fx.root.join("multi.txt"), "ab ab ab\n").unwrap();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "multi.txt",
                        "old_string": "ab",
                        "new_string": "X"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            assert!(
                err.to_string().contains("3 times"),
                "count is safe metadata"
            );
            assert!(!err.to_string().contains("ab ab ab"), "no content echo");
            // Unchanged on disk.
            assert_eq!(
                std::fs::read_to_string(fx.root.join("multi.txt")).unwrap(),
                "ab ab ab\n"
            );
            // replace_all works.
            let out = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "multi.txt",
                        "old_string": "ab",
                        "new_string": "X",
                        "replace_all": true
                    }),
                )
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["data"]["replacements"], 3);
            assert_eq!(
                std::fs::read_to_string(fx.root.join("multi.txt")).unwrap(),
                "X X X\n"
            );
        }

        #[tokio::test]
        async fn edit_old_string_not_found_and_missing_file() {
            let fx = fixture();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/main.rs",
                        "old_string": "no-such-text",
                        "new_string": "x"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            assert!(
                !err.to_string().contains("println"),
                "no file content in errors: {err}"
            );
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "nope.rs",
                        "old_string": "a",
                        "new_string": "b"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
        }

        #[tokio::test]
        async fn edit_rejects_traversal_binary_dir_and_empty_old_string() {
            let fx = fixture();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "../outside/evil.txt",
                        "old_string": "a",
                        "new_string": "b"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "bin/app.exe",
                        "old_string": "a",
                        "new_string": "b"
                    }),
                )
                .await
                .unwrap_err();
            assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src",
                        "old_string": "a",
                        "new_string": "b"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "src/main.rs",
                        "old_string": "",
                        "new_string": "b"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn edit_refuses_symlink_escape_and_preserves_exec_bit() {
            let fx = fixture();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "link_escape/evil.txt",
                        "old_string": "TOP",
                        "new_string": "X"
                    }),
                )
                .await
                .unwrap_err();
            assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
            assert!(
                std::fs::read_to_string(fx.tmp.path().join("outside/evil.txt"))
                    .unwrap()
                    .contains("TOP SECRET OUTSIDE"),
                "outside file untouched"
            );
            use std::os::unix::fs::PermissionsExt;
            let script = fx.root.join("run.sh");
            std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "run.sh",
                        "old_string": "hi",
                        "new_string": "bye"
                    }),
                )
                .await
                .unwrap();
            let mode = std::fs::metadata(&script).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "permissions preserved");
            assert!(std::fs::read_to_string(&script).unwrap().contains("bye"));
        }

        #[tokio::test]
        async fn edit_over_write_cap_aborts_before_writing() {
            let fx = fixture();
            let mut cfg = cfg_for(&fx.root);
            cfg.max_write_bytes = 10;
            let agent = EditFileAgent::from_config(cfg);
            let before = std::fs::read_to_string(fx.root.join("README.md")).unwrap();
            let err = agent
                .invoke(
                    &ctx(),
                    json!({
                        "root": fx.root.to_string_lossy(),
                        "path": "README.md",
                        "old_string": "demo",
                        "new_string": "a-much-longer-replacement"
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "got {err:?}"
            );
            assert!(err.to_string().contains("bytes"), "sizes only: {err}");
            assert_eq!(
                std::fs::read_to_string(fx.root.join("README.md")).unwrap(),
                before,
                "file must be unchanged after an aborted edit"
            );
        }

        #[tokio::test]
        async fn edit_requires_confirmation_and_output_is_not_untrusted() {
            let fx = fixture();
            let agent = EditFileAgent::from_config(cfg_for(&fx.root));
            let decision = agent.requires_confirmation(
                &ctx(),
                &json!({
                    "root": fx.root.to_string_lossy(),
                    "path": "src/main.rs",
                    "old_string": "hello",
                    "new_string": "bye"
                }),
            );
            match decision {
                ConfirmationDecision::NeedsConfirmation { reason } => {
                    assert!(reason.contains("local_edit_file"));
                    assert!(reason.contains("src/main.rs"));
                    assert!(reason.contains("hello"));
                    assert!(reason.contains("bye"));
                }
                other => panic!("expected NeedsConfirmation, got {other:?}"),
            }
            assert!(!agent.untrusted_output());
        }
    }
}

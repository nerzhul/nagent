//! `local_fs` agent family (plan 1795894436141 residual §2) — two
//! **read-only** chat tools over the server's local filesystem:
//!
//! | Tool | Purpose |
//! | --- | --- |
//! | `local_list_files` | Recursively list files under an allowed root (optional glob filter), capped. |
//! | `local_read_file` | Read one text file under an allowed root, byte-capped. |
//!
//! There is deliberately **no shell, no write, no delete** — the
//! tools only `read_dir` / `metadata` / `open`+`read`.
//!
//! ## Sandbox (the security model)
//!
//! Every path goes through [`sandbox::FsSandbox`]: the `root`
//! argument must be exactly one of the operator-configured
//! `[agents.local_fs].allowed_roots`, and the `path` argument is
//! validated lexically (no `..`, no absolute paths), checked for
//! symlink components (refused unless `follow_symlinks = true`), and
//! finally canonicalised and required to stay inside the canonical
//! root. A path that escapes the root at any layer is refused with
//! [`AgentError::SandboxDenied`] — the tool can never read outside
//! the configured sandbox, even via `../` traversal or a symlink
//! planted inside the root. An empty `allowed_roots` disables the
//! feature entirely (the descriptor table refuses to register the
//! agents).
//!
//! ## Caps
//!
//! `max_file_bytes` per file read, `max_total_bytes` per call,
//! `max_files` per listing, plus a hard recursion depth
//! ([`sandbox::MAX_LIST_DEPTH`]). Extensions on the binary skip list
//! ([`sandbox::BINARY_EXTENSIONS`]) are never returned as content.
//!
//! ## Confirmation posture
//!
//! Both tools read the user's disk, so every call surfaces the
//! inline approval card (strict per-call; the session-wide
//! "Toujours pour cette session" override applies). Output is
//! treated as untrusted (a file in a cloned repo can carry prompt
//! injection), so the tool loop wraps the result in the
//! untrusted-input fence.

pub mod list_files;
pub mod read_file;
pub mod sandbox;

pub use list_files::ListFilesAgent;
pub use read_file::ReadFileAgent;
pub use sandbox::FsSandbox;

use serde_json::{Value, json};

use crate::LocalFsAgentConfig;
use crate::agents::{AgentError, ConfirmationDecision};

/// Shared argument parsing for both tools: the required `root`
/// string and the optional `path` / `glob` strings.
pub(crate) struct CommonArgs {
    pub root: String,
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
        .ok_or_else(|| {
            AgentError::InvalidArguments(
                "`root` (string) is required — one of the configured allowed_roots".into(),
            )
        })?
        .to_string();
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

/// Shared "feature disabled" guard — the descriptor table refuses
/// to register the agents when `allowed_roots` is empty, but a
/// directly-constructed agent (tests, direct invoke) still fails
/// closed with a clear error instead of reading the whole disk.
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
    format!("One of the operator-configured allowed roots: {list}")
}

/// Shared config holder: the sandbox plus the raw caps.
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

/// Encode the standard `{"ok": true, "data": …}` envelope.
pub(crate) fn ok(data: Value) -> String {
    serde_json::to_string(&json!({ "ok": true, "data": data })).expect("json encode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Agent, ServiceRegistry, UserContext};
    use serde_json::json;
    use std::path::PathBuf;

    /// Unique temp directory removed on drop.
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
        // Inside link: allowed.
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
        // A different existing directory (the tmp parent) is NOT
        // an allowed root.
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
        // A root arg with `..` is rejected lexically.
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
        // A nonexistent root is rejected.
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
        // Session override stays allowed (default true).
        assert!(agent.allow_session_override());
    }
}

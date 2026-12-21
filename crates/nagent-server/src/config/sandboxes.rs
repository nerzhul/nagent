//! `[sandboxes]` — per-user filesystem dev sandboxes (plan
//! 1796759253278).
//!
//! Each user can create named sandboxes whose on-disk root lives under
//! the operator-configured `base_dir` (`<base_dir>/<user_id>/<id>`).
//! A sandbox can be attached to a chat session or to a task; the
//! `local_*` tools then accept it as an extra per-request root.
//!
//! Fail-closed: `enabled = true` without a `base_dir` is a boot
//! error. The `write_enabled` / `exec_enabled` knobs are
//! `Option<bool>`: when the operator sets them they LOCK the
//! capability for everyone (per-user preferences are ignored);
//! when unset, `user_preferences.sandbox_write` / `sandbox_exec`
//! decide; when both are unset the default is `true`.

use std::path::PathBuf;

use super::{
    ConfigError, env_opt, resolve_csv, resolve_opt_primitive, resolve_opt_string, resolve_primitive,
};

/// "Dev large" command profile for `local_exec` inside a sandbox —
/// the toolchains needed to create / build / test an application.
/// Bare names only; argv is executed directly, no shell.
pub const DEFAULT_SANDBOX_ALLOWED_COMMANDS: &[&str] = &[
    "node",
    "npm",
    "npx",
    "yarn",
    "pnpm",
    "bun",
    "deno",
    "python3",
    "pip3",
    "go",
    "gofmt",
    "gopls",
    "golangci-lint",
    "staticcheck",
    "golint",
    "cargo",
    "rustc",
    "git",
    "make",
    "cmake",
    "rg",
    "grep",
    "sed",
    "tail",
    "head",
    "find",
    "ls",
    "cat",
    "wc",
    "diff",
    "mkdir",
    "touch",
    "cp",
    "mv",
    "ln",
    "tar",
    "unzip",
    "file",
    "which",
    "curl",
    "wget",
];

/// Extra `git` write verbs allowed inside a sandbox (on top of the
/// read-only verbs hardcoded in `local_exec`). Deliberately excludes
/// `push` / `fetch` / `pull` / `remote`: no credential story exists
/// for remotes that does not put a token in argv or the server env.
pub const DEFAULT_SANDBOX_GIT_WRITE_VERBS: &[&str] = &[
    "init", "clone", "add", "commit", "branch", "checkout", "switch", "restore", "mv", "rm",
    "merge", "rebase", "reset", "tag", "stash",
];

/// Default per-user total disk quota across all sandboxes: 50 GiB.
pub const DEFAULT_MAX_TOTAL_BYTES_PER_USER: u64 = 50 * 1024 * 1024 * 1024;

/// Hosts the Sandboxes-tab clone (`POST /api/sandboxes/{id}/clone`)
/// may fetch from. The clone URL is always
/// rebuilt server-side as `https://<host>/<owner>/<repo>.git`, so
/// this list is the only way to steer the clone source.
pub const DEFAULT_GIT_CLONE_HOSTS: &[&str] = &["github.com"];

/// Default per-clone timeout, milliseconds.
pub const DEFAULT_CLONE_TIMEOUT_MS: u64 = 120_000;

/// Default cap on captured stdout / stderr per stream of one clone.
pub const DEFAULT_MAX_CLONE_OUTPUT_BYTES: usize = 64 * 1024;

/// `[sandboxes.git]` — knobs for the Sandboxes-tab GitHub clone (plan
/// 1796827409303).
#[derive(Debug, Clone)]
pub struct SandboxesGitConfig {
    /// Hosts the clone may fetch from. Env
    /// `SANDBOXES_GIT_CLONE_HOSTS` (comma-separated). Default
    /// `["github.com"]`.
    pub clone_hosts: Vec<String>,
    /// Per-clone timeout, milliseconds. Env
    /// `SANDBOXES_GIT_CLONE_TIMEOUT_MS`. Default 120 000.
    pub clone_timeout_ms: u64,
    /// Cap on captured stdout / stderr per stream of one clone.
    /// Env `SANDBOXES_GIT_MAX_CLONE_OUTPUT_BYTES`. Default 64 KiB.
    pub max_clone_output_bytes: usize,
}

impl Default for SandboxesGitConfig {
    fn default() -> Self {
        Self {
            clone_hosts: DEFAULT_GIT_CLONE_HOSTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            clone_timeout_ms: DEFAULT_CLONE_TIMEOUT_MS,
            max_clone_output_bytes: DEFAULT_MAX_CLONE_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SandboxesConfig {
    /// Master switch. Env `SANDBOXES_ENABLED`. Default `false`.
    pub enabled: bool,
    /// Operator root for all sandbox directories. `None` when the
    /// section is off; `Some` always when `enabled` (boot fails
    /// otherwise).
    pub base_dir: Option<PathBuf>,
    /// Per-user total disk quota, bytes. Env
    /// `SANDBOXES_MAX_TOTAL_BYTES`. Default 50 GiB.
    pub max_total_bytes_per_user: u64,
    /// Bare program names `local_exec` may run inside an active
    /// sandbox. Env `SANDBOXES_ALLOWED_COMMANDS` (comma-separated).
    pub allowed_commands: Vec<String>,
    /// Extra `git` write verbs inside an active sandbox. Env
    /// `SANDBOXES_GIT_WRITE_VERBS` (comma-separated).
    pub git_write_verbs: Vec<String>,
    /// Global write lock: `Some(b)` overrides per-user prefs.
    /// Env `SANDBOXES_WRITE_ENABLED`.
    pub write_enabled: Option<bool>,
    /// Global exec lock: `Some(b)` overrides per-user prefs.
    /// Env `SANDBOXES_EXEC_ENABLED`.
    pub exec_enabled: Option<bool>,
    /// an optional command
    /// the tool loop runs after a write round in a sandbox session —
    /// the project's test/lint — and feeds back as a bounded
    /// observation (max 1 auto-run per turn). Whitespace-split into
    /// argv (no shell); `argv[0]` must be in the effective
    /// `allowed_commands` or the run is skipped. Env
    /// `SANDBOXES_VERIFY_COMMAND`. Default `None` (hook off).
    pub verify_command: Option<String>,
    /// `[sandboxes.git]` — GitHub clone from the Sandboxes tab.
    pub git: SandboxesGitConfig,
}

impl Default for SandboxesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_dir: None,
            max_total_bytes_per_user: DEFAULT_MAX_TOTAL_BYTES_PER_USER,
            allowed_commands: DEFAULT_SANDBOX_ALLOWED_COMMANDS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            git_write_verbs: DEFAULT_SANDBOX_GIT_WRITE_VERBS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            write_enabled: None,
            exec_enabled: None,
            verify_command: None,
            git: SandboxesGitConfig::default(),
        }
    }
}

impl SandboxesConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlSandboxesConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        let enabled = resolve_primitive(
            env_opt("SANDBOXES_ENABLED").as_deref(),
            toml.enabled,
            defaults.enabled,
            "SANDBOXES_ENABLED",
        )?;
        let base_dir = resolve_opt_string(
            env_opt("SANDBOXES_BASE_DIR").as_deref(),
            toml.base_dir.as_deref(),
        )
        .map(PathBuf::from);
        // Fail-closed: enabled without a base_dir is a boot error (the
        // subsystem cannot confine anything without a root to confine
        // under).
        if enabled && base_dir.is_none() {
            return Err(ConfigError::InvalidEnv(
                "SANDBOXES_BASE_DIR".into(),
                "[sandboxes].enabled = true requires base_dir (or SANDBOXES_BASE_DIR)".into(),
            ));
        }
        Ok(Self {
            enabled,
            base_dir,
            max_total_bytes_per_user: resolve_primitive(
                env_opt("SANDBOXES_MAX_TOTAL_BYTES").as_deref(),
                toml.max_total_bytes_per_user,
                defaults.max_total_bytes_per_user,
                "SANDBOXES_MAX_TOTAL_BYTES",
            )?,
            allowed_commands: resolve_csv(
                env_opt("SANDBOXES_ALLOWED_COMMANDS").as_deref(),
                toml.allowed_commands,
                defaults.allowed_commands,
            ),
            git_write_verbs: resolve_csv(
                env_opt("SANDBOXES_GIT_WRITE_VERBS").as_deref(),
                toml.git_write_verbs,
                defaults.git_write_verbs,
            ),
            write_enabled: resolve_opt_primitive(
                env_opt("SANDBOXES_WRITE_ENABLED").as_deref(),
                toml.write_enabled,
                "SANDBOXES_WRITE_ENABLED",
            )?,
            exec_enabled: resolve_opt_primitive(
                env_opt("SANDBOXES_EXEC_ENABLED").as_deref(),
                toml.exec_enabled,
                "SANDBOXES_EXEC_ENABLED",
            )?,
            verify_command: resolve_opt_string(
                env_opt("SANDBOXES_VERIFY_COMMAND").as_deref(),
                toml.verify_command.as_deref(),
            ),
            git: {
                let git_toml = toml.git.clone().unwrap_or_default();
                SandboxesGitConfig {
                    clone_hosts: resolve_csv(
                        env_opt("SANDBOXES_GIT_CLONE_HOSTS").as_deref(),
                        git_toml.clone_hosts,
                        defaults.git.clone_hosts,
                    ),
                    clone_timeout_ms: resolve_primitive(
                        env_opt("SANDBOXES_GIT_CLONE_TIMEOUT_MS").as_deref(),
                        git_toml.clone_timeout_ms,
                        defaults.git.clone_timeout_ms,
                        "SANDBOXES_GIT_CLONE_TIMEOUT_MS",
                    )?,
                    max_clone_output_bytes: resolve_primitive(
                        env_opt("SANDBOXES_GIT_MAX_CLONE_OUTPUT_BYTES").as_deref(),
                        git_toml.max_clone_output_bytes,
                        defaults.git.max_clone_output_bytes,
                        "SANDBOXES_GIT_MAX_CLONE_OUTPUT_BYTES",
                    )?,
                }
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_by_default_and_no_base_dir_required() {
        let cfg = SandboxesConfig::from_env_with_toml(None).unwrap();
        assert!(!cfg.enabled);
        assert!(cfg.base_dir.is_none());
        assert_eq!(
            cfg.max_total_bytes_per_user,
            DEFAULT_MAX_TOTAL_BYTES_PER_USER
        );
        assert!(cfg.write_enabled.is_none());
        assert!(cfg.exec_enabled.is_none());
        assert!(cfg.allowed_commands.contains(&"git".to_string()));
        assert!(cfg.git_write_verbs.contains(&"clone".to_string()));
        assert!(!cfg.git_write_verbs.contains(&"push".to_string()));
        assert_eq!(cfg.git.clone_hosts, vec!["github.com".to_string()]);
        assert_eq!(cfg.git.clone_timeout_ms, DEFAULT_CLONE_TIMEOUT_MS);
        assert_eq!(
            cfg.git.max_clone_output_bytes,
            DEFAULT_MAX_CLONE_OUTPUT_BYTES
        );
    }

    #[test]
    fn git_write_verbs_never_include_remote_verbs() {
        for verb in ["push", "fetch", "pull", "remote"] {
            assert!(
                !DEFAULT_SANDBOX_GIT_WRITE_VERBS.contains(&verb),
                "`git {verb}` must not be granted inside a sandbox"
            );
        }
    }

    #[test]
    fn sandbox_profile_covers_the_go_toolchain() {
        for prog in ["go", "gofmt", "gopls", "golangci-lint", "staticcheck"] {
            assert!(
                DEFAULT_SANDBOX_ALLOWED_COMMANDS.contains(&prog),
                "sandbox dev-large profile must include `{prog}`"
            );
        }
    }

    #[test]
    fn sandbox_profile_covers_the_text_utilities() {
        for prog in ["rg", "grep", "sed", "tail", "head", "diff"] {
            assert!(
                DEFAULT_SANDBOX_ALLOWED_COMMANDS.contains(&prog),
                "sandbox dev-large profile must include `{prog}`"
            );
        }
    }

    #[test]
    fn toml_git_subsection_parses() {
        let toml = crate::config::file::TomlSandboxesConfig {
            git: Some(crate::config::file::TomlSandboxesGitConfig {
                clone_hosts: Some(vec!["github.example.com".into()]),
                clone_timeout_ms: Some(5_000),
                max_clone_output_bytes: Some(1024),
            }),
            ..Default::default()
        };
        let cfg = SandboxesConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.git.clone_hosts, vec!["github.example.com".to_string()]);
        assert_eq!(cfg.git.clone_timeout_ms, 5_000);
        assert_eq!(cfg.git.max_clone_output_bytes, 1024);
    }

    #[test]
    fn enabled_without_base_dir_is_a_boot_error() {
        let toml = crate::config::file::TomlSandboxesConfig {
            enabled: Some(true),
            ..Default::default()
        };
        let err = SandboxesConfig::from_env_with_toml(Some(&toml)).unwrap_err();
        assert!(err.to_string().contains("base_dir"));
    }

    #[test]
    fn toml_base_dir_and_locks_parse() {
        let toml = crate::config::file::TomlSandboxesConfig {
            enabled: Some(true),
            base_dir: Some("/srv/sandboxes".into()),
            write_enabled: Some(false),
            exec_enabled: Some(true),
            ..Default::default()
        };
        let cfg = SandboxesConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.base_dir, Some(PathBuf::from("/srv/sandboxes")));
        assert_eq!(cfg.write_enabled, Some(false));
        assert_eq!(cfg.exec_enabled, Some(true));
    }

    #[test]
    fn verify_command_defaults_off_and_parses_from_toml() {
        let cfg = SandboxesConfig::from_env_with_toml(None).unwrap();
        assert!(
            cfg.verify_command.is_none(),
            "the post-write verify hook is off by default"
        );
        let toml = crate::config::file::TomlSandboxesConfig {
            verify_command: Some("cargo test".into()),
            ..Default::default()
        };
        let cfg = SandboxesConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.verify_command.as_deref(), Some("cargo test"));
    }
}

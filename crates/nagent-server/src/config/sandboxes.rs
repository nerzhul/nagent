//! `[sandboxes]` — per-user filesystem dev sandboxes (plan
//! 1796759253278, migration 0025).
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
    "node", "npm", "npx", "yarn", "pnpm", "bun", "deno", "python3", "pip3", "cargo", "rustc",
    "git", "make", "cmake", "rg", "grep", "tail", "head", "find", "ls", "cat", "wc", "diff",
    "mkdir", "touch", "cp", "mv", "ln", "tar", "unzip", "file", "which", "curl", "wget",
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
}

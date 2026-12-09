//! UI-driven GitHub clone into a sandbox's `git/` directory (plan
//! 1796827409303).
//!
//! The Sandboxes tab can clone a repo into `<sandbox_root>/git/<dest>`
//! using the caller's saved GitHub account. Security posture:
//!
//! - The clone URL is **rebuilt server-side** from a validated
//!   `owner/repo` spec and the `[sandboxes.git].clone_hosts` allowlist
//!   (`https://<host>/<owner>/<repo>.git`) — the client never sends a
//!   URL verbatim, so no embedded credentials can ride along
//!   (anti-exfiltration, same rule as `local_exec`'s
//!   `validate_git_remote_args`).
//! - The account token never lands in argv, env values, logs, audit
//!   rows, error strings or the UI (AGENTS.md §6). It is written to a
//!   `0600` file inside a fresh `0700` temp dir **outside** the sandbox
//!   and handed to git through `GIT_ASKPASS` (the askpass script holds
//!   only the token *file path*). `HOME` points at the temp dir and
//!   `GIT_CONFIG_NOSYSTEM=1`, so no gitconfig / credential helper can
//!   persist or redirect it. The temp dir is removed on every exit
//!   path (`Drop`).
//! - `dest` is a single relative path component, lexically validated
//!   and canonically confined under `<sandbox_root>/git`.
//! - Clone output is additionally scrubbed through [`scrub_token`] so
//!   even an unexpected token echo in git's stderr cannot reach the
//!   response.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use secrecy::{ExposeSecret, SecretString};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use super::{SandboxError, SandboxesState, dir_size_walk};
use crate::credentials::read_decrypted_field;

/// Subdirectory of a sandbox root where UI clones land.
pub const GIT_DIR_NAME: &str = "git";

/// Hard cap on a `--depth` value (0 = full clone, omitted then).
pub const MAX_CLONE_DEPTH: u32 = 1_000_000;

/// Timeout for the read-only git calls used to describe a repo in the
/// listing route (branch / commit / remote).
const GIT_READ_TIMEOUT_MS: u64 = 5_000;

/// Cap on the output of one read-only git call in the listing route.
const GIT_READ_CAP: usize = 4096;

// ---- repo spec -------------------------------------------------------------

/// A validated `owner/repo` on an allowlisted host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSpec {
    pub host: String,
    pub owner: String,
    pub repo: String,
}

impl RepoSpec {
    /// The URL git clones from — always rebuilt here, never taken
    /// from the client verbatim.
    pub fn clone_url(&self) -> String {
        format!("https://{}/{}/{}.git", self.host, self.owner, self.repo)
    }

    /// Default local directory name = the repo name.
    pub fn default_dest(&self) -> String {
        self.repo.clone()
    }
}

/// GitHub owner / repo name charset (alnum, `-`, `_`, `.`), 1..=100 chars.
fn valid_name_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Parse `owner/repo` or an `https://host/owner/repo[.git]` URL into a
/// [`RepoSpec`]. The host must be in `allowed_hosts`; userinfo is
/// refused. Pure — unit-tested without any I/O.
pub fn parse_repo_spec(input: &str, allowed_hosts: &[String]) -> Result<RepoSpec, String> {
    let t = input.trim();
    if t.is_empty() {
        return Err("`repo` is required (`owner/name` or an https:// URL)".into());
    }
    if !t.contains("://") {
        let mut parts = t.split('/');
        let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err("`repo` must be `owner/name` or an https:// URL".into());
        };
        if !valid_name_part(owner) || !valid_name_part(repo) {
            return Err(
                "repo owner/name must be letters, digits, `-`, `_` or `.` only (1..=100 chars)"
                    .into(),
            );
        }
        let host = allowed_hosts.first().ok_or_else(|| {
            "no clone host configured ([sandboxes.git].clone_hosts is empty)".to_string()
        })?;
        return Ok(RepoSpec {
            host: host.clone(),
            owner: owner.to_string(),
            repo: repo.strip_suffix(".git").unwrap_or(repo).to_string(),
        });
    }
    let url = url::Url::parse(t).map_err(|_| format!("invalid repo URL `{t}`"))?;
    if url.scheme() != "https" {
        return Err("only https:// repo URLs are allowed".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the repo URL must not embed credentials (user:pass@host)".into());
    }
    // An allowlist entry may carry a port (`127.0.0.1:8443`, useful for
    // GHES on a custom port and for loopback tests); match the URL
    // authority against entries with a port, the bare host otherwise.
    let authority = url.authority().to_ascii_lowercase();
    let host_str = url.host_str().unwrap_or("").to_ascii_lowercase();
    let host = allowed_hosts
        .iter()
        .find(|h| {
            let h = h.to_ascii_lowercase();
            if h.contains(':') {
                h == authority
            } else {
                h == host_str
            }
        })
        .ok_or_else(|| {
            format!(
                "host `{}` is not in [sandboxes.git].clone_hosts ({})",
                url.host_str().unwrap_or("?"),
                allowed_hosts.join(", ")
            )
        })?;
    let host = host.clone();
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect::<Vec<_>>())
        .unwrap_or_default();
    if segs.len() != 2 || !valid_name_part(segs[0]) || !valid_name_part(segs[1]) {
        return Err("the repo URL path must be exactly `/owner/name[.git]`".into());
    }
    Ok(RepoSpec {
        host: host.to_string(),
        owner: segs[0].to_string(),
        repo: segs[1].strip_suffix(".git").unwrap_or(segs[1]).to_string(),
    })
}

/// Validate a `branch` argument: non-empty, no control chars, must not
/// start with `-` (it is passed as the value of `--branch`, but a
/// leading dash is never a legitimate ref name here).
pub fn validate_branch(branch: &str) -> Result<(), String> {
    let b = branch.trim();
    if b.is_empty() || b.len() > 255 || b.starts_with('-') || b.chars().any(|c| c.is_control()) {
        return Err("invalid `branch` (non-empty, <= 255 chars, no leading `-`)".into());
    }
    Ok(())
}

// ---- dest confinement ------------------------------------------------------

/// Lexical validation of `dest`: exactly ONE normal path component —
/// no `/`, no `..`, no absolute path, no control chars, no leading
/// `~` or `$` (no tilde/env expansion exists anywhere in the pipeline,
/// so refusing them makes the guarantee explicit).
fn validate_dest_lexical(dest: &str) -> Result<(), String> {
    if dest.is_empty() {
        return Err("`dest` must not be empty".into());
    }
    if dest.chars().any(|c| c.is_control()) {
        return Err("`dest` must not contain control characters".into());
    }
    let p = Path::new(dest);
    if p.is_absolute() {
        return Err(
            "`dest` must be a single directory name under the sandbox `git/` directory".into(),
        );
    }
    let comps: Vec<Component> = p.components().collect();
    if comps.len() != 1 {
        return Err("`dest` must be a single directory name (no `/`, no `..`)".into());
    }
    match comps[0] {
        Component::Normal(name) => {
            let s = name.to_str().ok_or("`dest` must be UTF-8")?;
            if s.starts_with('~') || s.starts_with('$') {
                return Err(
                    "`dest` must not start with `~` or `$` (no expansion is performed)".into(),
                );
            }
            Ok(())
        }
        _ => Err("`dest` must be a single directory name".into()),
    }
}

/// Resolve `dest` under the canonical `git_dir` to a path guaranteed to
/// stay inside it: lexical validation (single component), symlink
/// refusal on the final component, and canonical confinement (same
/// posture as `FsSandbox::resolve_new_target`, re-implemented here
/// because the `local_fs` module is feature-gated in nagent-agents).
pub fn resolve_dest(git_dir: &Path, dest: &str) -> Result<PathBuf, String> {
    validate_dest_lexical(dest)?;
    // `git_dir` must already be canonical (the caller canonicalises it).
    let joined = git_dir.join(dest);
    // A symlinked final component is refused before canonicalisation,
    // which would otherwise follow it.
    if let Ok(meta) = std::fs::symlink_metadata(&joined)
        && meta.file_type().is_symlink()
    {
        return Err(format!("`dest` `{dest}` is a symlink; refusing"));
    }
    match joined.canonicalize() {
        // Existing target: canonical confinement check.
        Ok(canon) => {
            if canon.starts_with(git_dir) {
                Ok(canon)
            } else {
                Err(format!(
                    "`dest` `{dest}` resolves outside the sandbox git/ directory"
                ))
            }
        }
        // New target: anchor on the canonical git_dir itself.
        Err(_) => {
            let target = git_dir.join(dest);
            if target.starts_with(git_dir) {
                Ok(target)
            } else {
                Err(format!(
                    "`dest` `{dest}` resolves outside the sandbox git/ directory"
                ))
            }
        }
    }
}

/// A clone target must not exist yet, or be an empty directory.
pub fn ensure_dest_available(target: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => Err("`dest` is a symlink; refusing".into()),
        Ok(meta) if meta.is_dir() => {
            let empty = std::fs::read_dir(target)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(false);
            if empty {
                Ok(())
            } else {
                Err("`dest` already exists and is not empty".into())
            }
        }
        Ok(_) => Err("`dest` already exists and is not a directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot inspect `dest`: {e}")),
    }
}

// ---- askpass guard (token lifecycle, AGENTS.md §6) -------------------------

/// A fresh `0700` temp dir holding `askpass.sh` (0700) + `token`
/// (0600). The script answers git's password prompt with the token
/// file content and the username prompt with `x-access-token`; the
/// token itself only ever exists as the file content — never in the
/// script, never in argv, never in an env value. Removed on drop.
pub struct AskpassGuard {
    dir: PathBuf,
    askpass: PathBuf,
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Shell-single-quote a path for embedding in the askpass script.
fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

impl AskpassGuard {
    pub fn new(token: &SecretString) -> Result<Self, SandboxError> {
        let dir = std::env::temp_dir().join(format!("nagent-clone-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).map_err(|e| SandboxError::Io(format!("askpass dir: {e}")))?;
        set_mode(&dir, 0o700).map_err(|e| SandboxError::Io(format!("askpass dir mode: {e}")))?;
        let token_path = dir.join("token");
        std::fs::write(&token_path, token.expose_secret().as_bytes())
            .map_err(|e| SandboxError::Io(format!("askpass token file: {e}")))?;
        set_mode(&token_path, 0o600)
            .map_err(|e| SandboxError::Io(format!("askpass token mode: {e}")))?;
        let askpass = dir.join("askpass.sh");
        // The script holds only the token FILE path — never the token.
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  *assword*) cat {} ;;\n  *) echo \"x-access-token\" ;;\nesac\n",
            sh_quote(&token_path)
        );
        std::fs::write(&askpass, script)
            .map_err(|e| SandboxError::Io(format!("askpass script: {e}")))?;
        set_mode(&askpass, 0o700)
            .map_err(|e| SandboxError::Io(format!("askpass script mode: {e}")))?;
        Ok(Self { dir, askpass })
    }

    /// `GIT_ASKPASS` value.
    pub fn askpass_path(&self) -> &Path {
        &self.askpass
    }

    /// `HOME` for the child — the temp dir, so no user/server gitconfig
    /// or credential helper can see or persist the token.
    pub fn home(&self) -> &Path {
        &self.dir
    }
}

impl std::fmt::Debug for AskpassGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Paths only — the token never appears here (AGENTS.md §6).
        f.debug_struct("AskpassGuard")
            .field("dir", &self.dir)
            .finish()
    }
}

impl Drop for AskpassGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ---- account token resolution ----------------------------------------------

/// Why token resolution failed. Never carries a token (AGENTS.md §6).
#[derive(Debug)]
pub enum TokenError {
    /// No GitHub account is saved for this user at all.
    NotConfigured,
    /// The named account does not exist in the vault.
    UnknownAccount(String),
    /// The `github.accounts` blob is unparsable.
    Vault(String),
}

/// Resolve the caller's GitHub token: explicit `account` arg →
/// `github.default_account` vault field → `"default"`
/// (`personal_access_token`). Same precedence as the chat-side
/// `resolve_account`, but read server-side through the silent
/// `read_decrypted_field` (no audit rows, no LLM context).
pub async fn resolve_github_token(
    state: &SandboxesState,
    user_id: Uuid,
    account: Option<&str>,
) -> Result<(String, SecretString), TokenError> {
    let key = state
        .credentials_key
        .as_ref()
        .ok_or(TokenError::NotConfigured)?;
    if let Some(name) = account.map(str::trim).filter(|s| !s.is_empty()) {
        return token_for_name(state, key, user_id, name).await;
    }
    if let Some(field) =
        read_decrypted_field(&state.store, key, user_id, "github", "default_account").await
    {
        let name = field.expose_secret().trim().to_string();
        if !name.is_empty()
            && let Ok(found) = token_for_name(state, key, user_id, &name).await
        {
            return Ok(found);
        }
    }
    token_for_name(state, key, user_id, nagent_github::DEFAULT_ACCOUNT_NAME).await
}

async fn token_for_name(
    state: &SandboxesState,
    key: &crate::credentials::key::CredentialsKey,
    user_id: Uuid,
    name: &str,
) -> Result<(String, SecretString), TokenError> {
    if name == nagent_github::DEFAULT_ACCOUNT_NAME {
        return match read_decrypted_field(
            &state.store,
            key,
            user_id,
            "github",
            "personal_access_token",
        )
        .await
        {
            Some(t) => Ok((name.to_string(), t)),
            None => Err(TokenError::NotConfigured),
        };
    }
    // The accounts blob holds several tokens; parse errors name the
    // key/index at fault, never the blob (nagent-github unit tests).
    let Some(blob) = read_decrypted_field(&state.store, key, user_id, "github", "accounts").await
    else {
        return Err(TokenError::UnknownAccount(name.to_string()));
    };
    let defs = nagent_github::parse_accounts(blob.expose_secret(), state.github_max_accounts)
        .map_err(|e| TokenError::Vault(e.to_string()))?;
    for def in defs {
        if def.name == name {
            return Ok((def.name, def.token));
        }
    }
    Err(TokenError::UnknownAccount(name.to_string()))
}

// ---- output scrubbing ------------------------------------------------------

/// Replace every occurrence of the token in `s` with `<redacted>` —
/// belt-and-braces on top of the askpass design: even if git echoed
/// the credential somewhere unexpected, it cannot reach the response.
pub fn scrub_token(s: &str, token: &SecretString) -> String {
    let t = token.expose_secret();
    if t.is_empty() {
        s.to_string()
    } else {
        s.replace(t, "<redacted>")
    }
}

// ---- capped reader + clone spawn -------------------------------------------

/// Read at most `cap + 1` bytes so an over-cap stream is detected as
/// truncated; memory stays bounded no matter what the child prints.
/// Same pattern as `local_exec::read_capped` — that helper is
/// feature-gated in nagent-agents, so the server keeps its own copy.
async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut r: R,
    cap: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf: Vec<u8> = Vec::with_capacity(cap.min(1 << 20));
    let mut chunk = [0u8; 8192];
    loop {
        let remaining = cap + 1 - buf.len().min(cap + 1);
        if remaining == 0 {
            return Ok((buf, true));
        }
        let want = remaining.min(chunk.len());
        let n = r.read(&mut chunk[..want]).await?;
        if n == 0 {
            return Ok((buf, false));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Environment variables forwarded to the clone child — same minimal
/// allowlist as `local_exec` (`HOME` is overridden with the askpass
/// temp dir afterwards, so no server/user gitconfig applies).
const CHILD_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// The exact environment the clone child gets. Pure so the credential
/// wiring is unit-testable: `GIT_ASKPASS` + a temp `HOME` carry only
/// paths, `GIT_TERMINAL_PROMPT=0` makes git fail instead of prompting,
/// and NO value may ever contain the token (AGENTS.md §6).
pub fn clone_child_env(guard: &AskpassGuard) -> Vec<(String, std::ffi::OsString)> {
    let mut env: Vec<(String, std::ffi::OsString)> = CHILD_ENV_ALLOWLIST
        .iter()
        .filter_map(|k| std::env::var_os(k).map(|v| (k.to_string(), v)))
        .collect();
    env.push(("HOME".to_string(), guard.home().as_os_str().to_os_string()));
    env.push((
        "GIT_ASKPASS".to_string(),
        guard.askpass_path().as_os_str().to_os_string(),
    ));
    env.push(("GIT_TERMINAL_PROMPT".to_string(), "0".into()));
    env.push(("GIT_CONFIG_NOSYSTEM".to_string(), "1".into()));
    env
}

/// Build the clone argv. Pure — unit-tested. `--` separates the URL
/// from `dest` so neither can be parsed as a flag; the URL is the
/// server-built credential-free clone URL.
pub fn build_clone_argv(
    url: &str,
    dest: &str,
    branch: Option<&str>,
    depth: Option<u32>,
) -> Vec<String> {
    let mut argv: Vec<String> = vec!["git".to_string(), "clone".to_string()];
    if let Some(d) = depth
        && d > 0
    {
        argv.push("--depth".to_string());
        argv.push(d.to_string());
    }
    if let Some(b) = branch {
        argv.push("--branch".to_string());
        argv.push(b.to_string());
    }
    argv.push("--".to_string());
    argv.push(url.to_string());
    argv.push(dest.to_string());
    argv
}

/// One captured clone run. Outputs are already scrubbed of the token.
#[derive(Debug)]
pub struct CloneOutcome {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub stdout: String,
    pub stderr: String,
    pub out_truncated: bool,
    pub err_truncated: bool,
}

/// Everything one clone run needs (bundled to keep the call sites
/// readable).
pub struct CloneParams<'a> {
    pub git_dir: &'a Path,
    pub url: &'a str,
    pub dest: &'a str,
    pub branch: Option<&'a str>,
    pub depth: Option<u32>,
    pub guard: &'a AskpassGuard,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub token: &'a SecretString,
}

impl std::fmt::Debug for CloneParams<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloneParams")
            .field("git_dir", &self.git_dir)
            .field("url", &self.url)
            .field("dest", &self.dest)
            .field("branch", &self.branch)
            .field("depth", &self.depth)
            .field("guard", &self.guard)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Spawn `git clone` directly (argv array, no shell) with cwd =
/// `git_dir`, scrubbed env + askpass, per-call timeout and output caps.
/// The child is killed on timeout.
pub async fn run_git_clone(p: &CloneParams<'_>) -> Result<CloneOutcome, SandboxError> {
    let argv = build_clone_argv(p.url, p.dest, p.branch, p.depth);
    let cap = p.max_output_bytes.max(1);
    let timeout = Duration::from_millis(p.timeout_ms.max(1));

    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(p.git_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Scrubbed environment: no server secret reaches the child.
        .env_clear();
    for (key, value) in clone_child_env(p.guard) {
        cmd.env(key, value);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| SandboxError::Io(format!("cannot spawn `git`: {e}")))?;
    let start = Instant::now();
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let read = async {
        let out = read_capped(&mut stdout, cap).await;
        let err = read_capped(&mut stderr, cap).await;
        (out, err)
    };
    let status = tokio::time::timeout(timeout, async {
        let (out, err) = read.await;
        let status = child.wait().await;
        (out, err, status)
    })
    .await;
    let duration_ms = start.elapsed().as_millis();
    let (out_buf, out_trunc, err_buf, err_trunc, code, timed_out) = match status {
        Ok((out, err, wait)) => {
            let (out_buf, out_trunc) = out.map_err(|e| SandboxError::Io(format!("stdout: {e}")))?;
            let (err_buf, err_trunc) = err.map_err(|e| SandboxError::Io(format!("stderr: {e}")))?;
            let code = wait
                .map_err(|e| SandboxError::Io(format!("wait: {e}")))?
                .code();
            (out_buf, out_trunc, err_buf, err_trunc, code, false)
        }
        Err(_) => {
            let _ = child.kill().await;
            (Vec::new(), false, Vec::new(), false, None, true)
        }
    };
    let mut out_buf = out_buf;
    out_buf.truncate(cap);
    let mut err_buf = err_buf;
    err_buf.truncate(cap);
    let stdout = scrub_token(&String::from_utf8_lossy(&out_buf), p.token);
    let stderr = scrub_token(&String::from_utf8_lossy(&err_buf), p.token);
    Ok(CloneOutcome {
        exit_code: code,
        timed_out,
        duration_ms,
        stdout,
        stderr,
        out_truncated: out_trunc,
        err_truncated: err_trunc,
    })
}

// ---- listing / delete ------------------------------------------------------

/// One git repo under `<sandbox_root>/git` — the shape the Sandboxes
/// tab renders (dest / branch / remote / size). Token-free.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RepoInfo {
    pub dest: String,
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub size_bytes: u64,
}

/// Run one read-only git call in `dir` (e.g. `rev-parse --abbrev-ref
/// HEAD`); `None` on any failure (git missing, timeout, non-zero).
async fn git_read(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("HOME", std::env::var_os("HOME")?);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let read = async { read_capped(&mut stdout, GIT_READ_CAP).await };
    let status = tokio::time::timeout(Duration::from_millis(GIT_READ_TIMEOUT_MS), async {
        let (buf, _trunc) = read.await.ok()?;
        let st = child.wait().await.ok()?;
        Some((buf, st))
    })
    .await;
    let (buf, st) = status.ok()??;
    if !st.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&buf).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Fallback branch reader when the git binary is unavailable: parse
/// `.git/HEAD` directly (`ref: refs/heads/<b>` → branch, 40-hex sha →
/// detached commit).
pub fn head_branch_from_file(repo_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(repo_dir.join(".git").join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref: refs/heads/") {
        let b = r.trim();
        if !b.is_empty() {
            Some(b.to_string())
        } else {
            None
        }
    } else if head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("detached {}", &head[..7]))
    } else {
        None
    }
}

/// List the git repos directly under `git_dir` (each entry is a
/// directory containing `.git`). Missing `git_dir` → empty list.
pub async fn list_repos(git_dir: &Path) -> Vec<RepoInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(git_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join(".git").is_dir() {
            continue;
        }
        let Some(dest) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let branch = git_read(&path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .or_else(|| head_branch_from_file(&path));
        let commit = git_read(&path, &["rev-parse", "--short", "HEAD"]).await;
        let remote = git_read(&path, &["config", "--get", "remote.origin.url"]).await;
        let size_bytes = dir_size_walk(&path);
        out.push(RepoInfo {
            dest,
            remote,
            branch,
            commit,
            size_bytes,
        });
    }
    out.sort_by(|a, b| a.dest.cmp(&b.dest));
    out
}

/// Resolve + validate the delete target under `git_dir`. The actual
/// `remove_dir_all` happens in the route (spawn_blocking).
pub fn resolve_repo_for_delete(git_dir: &Path, dest: &str) -> Result<PathBuf, String> {
    let target = resolve_dest(git_dir, dest)?;
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(target),
        Ok(_) => Err(format!("`{dest}` is not a directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("`{dest}` does not exist under git/"))
        }
        Err(e) => Err(format!("cannot inspect `{dest}`: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["github.com".to_string()]
    }

    // ---- repo spec ---------------------------------------------------------

    #[test]
    fn parse_owner_repo_shorthand_uses_first_allowed_host() {
        let spec = parse_repo_spec("octo/hello", &hosts()).unwrap();
        assert_eq!(spec.host, "github.com");
        assert_eq!(spec.owner, "octo");
        assert_eq!(spec.repo, "hello");
        assert_eq!(spec.clone_url(), "https://github.com/octo/hello.git");
        assert_eq!(spec.default_dest(), "hello");
    }

    #[test]
    fn parse_url_forms_and_git_suffix() {
        for input in [
            "https://github.com/octo/hello",
            "https://github.com/octo/hello.git",
            "https://github.com/octo/hello/",
        ] {
            let spec = parse_repo_spec(input, &hosts()).unwrap();
            assert_eq!(spec.owner, "octo");
            assert_eq!(spec.repo, "hello", "input {input}");
            assert_eq!(spec.clone_url(), "https://github.com/octo/hello.git");
        }
    }

    #[test]
    fn parse_refuses_dangerous_or_malformed_specs() {
        for bad in [
            "",
            "octo",
            "octo/hello/extra",
            "octo/../hello",
            "/octo/hello",
            "octo/he llo",
            "file:///etc/passwd",
            "git@github.com:octo/hello.git",
            "ssh://git@github.com/octo/hello.git",
            "https://user:pass@github.com/octo/hello",
            "https://user@github.com/octo/hello",
            "http://github.com/octo/hello",
            "https://evil.example.com/octo/hello",
            "https://github.com/octo",
            "https://github.com/octo/hello/extra",
        ] {
            assert!(
                parse_repo_spec(bad, &hosts()).is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn parse_allows_configured_extra_host_case_insensitive() {
        let hosts = vec!["github.com".to_string(), "ghe.example.com".to_string()];
        let spec = parse_repo_spec("https://GHE.Example.com/acme/api", &hosts).unwrap();
        // URL parsing normalises the domain to lowercase.
        assert_eq!(spec.host, "ghe.example.com");
        assert_eq!(spec.clone_url(), "https://ghe.example.com/acme/api.git");
    }

    #[test]
    fn parse_allows_host_with_port_and_keeps_it_in_clone_url() {
        let hosts = vec!["127.0.0.1:8443".to_string()];
        let spec = parse_repo_spec("https://127.0.0.1:8443/octo/hello", &hosts).unwrap();
        assert_eq!(spec.host, "127.0.0.1:8443");
        assert_eq!(spec.clone_url(), "https://127.0.0.1:8443/octo/hello.git");
        // Same host without the port does not match the port entry.
        assert!(parse_repo_spec("https://127.0.0.1/octo/hello", &hosts).is_err());
        // Shorthand uses the first allowed host verbatim (port included).
        let spec = parse_repo_spec("octo/hello", &hosts).unwrap();
        assert_eq!(spec.clone_url(), "https://127.0.0.1:8443/octo/hello.git");
    }

    #[test]
    fn branch_validation() {
        assert!(validate_branch("main").is_ok());
        assert!(validate_branch("release/1.2").is_ok());
        for bad in ["", "-x", "a\nb", &"x".repeat(300)] {
            assert!(
                validate_branch(bad).is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }

    // ---- dest confinement ----------------------------------------------------

    struct TempGit(PathBuf);
    impl TempGit {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("nagent-clone-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }
    }
    impl Drop for TempGit {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolve_dest_accepts_single_component() {
        let g = TempGit::new();
        let t = resolve_dest(&g.0, "hello").unwrap();
        assert_eq!(t, g.0.join("hello"));
    }

    #[test]
    fn resolve_dest_refuses_traversal_and_specials() {
        let g = TempGit::new();
        for bad in ["..", "../x", "a/b", "/abs", "~/x", "$HOME", "x\0y", "", "."] {
            assert!(
                resolve_dest(&g.0, bad).is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[test]
    fn resolve_dest_refuses_symlink() {
        let g = TempGit::new();
        std::fs::create_dir(g.0.join("real")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("real", g.0.join("link")).unwrap();
        #[cfg(unix)]
        assert!(resolve_dest(&g.0, "link").is_err());
    }

    #[test]
    fn ensure_dest_available_rules() {
        let g = TempGit::new();
        // Missing → ok.
        assert!(ensure_dest_available(&g.0.join("new")).is_ok());
        // Empty dir → ok.
        std::fs::create_dir(g.0.join("empty")).unwrap();
        assert!(ensure_dest_available(&g.0.join("empty")).is_ok());
        // Non-empty dir → refused.
        std::fs::write(g.0.join("empty").join("f"), "x").unwrap();
        assert!(ensure_dest_available(&g.0.join("empty")).is_err());
        // Regular file → refused.
        std::fs::write(g.0.join("file"), "x").unwrap();
        assert!(ensure_dest_available(&g.0.join("file")).is_err());
    }

    // ---- askpass guard ---------------------------------------------------------

    #[test]
    fn askpass_script_holds_path_never_token_and_cleans_up() {
        let token = SecretString::from("ghp_super_secret_token_123");
        let guard = AskpassGuard::new(&token).unwrap();
        let script = std::fs::read_to_string(guard.askpass_path()).unwrap();
        assert!(
            !script.contains("ghp_super_secret_token_123"),
            "AGENTS.md §6: the askpass script must not contain the token"
        );
        assert!(script.contains("cat '"), "script must cat the token file");
        let token_file = guard.home().join("token");
        assert_eq!(
            std::fs::read_to_string(&token_file).unwrap(),
            "ghp_super_secret_token_123"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(guard.home())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let dir = guard.home().to_path_buf();
        drop(guard);
        assert!(!dir.exists(), "temp dir must be removed on drop");
    }

    #[test]
    fn clone_child_env_wires_askpass_and_never_carries_the_token() {
        let token = SecretString::from("ghp_env_test_token_999");
        let guard = AskpassGuard::new(&token).unwrap();
        let env = clone_child_env(&guard);
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        // The credential plumbing is in place: askpass script + temp
        // HOME + no terminal prompt.
        assert_eq!(
            get("GIT_ASKPASS").as_deref(),
            Some(guard.askpass_path().as_os_str())
        );
        assert_eq!(get("HOME").as_deref(), Some(guard.home().as_os_str()));
        assert_eq!(
            get("GIT_TERMINAL_PROMPT").as_deref(),
            Some(std::ffi::OsStr::new("0"))
        );
        assert_eq!(
            get("GIT_CONFIG_NOSYSTEM").as_deref(),
            Some(std::ffi::OsStr::new("1"))
        );
        assert!(get("PATH").is_some(), "PATH must be forwarded for git");
        // AGENTS.md §6: no env VALUE may contain the token.
        for (k, v) in &env {
            assert!(
                !v.to_string_lossy().contains("ghp_env_test_token_999"),
                "env {k} leaks the token"
            );
        }
    }

    // ---- scrub + argv ----------------------------------------------------------

    #[test]
    fn scrub_token_replaces_every_occurrence() {
        let token = SecretString::from("ghp_abc");
        let s = scrub_token("failed for ghp_abc and ghp_abc again", &token);
        assert_eq!(s, "failed for <redacted> and <redacted> again");
    }

    #[test]
    fn clone_argv_has_separator_and_no_token() {
        let argv = build_clone_argv("https://github.com/o/h.git", "h", Some("main"), Some(1));
        let joined = argv.join(" ");
        assert!(!joined.contains("ghp_xyz"));
        assert_eq!(
            argv,
            [
                "git",
                "clone",
                "--depth",
                "1",
                "--branch",
                "main",
                "--",
                "https://github.com/o/h.git",
                "h",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
        );
        // depth 0 → full clone (flag omitted); no branch → omitted.
        let argv = build_clone_argv("https://github.com/o/h.git", "h", None, Some(0));
        assert_eq!(
            argv,
            vec!["git", "clone", "--", "https://github.com/o/h.git", "h"]
        );
        // dest starting with `-` is still after `--` → inert.
        let argv = build_clone_argv("https://github.com/o/h.git", "-weird", None, None);
        assert_eq!(argv.last().unwrap(), "-weird");
        assert!(argv.contains(&"--".to_string()));
    }

    // ---- HEAD fallback -----------------------------------------------------------

    #[test]
    fn head_branch_from_file_parses_ref_and_detached() {
        let g = TempGit::new();
        let repo = g.0.join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(head_branch_from_file(&repo).as_deref(), Some("main"));
        let sha = "a".repeat(40);
        std::fs::write(repo.join(".git").join("HEAD"), &sha).unwrap();
        assert_eq!(
            head_branch_from_file(&repo).as_deref(),
            Some(format!("detached {}", &sha[..7]).as_str())
        );
        std::fs::write(repo.join(".git").join("HEAD"), "garbage").unwrap();
        assert_eq!(head_branch_from_file(&repo), None);
    }

    // ---- listing -----------------------------------------------------------------

    #[tokio::test]
    async fn list_repos_skips_non_git_entries_and_missing_dir() {
        let g = TempGit::new();
        assert!(list_repos(&g.0).await.is_empty());
        std::fs::create_dir(g.0.join("plain")).unwrap();
        std::fs::write(g.0.join("file.txt"), "x").unwrap();
        assert!(
            list_repos(&g.0).await.is_empty(),
            "non-git entries are skipped"
        );
        std::fs::create_dir_all(g.0.join("r").join(".git")).unwrap();
        let repos = list_repos(&g.0).await;
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].dest, "r");
        // No git binary guarantees here — branch may come from the
        // HEAD fallback (file absent → None) but must not panic.
    }
}

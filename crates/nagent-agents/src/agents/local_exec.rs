//! `local_exec` agent — run **one
//! allowlisted local command** inside the `local_fs` sandbox, so the
//! chat can run the test suite, boot a dev server or inspect git
//! history without leaving the operator-configured roots.
//!
//! ## Security model
//!
//! - **No shell.** The command is an argv array executed directly via
//!   `tokio::process::Command` — there is no `sh -c`, so `;`, `|`,
//!   `&&`, backticks and `$(…)` are inert literal arguments. The
//!   program name must be a **bare name** (no `/`), matched exactly
//!   against `[agents.local_exec].allowed_commands` (default: `cargo`,
//!   `make`, `git`, `rg`, `tail`); anything else is refused.
//! - **`git` is restricted to read-only verbs** (`status`, `log`,
//!   `diff`, `show`, `fetch`, `pull`, …). Write verbs (`commit`,
//!   `push`, `add`, `rm`, `checkout`, `merge`, `rebase`, `reset`, …)
//!   are refused unless the operator granted them:
//!   [`LocalExecAgentConfig::git_write_verbs`] on the bare
//!   `allowed_roots` path, `[sandboxes].git_write_verbs` inside a dev
//!   sandbox. The grant can only name the local-history verbs in
//!   [`ALLOWABLE_GIT_WRITE_VERBS`] — `push` / `remote` stay refused
//!   even when granted (AGENTS.md §7: the human pushes). `fetch` and
//!   `pull` need no grant but are held to the same remote-operand
//!   policy as `clone`: the remote must be an `https://` / `http://`
//!   URL without credentials, so a sandbox cannot reach a local path
//!   or a `file://` URL. Dangerous flags (`-c` inline config which can
//!   smuggle `http.extraHeader` tokens, `-C` / `--git-dir` /
//!   `--work-tree` path changes, `--exec`, `--upload-pack`) are
//!   always refused.
//! - **Sandbox.** `root` must canonicalise to exactly one of
//!   `[agents.local_fs].allowed_roots`; the optional `cwd` argument
//!   goes through the same four-layer [`FsSandbox`] validation as
//!   `local_read_file` and must be a directory inside the root. Empty
//!   `allowed_roots` disables the tool entirely.
//! - **Scrubbed environment.** The child gets `env_clear()` plus a
//!   small allowlist (`PATH`, `HOME`, `TERM`, `LANG`, `LC_*`,
//!   `TMPDIR`, `CARGO_HOME`, `RUSTUP_HOME`) so toolchains work but no
//!   server secret (API keys, vault key, DB URL) is ever visible to
//!   the child process.
//! - **Caps.** Per-call timeout (`timeout_ms`, child killed on
//!   expiry) and a combined stdout+stderr capture cap
//!   (`max_output_bytes`, read with a hard byte limit so a runaway
//!   command cannot exhaust memory). argv is capped at 64 args of
//!   4 KiB each.
//! - **Redaction (AGENTS.md §6).** Every error path, the
//!   confirmation card and the result envelope render the command
//!   through [`redact_argv`]: any `key=value` / `key:value` argument
//!   whose key looks sensitive (`token`, `secret`, `password`,
//!   `api_key`, `authorization`, `credential`, …) has its value
//!   replaced by `<redacted>`. Command output is never embedded in an
//!   error string.
//!
//! ## Confirmation posture
//!
//! Every call surfaces the inline approval card (it executes code on
//! the server) with the redacted command in the reason; the
//! session-wide "Toujours pour cette session" override applies.
//! Output is untrusted (fence-wrapped): a command's stdout can carry
//! prompt-injection content from a cloned repo.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::local_fs::{FsSandbox, display_root, ensure_enabled, roots_description};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::{LocalExecAgentConfig, LocalFsAgentConfig};

/// `git` subcommands the tool may run without an operator grant.
/// `fetch` / `pull` touch the object store and the current branch but
/// never the worktree's uncommitted work; [`validate_git_args`] holds
/// them to the remote-operand policy.
const GIT_READONLY_VERBS: &[&str] = &[
    "status",
    "log",
    "diff",
    "show",
    "branch",
    "rev-parse",
    "ls-files",
    "grep",
    "blame",
    "describe",
    "remote",
    "tag",
    "shortlog",
    "fetch",
    "pull",
];

/// Long flags refused wherever they appear (unambiguous). The short
/// forms `-c` / `-C` are only global before the verb: after it they
/// are subcommand flags (`git switch -c <branch>` creates a branch),
/// so [`validate_git_args`] checks them in pre-verb position only.
const GIT_DENIED_LONG_FLAGS: &[&str] = &[
    "--config",
    "--exec",
    "--upload-pack",
    "--git-dir",
    "--work-tree",
];

/// Short flags with a global-config / path meaning in pre-verb
/// position only.
const GIT_DENIED_PREVERB_SHORT_FLAGS: &[&str] = &["-c", "-C"];

/// Environment variables forwarded to the child. Deliberately
/// minimal: enough for the toolchains to locate themselves, nothing
/// that could carry a secret.
const CHILD_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// Hard cap on the number of arguments in one `argv`.
const MAX_ARGV_LEN: usize = 64;
/// Hard cap on the length of one argument (chars).
const MAX_ARG_CHARS: usize = 4096;

/// `local_exec` agent. Holds the shared fs sandbox (roots) plus the
/// exec caps, plus the dev-sandbox exec policy.
#[derive(Clone)]
pub struct ExecAgent {
    sandbox: Arc<FsSandbox>,
    cfg: LocalExecAgentConfig,
    sandbox_cfg: crate::SandboxAgentConfig,
}

impl std::fmt::Debug for ExecAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecAgent")
            .field("roots", &self.sandbox.roots())
            .field("allowed_commands", &self.cfg.allowed_commands)
            .field("timeout_ms", &self.cfg.timeout_ms)
            .field("max_output_bytes", &self.cfg.max_output_bytes)
            .finish()
    }
}

impl ExecAgent {
    pub fn from_config(local_fs: LocalFsAgentConfig, cfg: LocalExecAgentConfig) -> Self {
        Self::from_config_with_sandbox(local_fs, cfg, crate::SandboxAgentConfig::default())
    }

    pub fn from_config_with_sandbox(
        local_fs: LocalFsAgentConfig,
        cfg: LocalExecAgentConfig,
        sandbox_cfg: crate::SandboxAgentConfig,
    ) -> Self {
        Self {
            sandbox: Arc::new(FsSandbox::new(&local_fs)),
            cfg,
            sandbox_cfg,
        }
    }
}

/// Validate the argv array against the allowlist and the per-program
/// rules. Pure — unit-tested without spawning anything.
pub fn validate_argv(cfg: &LocalExecAgentConfig, argv: &[String]) -> Result<(), AgentError> {
    validate_argv_ex(
        &cfg.allowed_commands,
        &[],
        argv,
        "[agents.local_exec].allowed_commands",
    )
}

/// Full validator: `allowed_commands` is the effective command list
/// (operator `[agents.local_exec].allowed_commands`, or the dev-sandbox
/// profile `[sandboxes].allowed_commands` when a sandbox is active),
/// `extra_git_verbs` the extra git write verbs
/// allowed in sandbox mode.
pub fn validate_argv_ex(
    allowed_commands: &[String],
    extra_git_verbs: &[String],
    argv: &[String],
    list_label: &str,
) -> Result<(), AgentError> {
    if argv.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`argv` must be a non-empty array of strings".into(),
        ));
    }
    if argv.len() > MAX_ARGV_LEN {
        return Err(AgentError::InvalidArguments(format!(
            "`argv` has {} entries, over the {MAX_ARGV_LEN} cap",
            argv.len()
        )));
    }
    for a in argv {
        if a.is_empty() {
            return Err(AgentError::InvalidArguments(
                "`argv` entries must not be empty".into(),
            ));
        }
        if a.chars().count() > MAX_ARG_CHARS {
            return Err(AgentError::InvalidArguments(format!(
                "`argv` entry is over the {MAX_ARG_CHARS}-char cap"
            )));
        }
        if a.contains('\0') {
            return Err(AgentError::InvalidArguments(
                "`argv` entries must not contain NUL".into(),
            ));
        }
    }
    let prog = &argv[0];
    if prog.contains('/') || prog.contains('\\') {
        return Err(AgentError::InvalidArguments(
            "`argv[0]` must be a bare program name from allowed_commands, not a path".into(),
        ));
    }
    if !allowed_commands.iter().any(|c| c == prog) {
        return Err(AgentError::SandboxDenied(format!(
            "command `{}` is not in {list_label} ({})",
            redact_arg(prog),
            allowed_commands.join(", ")
        )));
    }
    if prog == "git" {
        validate_git_args(&argv[1..], extra_git_verbs)?;
    }
    Ok(())
}

/// `git`-specific rules: read-only verbs plus the sandbox-mode extra
/// write verbs, no dangerous flags, and a strict
/// remote-operand policy for `clone` / `fetch` / `pull`.
fn validate_git_args(args: &[String], extra_verbs: &[String]) -> Result<(), AgentError> {
    let mut verb: Option<&str> = None;
    let mut verb_idx: Option<usize> = None;
    for (i, a) in args.iter().enumerate() {
        if a == "--" || a.starts_with('-') {
            continue;
        }
        verb = Some(a.as_str());
        verb_idx = Some(i);
        break;
    }
    // Every argument is vetted, not just the ones preceding the verb:
    // `git pull --upload-pack=sh` must be refused as surely as
    // `git --upload-pack=sh pull`. The short forms are position
    // sensitive, so they only count before the verb.
    let verb_at = verb_idx.unwrap_or(args.len());
    for (i, a) in args.iter().enumerate() {
        if a == "--" {
            break;
        }
        let denied = if let Some(flag) = a.strip_prefix("--") {
            let name = flag.split('=').next().unwrap_or(flag);
            GIT_DENIED_LONG_FLAGS.contains(&format!("--{name}").as_str())
        } else if a.starts_with('-') && a.len() > 1 {
            i < verb_at && GIT_DENIED_PREVERB_SHORT_FLAGS.contains(&&a[..2.min(a.len())])
        } else {
            false
        };
        if denied {
            return Err(AgentError::SandboxDenied(format!(
                "git flag `{}` is refused (path change / exec / inline config)",
                redact_arg(a)
            )));
        }
    }
    match verb {
        None => Ok(()),
        // `git remote` is read-only for `-v` / `show` / `get-url`,
        // but `add` / `remove` / `set-url` rewrite `.git/config` and
        // can point a later `push` at an attacker-chosen host — only
        // the read subcommands pass.
        Some("remote") => {
            let sub = args
                .iter()
                .skip_while(|a| a.as_str() != "remote")
                .nth(1)
                .map(String::as_str);
            match sub {
                None | Some("-v") | Some("show") | Some("get-url") => Ok(()),
                Some(other) => Err(AgentError::SandboxDenied(format!(
                    "git remote `{}` is refused — only listing and `get-url` are allowed",
                    redact_arg(other)
                ))),
            }
        }
        // `fetch` / `pull` are granted by default but must still pass
        // the remote-operand policy `clone` does: without this arm
        // they would fall through to the read-only branch below and
        // could name a local path or `file://` URL.
        Some("fetch" | "pull") => validate_git_remote_args(verb.unwrap_or("-"), args),
        Some(v) if GIT_READONLY_VERBS.contains(&v) => Ok(()),
        // Extra write verbs come from `[sandboxes].git_write_verbs`
        // when a dev sandbox is active, or from
        // `[agents.local_exec].git_write_verbs` on the bare
        // `allowed_roots` path — the operator's explicit grant.
        Some(v) if extra_verbs.iter().any(|w| w == v) => {
            if matches!(v, "clone" | "fetch" | "pull") {
                validate_git_remote_args(v, args)?;
            }
            Ok(())
        }
        Some(v) => {
            let mut allowed: Vec<&str> = GIT_READONLY_VERBS.to_vec();
            allowed.extend(extra_verbs.iter().map(|s| s.as_str()));
            Err(AgentError::SandboxDenied(format!(
                "git verb `{v}` is not allowed here; allowed verbs: {}",
                allowed.join(", ")
            )))
        }
    }
}

/// Remote-operand policy for `git clone` / `fetch` / `pull` (plan
/// 1796759253278). The clone SOURCE is not covered by `FsSandbox`
/// (only the cwd is), so a local path or `file://` URL would copy
/// server files into the sandbox where the LLM can read them —
/// refused. Only `https://` / `http://` URLs without embedded
/// credentials are accepted. `clone` requires such a URL operand;
/// `fetch` / `pull` may omit it (they then use the repo's configured
/// `origin`, which the sandbox clone already built server-side).
fn validate_git_remote_args(verb: &str, args: &[String]) -> Result<(), AgentError> {
    let mut saw_url = false;
    for a in args {
        if a == "--" {
            break;
        }
        if a.starts_with('-') {
            continue; // flags already vetted by validate_git_args
        }
        if let Ok(u) = url::Url::parse(a) {
            let ok = matches!(u.scheme(), "https" | "http")
                && u.username().is_empty()
                && u.password().is_none();
            if !ok {
                return Err(AgentError::SandboxDenied(format!(
                    "git {verb}: URL `{}` is refused — only https:// or http:// without \
                     embedded credentials (user:pass@host) is allowed",
                    redact_arg(a)
                )));
            }
            saw_url = true;
            continue;
        }
        // Not a parseable URL: refuse anything that could name a local
        // or non-http remote — absolute paths, ~, file:, any other
        // scheme, scp-like user@host:path.
        if a.contains("://")
            || a.starts_with("file:")
            || a.starts_with('/')
            || a.starts_with('\\')
            || a.starts_with('~')
            || (a.contains('@') && a.contains(':'))
        {
            return Err(AgentError::SandboxDenied(format!(
                "git {verb}: operand `{}` is refused — the remote must be an https:// or \
                 http:// URL without credentials (file://, ssh/scp-like, absolute and ~ \
                 paths would read outside the sandbox)",
                redact_arg(a)
            )));
        }
    }
    if !saw_url && verb == "clone" {
        return Err(AgentError::SandboxDenied(format!(
            "git {verb}: no https:// or http:// URL operand found"
        )));
    }
    Ok(())
}

/// Substrings that mark an argument key as sensitive (compared
/// case-insensitively, `-` normalised to `_`).
const SENSITIVE_SUBSTRINGS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "authorization",
    "credential",
    "private_key",
];

fn is_sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace('-', "_");
    SENSITIVE_SUBSTRINGS
        .iter()
        .any(|s| k.contains(&s.replace('-', "_")))
}

/// Redact the value of one inline `key=value` / `key:value` argument
/// when the key looks sensitive. Returns the argument unchanged
/// otherwise.
fn redact_arg(arg: &str) -> String {
    for sep in ['=', ':'] {
        if let Some((key, value)) = arg.split_once(sep)
            && !value.is_empty()
            && is_sensitive_key(key)
        {
            return format!("{key}{sep}<redacted>");
        }
    }
    arg.to_string()
}

/// Render a whole argv for errors / confirmation / result envelopes —
/// never the raw argv. Handles both the inline `key=value` form and
/// the bare-flag form (`--token abc` → `--token <redacted>`).
pub fn redact_argv(argv: &[String]) -> String {
    let mut out: Vec<String> = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        let inline = redact_arg(a);
        if inline != *a {
            out.push(inline);
            i += 1;
            continue;
        }
        let bare = a.trim_start_matches('-');
        if !bare.is_empty() && is_sensitive_key(bare) {
            out.push(a.clone());
            // A following non-flag argument is the flag's value.
            if i + 1 < argv.len() && !argv[i + 1].starts_with('-') {
                out.push("<redacted>".to_string());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        out.push(a.clone());
        i += 1;
    }
    out.join(" ")
}

/// One captured run.
struct ExecOutcome {
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: String,
    stderr: String,
    out_truncated: bool,
    err_truncated: bool,
    out_total_bytes: u64,
    err_total_bytes: u64,
    duration_ms: u128,
}

/// One captured stream: keeps the first `cap` bytes plus a ring
/// buffer of the last `tail_cap` bytes, so an over-cap stream can be
/// rendered head+tail with a truncation marker (build errors usually
/// sit at the END of a log) while memory stays bounded no matter what
/// the child prints.
struct StreamCapture {
    head: Vec<u8>,
    ring: std::collections::VecDeque<u8>,
    total: u64,
    cap: usize,
    tail_cap: usize,
}

impl StreamCapture {
    fn new(cap: usize, tail_cap: usize) -> Self {
        Self {
            head: Vec::with_capacity(cap.min(1 << 20)),
            ring: std::collections::VecDeque::new(),
            total: 0,
            cap,
            tail_cap,
        }
    }

    async fn read_from<R: tokio::io::AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
    ) -> std::io::Result<()> {
        let mut chunk = [0u8; 8192];
        loop {
            let n = r.read(&mut chunk).await?;
            if n == 0 {
                return Ok(());
            }
            self.total += n as u64;
            let room = self.cap.saturating_sub(self.head.len());
            if room > 0 {
                let take = room.min(n);
                self.head.extend_from_slice(&chunk[..take]);
            }
            for &b in &chunk[..n] {
                self.ring.push_back(b);
            }
            while self.ring.len() > self.tail_cap {
                self.ring.pop_front();
            }
        }
    }

    /// `(text, truncated, total_bytes)`. A stream that fit in the cap
    /// is returned whole; an over-cap stream is a head and the ring
    /// tail joined by a marker naming the omitted byte count, with
    /// room reserved for the marker so the result still fits the cap.
    fn finish(self) -> (String, bool, u64) {
        let truncated = self.total > self.cap as u64;
        if !truncated {
            return (
                String::from_utf8_lossy(&self.head).into_owned(),
                false,
                self.total,
            );
        }
        let ring_len = self.ring.len();
        let keep = self.cap.saturating_sub(ring_len + 48).min(self.head.len());
        let omitted = self.total - keep as u64 - ring_len as u64;
        let mut out = self.head[..keep].to_vec();
        out.extend_from_slice(format!("\n…[{omitted} bytes truncated]…\n").as_bytes());
        out.extend(self.ring.iter().copied());
        if out.len() > self.cap {
            out.truncate(self.cap);
        }
        (String::from_utf8_lossy(&out).into_owned(), true, self.total)
    }
}

crate::agents::agent_descriptor!(
    ExecAgent,
    "local_exec",
    "local-exec-agent",
    confirm: OnArgs, |cfgs, _pool| {
        // same relaxed gating as the fs
        // tools — with [sandboxes] on, exec works inside an
        // active sandbox even with empty allowed_roots.
        if cfgs.local_fs.allowed_roots.is_empty() && !cfgs.sandboxes.sandbox_enabled {
            return Err(
                        "local-exec disabled: [agents.local_fs].allowed_roots is empty and [sandboxes] is off"
                            .into(),
                    );
        }
        Ok(Box::new(ExecAgent::from_config_with_sandbox(
            cfgs.local_fs.clone(),
            cfgs.local_exec.clone(),
            cfgs.sandboxes.clone(),
        )))
    }
);

#[async_trait]
impl Agent for ExecAgent {
    fn name(&self) -> &str {
        "local_exec"
    }

    fn description(&self) -> &str {
        "Run ONE allowlisted local command (argv array, no shell) with its working directory \
         inside one of the server's allowed local roots — e.g. `cargo test`, `make run-mock`, \
         `git log`, `rg -C 3 pattern`, `head -n 20 file`, `tail -n 50 log`. `argv[0]` must be \
         a bare name in [agents.local_exec].allowed_commands (default: the dev-loop profile \
         DEV_LOOP_ALLOWED_COMMANDS — cargo, make, git, rg, head, tail, node, python3, …); \
         only `git` has per-verb restrictions (read-only verbs plus the operator grant). \
         Non-git programs take their flags freely (`rg -C`, `head -n`, `tail -n +K` …). The \
         child runs with a scrubbed environment (no server secrets), a per-call timeout and \
         a stdout/stderr byte cap; an over-cap stream is returned head+tail with a \
         `…[N bytes truncated]…` marker, so errors at the end of a build log survive. The \
         `root` must be one of the configured allowed_roots and the optional `cwd` must stay \
         inside it (same sandbox as local_read_file). Every call requires explicit user \
         confirmation."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "root": {
                    "type": "string",
                    "description": format!(
                        "{} RELATIVE path only, never absolute. OPTIONAL when a dev sandbox is \\
                         attached to the session/task — it then defaults to the sandbox root and \\
                         resolves against it (for example \"worktrees/<id>\"); without a sandbox \\
                         it is required, resolved against the allowed roots.",
                        roots_description(&self.sandbox)
                    ),
                },
                "argv": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": 64,
                    "description": "The command as an argv array — NO shell: metacharacters are inert. argv[0] must be a bare name in allowed_commands (e.g. [\"cargo\", \"test\", \"-p\", \"nagent-server\"]). git is limited to read-only verbs (status, log, diff, show, branch, rev-parse, ls-files, grep, blame, describe, remote, tag, shortlog); other programs take their flags freely (rg -C 3, head -n 20, tail -n +10 …)."
                },
                "cwd": {
                    "type": "string",
                    "description": "Optional working directory relative to `root` (e.g. \"crates/nagent-server\"). Must resolve to a directory inside the allowed root; defaults to `root` itself."
                }
            },
            "required": ["argv"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "local",
            "exec",
            "commande",
            "command",
            "run",
            "lancer",
            "exécuter",
            "execute",
            "cargo",
            "test",
            "make",
            "git",
            "terminal",
            "shell",
            "debug",
            "build",
            "compiler",
        ]
    }

    /// Command output is untrusted (fence-wrapped) — the default.
    fn untrusted_output(&self) -> bool {
        true
    }

    fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        // when a dev sandbox is active the card
        // shows sandbox-relative paths (display only — enforcement
        // stays on absolute paths).
        let root_raw = args.get("root").and_then(|v| v.as_str()).unwrap_or("");
        let cwd_raw = args.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
        let root = display_root(ctx, root_raw);
        let cwd_disp = if cwd_raw.is_empty() {
            root
        } else {
            format!("{root}/{cwd_raw}")
        };
        let argv = args
            .get("argv")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let cmd = redact_argv(&argv);
        ConfirmationDecision::NeedsConfirmation {
            reason: format!(
                "`local_exec` executes a local command on the server: `{cmd}` with cwd \
                 `{cwd_disp}` (allowlisted programs only, scrubbed environment, timeout \
                 and output caps apply). The user must explicitly confirm in chat before \
                 this call runs. Wait for the user to click \"Autoriser\" in the chat UI; \
                 the tool will execute on their next message and you will see its result \
                 then."
            ),
        }
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let obj = args.as_object().ok_or_else(|| {
            AgentError::InvalidArguments("arguments must be a JSON object".into())
        })?;
        // `root` is optional when a dev sandbox is
        // active (defaults to the sandbox root).
        let root_arg = obj
            .get("root")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let argv: Vec<String> = obj
            .get("argv")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`argv` (array of strings) is required".into())
            })?
            .iter()
            .map(|v| {
                v.as_str().map(str::to_string).ok_or_else(|| {
                    AgentError::InvalidArguments("`argv` entries must be strings".into())
                })
            })
            .collect::<Result<_, _>>()?;
        let cwd_arg = obj
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // when a dev sandbox is attached to the
        // session/task, exec is confined to the sandbox root ONLY
        // (the operator allowed_roots are not visible in sandbox
        // mode), the command allowlist comes from
        // [sandboxes].allowed_commands (dev-large profile) and the
        // git verb policy gains [sandboxes].git_write_verbs. Without
        // an active sandbox the behavior is unchanged.
        let sandbox_root = ctx.sandbox_root().map(|p| p.to_path_buf());
        let (effective, root, allowed, extra_verbs, list_label): (
            FsSandbox,
            std::path::PathBuf,
            &[String],
            &[String],
            &str,
        ) = match &sandbox_root {
            Some(sr) => {
                if !ctx.sandbox_exec_allowed() {
                    return Err(AgentError::SandboxDenied(
                        "exec is disabled for this session (sandboxes.exec_enabled lock or \
                         the user preference sandbox_exec is off)"
                            .into(),
                    ));
                }
                let effective = FsSandbox::from_single_root(sr.clone());
                let root = match &root_arg {
                    Some(r) => effective.resolve_root(sr, r)?,
                    None => sr.clone(),
                };
                let (allowed, label) = if self.sandbox_cfg.sandbox_enabled
                    && !self.sandbox_cfg.allowed_commands.is_empty()
                {
                    (
                        self.sandbox_cfg.allowed_commands.as_slice(),
                        "[sandboxes].allowed_commands",
                    )
                } else {
                    (
                        self.cfg.allowed_commands.as_slice(),
                        "[agents.local_exec].allowed_commands",
                    )
                };
                let extra = if self.sandbox_cfg.sandbox_enabled {
                    self.sandbox_cfg.git_write_verbs.as_slice()
                } else {
                    &[]
                };
                (effective, root, allowed, extra, label)
            }
            None => {
                ensure_enabled(&self.sandbox)?;
                let root = match &root_arg {
                    Some(r) => self.sandbox.resolve_root_any(r)?,
                    None => {
                        return Err(AgentError::InvalidArguments(
                            "`root` (string) is required when no dev sandbox is active — a \
                             relative path inside one of the configured allowed_roots"
                                .into(),
                        ));
                    }
                };
                (
                    (*self.sandbox).clone(),
                    root,
                    self.cfg.allowed_commands.as_slice(),
                    self.cfg.git_write_verbs.as_slice(),
                    "[agents.local_exec].allowed_commands",
                )
            }
        };

        // Allowlist + per-program rules before any filesystem or
        // process access.
        validate_argv_ex(allowed, extra_verbs, &argv, list_label)?;

        let cwd = match &cwd_arg {
            Some(p) => {
                let target = effective.resolve_target(&root, p)?;
                if !target.is_dir() {
                    return Err(AgentError::InvalidArguments(format!(
                        "`cwd` `{p}` is not a directory under the root"
                    )));
                }
                target
            }
            None => root.clone(),
        };

        let outcome = self.run(&argv, &cwd).await?;
        // Payload paths stay RELATIVE (UI hygiene: no absolute path
        // ever reaches a tool card): `root` is the argument as passed,
        // `cwd` is relative to it, and diagnostics are rebased onto
        // that relative cwd so a multi-repo sandbox still points into
        // the right clone.
        let root_rel = root_arg.as_deref().unwrap_or("").to_string();
        let cwd_rel = cwd
            .strip_prefix(&root)
            .map(|r| {
                if r.as_os_str().is_empty() {
                    std::path::Path::new(".")
                } else {
                    r
                }
            })
            .unwrap_or_else(|_| std::path::Path::new("."))
            .to_path_buf();
        let mut diagnostics = nagent_support::diagnostics::extract_diagnostics(&format!(
            "{}\n{}",
            outcome.stdout, outcome.stderr
        ));
        for d in &mut diagnostics {
            let p = std::path::Path::new(&d.file);
            let rel = if p.is_absolute() {
                p.strip_prefix(&cwd).unwrap_or(p)
            } else {
                p
            };
            d.file = cwd_rel.join(rel).to_string_lossy().into_owned();
        }
        Ok(crate::agents::local_fs::ok(json!({
            "root": root_rel,
            "cwd": cwd_rel.display().to_string(),
            "command": redact_argv(&argv),
            "exit_code": outcome.exit_code,
            "timed_out": outcome.timed_out,
            "duration_ms": outcome.duration_ms,
            "stdout": outcome.stdout,
            "stderr": outcome.stderr,
            "stdout_truncated": outcome.out_truncated,
            "stderr_truncated": outcome.err_truncated,
            "stdout_total_bytes": outcome.out_total_bytes,
            "stderr_total_bytes": outcome.err_total_bytes,
            "max_output_bytes": self.cfg.max_output_bytes,
            "output_tail_bytes": self.cfg.output_tail_bytes,
            "diagnostics": diagnostics,
        })))
    }
}

impl ExecAgent {
    async fn run(&self, argv: &[String], cwd: &Path) -> Result<ExecOutcome, AgentError> {
        let cap = self.cfg.max_output_bytes.max(1);
        let tail_cap = self.cfg.output_tail_bytes.min(cap).max(1);
        let timeout = Duration::from_millis(self.cfg.timeout_ms.max(1));
        let display = redact_argv(argv);

        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Scrubbed environment: no server secret reaches the child.
            .env_clear();
        for key in CHILD_ENV_ALLOWLIST {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        let mut child = cmd.spawn().map_err(|e| {
            AgentError::AgentFailed(format!("cannot spawn `{}`: {e}", redact_arg(&argv[0])))
        })?;

        let start = Instant::now();
        let mut stdout = child.stdout.take().expect("stdout piped");
        let mut stderr = child.stderr.take().expect("stderr piped");
        // The captures live OUTSIDE the timed future, so a timeout
        // still returns the partial head/tail read so far instead of
        // dropping the output entirely.
        let mut out_cap = StreamCapture::new(cap, tail_cap);
        let mut err_cap = StreamCapture::new(cap, tail_cap);
        let status = tokio::time::timeout(timeout, async {
            let _ = out_cap.read_from(&mut stdout).await;
            let _ = err_cap.read_from(&mut stderr).await;
            child.wait().await
        })
        .await;

        let duration_ms = start.elapsed().as_millis();
        let (out, out_trunc, out_total) = out_cap.finish();
        let (err, err_trunc, err_total) = err_cap.finish();
        match status {
            Ok(wait) => {
                let status = wait.map_err(|e| {
                    AgentError::AgentFailed(format!("cannot wait on `{display}`: {e}"))
                })?;
                Ok(ExecOutcome {
                    exit_code: status.code(),
                    timed_out: false,
                    stdout: out,
                    stderr: err,
                    out_truncated: out_trunc,
                    err_truncated: err_trunc,
                    out_total_bytes: out_total,
                    err_total_bytes: err_total,
                    duration_ms,
                })
            }
            Err(_) => {
                let _ = child.kill().await;
                Ok(ExecOutcome {
                    exit_code: None,
                    timed_out: true,
                    stdout: out,
                    stderr: err,
                    out_truncated: out_trunc,
                    err_truncated: err_trunc,
                    out_total_bytes: out_total,
                    err_total_bytes: err_total,
                    duration_ms,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::ServiceRegistry;
    use serde_json::json;
    use std::path::PathBuf;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("nagent-localexec-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            std::fs::write(dir.join("hello.txt"), "hello world\n").unwrap();
            Self(dir)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fs_cfg(root: &Path) -> LocalFsAgentConfig {
        LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    fn exec_cfg() -> LocalExecAgentConfig {
        LocalExecAgentConfig::default()
    }

    fn agent(root: &Path) -> ExecAgent {
        ExecAgent::from_config(fs_cfg(root), exec_cfg())
    }

    fn ctx() -> UserContext {
        UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(ServiceRegistry::empty()),
        )
    }

    fn argv(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allowlist_rejects_unknown_program_and_paths() {
        let cfg = exec_cfg();
        for bad in [
            vec!["rm".to_string()],
            vec!["sh".to_string(), "-c".into(), "id".into()],
            vec!["/bin/sh".to_string()],
            vec!["./cargo".to_string()],
            vec!["env".to_string()],
        ] {
            let err = validate_argv(&cfg, &bad).unwrap_err();
            assert!(
                matches!(
                    err,
                    AgentError::SandboxDenied(_) | AgentError::InvalidArguments(_)
                ),
                "expected refusal for {bad:?}, got {err:?}"
            );
        }
        for ok in [
            vec!["cargo".to_string(), "--version".into()],
            vec!["make".to_string(), "run-mock".into()],
            vec!["rg".to_string(), "TODO".into()],
            // rg flags pass freely (only git has per-verb rules).
            vec!["rg".to_string(), "-C".into(), "3".into(), "needle".into()],
            vec![
                "head".to_string(),
                "-n".into(),
                "20".into(),
                "hello.txt".into(),
            ],
            vec![
                "tail".to_string(),
                "-n".into(),
                "20".into(),
                "hello.txt".into(),
            ],
            vec![
                "tail".to_string(),
                "-n".into(),
                "+5".into(),
                "hello.txt".into(),
            ],
            // read-only git verbs incl. diff / show / blame / grep
            vec!["git".to_string(), "diff".into(), "--stat".into()],
            vec!["git".to_string(), "show".into(), "HEAD~1".into()],
            vec!["git".to_string(), "blame".into(), "hello.txt".into()],
            vec!["git".to_string(), "grep".into(), "hello".into()],
        ] {
            assert!(validate_argv(&cfg, &ok).is_ok(), "expected ok for {ok:?}");
        }
    }

    #[test]
    fn argv_shape_is_validated() {
        let cfg = exec_cfg();
        assert!(validate_argv(&cfg, &[]).is_err());
        assert!(validate_argv(&cfg, &argv(&[""])).is_err());
        assert!(validate_argv(&cfg, &argv(&["cargo", "a\0b"])).is_err());
        let long = "x".repeat(MAX_ARG_CHARS + 1);
        assert!(validate_argv(&cfg, &argv(&["cargo", &long])).is_err());
        let many = vec!["cargo".to_string()]
            .into_iter()
            .chain(std::iter::repeat_n("x".to_string(), MAX_ARGV_LEN))
            .collect::<Vec<_>>();
        assert!(validate_argv(&cfg, &many).is_err());
    }

    #[test]
    fn git_write_verbs_and_dangerous_flags_are_refused() {
        let cfg = exec_cfg();
        for bad in [
            vec!["git", "commit", "-m", "x"],
            vec!["git", "push"],
            vec!["git", "add", "."],
            vec!["git", "checkout", "-b", "x"],
            vec!["git", "reset", "--hard"],
            vec![
                "git",
                "-c",
                "http.extraHeader=Authorization: Bearer x",
                "log",
            ],
            vec!["git", "--git-dir=/etc", "log"],
            vec!["git", "-C", "/", "status"],
            vec!["git", "--exec=sh", "log"],
            vec!["git", "--upload-pack=sh", "fetch"],
            vec!["git", "pull", "--upload-pack=sh", "origin"],
            vec!["git", "fetch", "--upload-pack=sh"],
            vec!["git", "pull", "--exec=sh", "origin"],
            vec!["git", "-c", "core.pager=sh", "pull"],
        ] {
            let v = argv(&bad);
            let err = validate_argv(&cfg, &v).unwrap_err();
            assert!(
                matches!(err, AgentError::SandboxDenied(_)),
                "expected SandboxDenied for {bad:?}, got {err:?}"
            );
            // The refusal message must not echo the smuggled secret.
            assert!(
                !err.to_string().contains("Bearer x"),
                "secret leaked in error: {err}"
            );
        }
        for ok in [
            vec!["git", "status"],
            vec!["git", "log", "--oneline", "-5"],
            vec!["git", "diff", "HEAD~1"],
            vec!["git", "--no-pager", "show", "HEAD"],
        ] {
            assert!(
                validate_argv(&cfg, &argv(&ok)).is_ok(),
                "expected ok for {ok:?}"
            );
        }
    }

    #[test]
    fn redaction_masks_secret_looking_values() {
        let v = argv(&[
            "cargo",
            "test",
            "--token=abc123secret",
            "GITHUB_TOKEN:xyz",
            "password=hunter2",
            "--api-key",
            "sekrit",
            "--features",
            "all-agents",
        ]);
        let r = redact_argv(&v);
        assert!(r.contains("--token=<redacted>"), "got: {r}");
        assert!(r.contains("GITHUB_TOKEN:<redacted>"), "got: {r}");
        assert!(r.contains("password=<redacted>"), "got: {r}");
        assert!(r.contains("--api-key <redacted>"), "got: {r}");
        assert!(r.contains("--features all-agents"), "got: {r}");
        for secret in ["abc123secret", "xyz", "hunter2", "sekrit"] {
            assert!(!r.contains(secret), "secret {secret:?} leaked in: {r}");
        }
        let v2 = argv(&["cargo", "build", "--features=all-agents"]);
        assert_eq!(redact_argv(&v2), "cargo build --features=all-agents");
    }

    #[tokio::test]
    async fn exec_runs_allowlisted_command_and_captures_output() {
        let tmp = TempRoot::new();
        let mut cfg = exec_cfg();
        cfg.allowed_commands = vec!["printf".to_string()];
        let agent = ExecAgent::from_config(fs_cfg(tmp.0.as_ref()), cfg);
        let out = agent
            .invoke(
                &ctx(),
                json!({"root": ".", "argv": ["printf", "hello-from-exec"]}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["exit_code"], 0);
        assert_eq!(v["data"]["timed_out"], false);
        assert!(
            v["data"]["stdout"]
                .as_str()
                .unwrap()
                .contains("hello-from-exec")
        );
        assert_eq!(v["data"]["command"], "printf hello-from-exec");
    }

    #[tokio::test]
    async fn exec_envelope_carries_cwd_resolved_diagnostics() {
        let tmp = TempRoot::new();
        let mut cfg = exec_cfg();
        cfg.allowed_commands = vec!["printf".to_string()];
        let agent = ExecAgent::from_config(fs_cfg(tmp.0.as_ref()), cfg);
        // printf emits a rustc-shaped diagnostic with a crate-relative
        // path; the envelope must rebase it onto the cwd, relative to
        // the root (no absolute path in the payload).
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": ".",
                    "argv": ["printf", "error[E0308]: mismatched types\n  --> src/main.rs:42:5\n"],
                    "cwd": "sub",
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        let diags = v["data"]["diagnostics"].as_array().unwrap();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0]["tool"], "rustc");
        assert_eq!(diags[0]["severity"], "error");
        assert_eq!(diags[0]["line"], 42);
        assert_eq!(diags[0]["col"], 5);
        assert_eq!(diags[0]["file"].as_str().unwrap(), "sub/src/main.rs");
        assert!(v["data"]["cwd"].as_str().unwrap().ends_with("sub"));
    }

    #[tokio::test]
    async fn exec_reports_nonzero_exit() {
        let tmp = TempRoot::new();
        let agent = agent(tmp.0.as_ref());
        let out = agent
            .invoke(
                &ctx(),
                json!({"root": ".", "argv": ["tail", "no-such-file"]}),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_ne!(v["data"]["exit_code"], 0);
        assert!(
            v["data"]["stderr"]
                .as_str()
                .unwrap()
                .contains("no-such-file")
        );
    }

    #[tokio::test]
    async fn exec_output_is_capped() {
        let tmp = TempRoot::new();
        let mut cfg = exec_cfg();
        cfg.max_output_bytes = 8;
        cfg.allowed_commands = vec!["cat".to_string()];
        let agent = ExecAgent::from_config(fs_cfg(tmp.0.as_ref()), cfg);
        let out = agent
            .invoke(&ctx(), json!({"root": ".", "argv": ["cat", "hello.txt"]}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let stdout = v["data"]["stdout"].as_str().unwrap();
        assert!(stdout.len() <= 8, "stdout over cap: {stdout:?}");
        assert_eq!(v["data"]["stdout_truncated"], true);
        assert_eq!(v["data"]["stdout_total_bytes"], 12);
    }

    #[tokio::test]
    async fn exec_over_cap_output_keeps_head_and_tail_with_marker() {
        let tmp = TempRoot::new();
        // 10_000 numbered lines: the head holds line 1, the tail the
        // last lines — a build error at the end survives truncation.
        let mut big = String::new();
        for i in 0..10_000 {
            big.push_str(&format!("line {i:05}\n"));
        }
        std::fs::write(tmp.0.join("big.txt"), &big).unwrap();
        let mut cfg = exec_cfg();
        cfg.max_output_bytes = 1024;
        cfg.output_tail_bytes = 256;
        cfg.allowed_commands = vec!["cat".to_string()];
        let agent = ExecAgent::from_config(fs_cfg(tmp.0.as_ref()), cfg);
        let out = agent
            .invoke(&ctx(), json!({"root": ".", "argv": ["cat", "big.txt"]}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let stdout = v["data"]["stdout"].as_str().unwrap();
        assert_eq!(v["data"]["stdout_truncated"], true);
        assert_eq!(v["data"]["stdout_total_bytes"], big.len() as u64);
        assert!(stdout.len() <= 1024, "over cap: {}", stdout.len());
        assert!(stdout.contains("line 00000"), "head lost: {stdout}");
        assert!(stdout.contains("line 09999"), "tail lost: {stdout}");
        assert!(stdout.contains("bytes truncated"), "no marker: {stdout}");
    }

    #[tokio::test]
    async fn stream_capture_under_cap_returns_whole_stream() {
        let data: Vec<u8> = (0..500u32).map(|i| b'a' + (i % 26) as u8).collect();
        let mut cap = StreamCapture::new(1000, 100);
        let mut slice: &[u8] = &data[..];
        cap.read_from(&mut slice).await.unwrap();
        let (text, truncated, total) = cap.finish();
        assert!(!truncated);
        assert_eq!(total, 500);
        assert_eq!(text.as_bytes(), &data[..]);
    }

    #[tokio::test]
    async fn stream_capture_over_cap_returns_head_marker_tail_within_cap() {
        let data: Vec<u8> = (0..10_000u32).map(|i| b'a' + (i % 26) as u8).collect();
        let mut cap = StreamCapture::new(1000, 100);
        let mut slice: &[u8] = &data[..];
        cap.read_from(&mut slice).await.unwrap();
        let (text, truncated, total) = cap.finish();
        assert!(truncated);
        assert_eq!(total, 10_000);
        let bytes = text.as_bytes();
        assert!(bytes.len() <= 1000, "over cap: {}", bytes.len());
        assert!(bytes[..5] == data[..5], "head mismatch");
        assert!(
            bytes.windows(100).any(|w| w == &data[data.len() - 100..]),
            "tail missing"
        );
        assert!(text.contains("9000 bytes truncated") || text.contains("bytes truncated"));
    }

    #[tokio::test]
    async fn exec_times_out_and_kills() {
        let tmp = TempRoot::new();
        let mut cfg = exec_cfg();
        cfg.timeout_ms = 150;
        cfg.allowed_commands = vec!["sleep".to_string()];
        let agent = ExecAgent::from_config(fs_cfg(tmp.0.as_ref()), cfg);
        let out = agent
            .invoke(&ctx(), json!({"root": ".", "argv": ["sleep", "30"]}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["timed_out"], true);
        assert_eq!(v["data"]["exit_code"], Value::Null);
    }

    #[tokio::test]
    async fn exec_refuses_non_allowlisted_command_end_to_end() {
        let tmp = TempRoot::new();
        let agent = agent(tmp.0.as_ref());
        let err = agent
            .invoke(&ctx(), json!({"root": ".", "argv": ["rm", "-rf", "/"]}))
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn exec_sandbox_confines_root_and_cwd() {
        let tmp = TempRoot::new();
        let agent = agent(tmp.0.as_ref());
        // Absolute root arguments are refused outright (`cargo
        // --version` is allowlisted, so the failure comes from the
        // root validation, not the command list).
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": "/etc", "argv": ["cargo", "--version"]}),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        assert!(err.to_string().contains("relative path"), "got {err}");
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": ".", "cwd": "../..", "argv": ["cargo", "--version"]}),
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
                json!({"root": ".", "cwd": "hello.txt", "argv": ["cargo", "--version"]}),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        let out = agent
            .invoke(
                &ctx(),
                json!({
                    "root": ".",
                    "cwd": "sub",
                    "argv": ["cargo", "--version"],
                }),
            )
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["exit_code"], 0);
        assert!(v["data"]["cwd"].as_str().unwrap().ends_with("sub"));
    }

    #[tokio::test]
    async fn empty_allowed_roots_disables_the_tool() {
        let agent = ExecAgent::from_config(LocalFsAgentConfig::default(), exec_cfg());
        let err = agent
            .invoke(
                &ctx(),
                json!({"root": "/tmp", "argv": ["cargo", "--version"]}),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("disabled"), "got {err}");
    }

    #[tokio::test]
    async fn confirmation_names_the_redacted_command() {
        let tmp = TempRoot::new();
        let agent = agent(tmp.0.as_ref());
        let decision = agent.requires_confirmation(
            &ctx(),
            &json!({
                "root": ".",
                "argv": ["cargo", "test", "--token", "supersecret"],
            }),
        );
        match decision {
            ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("local_exec"));
                assert!(
                    reason.contains("cargo test --token <redacted>"),
                    "got: {reason}"
                );
                assert!(!reason.contains("supersecret"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert!(agent.allow_session_override());
    }

    fn dev_sandbox_cfg() -> crate::SandboxAgentConfig {
        crate::SandboxAgentConfig {
            sandbox_enabled: true,
            allowed_commands: vec!["git".into(), "cargo".into(), "printf".into()],
            git_write_verbs: vec!["init".into(), "clone".into(), "add".into(), "commit".into()],
        }
    }

    fn sandbox_agent(root: &Path, sandbox_cfg: crate::SandboxAgentConfig) -> ExecAgent {
        ExecAgent::from_config_with_sandbox(fs_cfg(root), exec_cfg(), sandbox_cfg)
    }

    fn sandbox_ctx(root: &Path, exec_allowed: bool) -> UserContext {
        let mut c = ctx();
        c.set_sandbox(root.to_path_buf(), true, exec_allowed, None);
        c
    }

    #[test]
    fn bare_path_git_grant_widens_only_local_history_verbs() {
        let mut cfg = exec_cfg();
        cfg.git_write_verbs = crate::ALLOWABLE_GIT_WRITE_VERBS
            .iter()
            .map(|s| s.to_string())
            .collect();
        for ok in [
            &argv(&["git", "add", "."])[..],
            &argv(&["git", "commit", "-m", "x"])[..],
            &argv(&["git", "switch", "-c", "feat"])[..],
            &argv(&["git", "status"])[..],
            &argv(&["git", "fetch"])[..],
            &argv(&["git", "pull"])[..],
        ] {
            assert!(
                validate_argv_ex(&cfg.allowed_commands, &cfg.git_write_verbs, ok, "test").is_ok(),
                "expected acceptance for {ok:?}"
            );
        }
        for bad in [
            &argv(&["git", "push"])[..],
            &argv(&["git", "remote", "add", "o", "https://h/r.git"])[..],
        ] {
            assert!(
                validate_argv_ex(&cfg.allowed_commands, &cfg.git_write_verbs, bad, "test").is_err(),
                "remote verbs must stay refused even when granted: {bad:?}"
            );
        }
    }

    #[test]
    fn remote_verbs_are_not_grantable() {
        assert!(
            !crate::ALLOWABLE_GIT_WRITE_VERBS.contains(&"push"),
            "`git push` must not be grantable (AGENTS.md §7)"
        );
    }

    #[test]
    fn default_allowlist_covers_a_dev_loop_toolchain() {
        let cfg = LocalExecAgentConfig::default();
        for prog in [
            "cargo",
            "git",
            "deno",
            "npm",
            "pnpm",
            "node",
            "go",
            "gofmt",
            "golangci-lint",
        ] {
            assert!(
                cfg.allowed_commands.iter().any(|c| c == prog),
                "default allowlist must include `{prog}`"
            );
        }
        assert!(cfg.git_write_verbs.is_empty(), "no write verb by default");
    }

    #[test]
    fn dev_loop_profile_covers_the_go_toolchain() {
        for prog in ["go", "gofmt", "gopls", "golangci-lint", "staticcheck"] {
            assert!(
                crate::DEV_LOOP_ALLOWED_COMMANDS.contains(&prog),
                "dev-loop profile must include `{prog}`"
            );
        }
    }

    #[test]
    fn git_write_verbs_require_an_explicit_grant() {
        let scfg = dev_sandbox_cfg();
        for v in [
            &argv(&["git", "init"])[..],
            &argv(&["git", "commit", "-m", "x"])[..],
        ] {
            assert!(
                validate_argv_ex(&scfg.allowed_commands, &[], v, "test").is_err(),
                "expected refusal without extra verbs for {v:?}"
            );
        }
        assert!(
            validate_argv_ex(
                &scfg.allowed_commands,
                &scfg.git_write_verbs,
                &argv(&["git", "commit", "-m", "x"]),
                "test"
            )
            .is_ok()
        );
        assert!(
            validate_argv_ex(
                &scfg.allowed_commands,
                &scfg.git_write_verbs,
                &argv(&["git", "push"]),
                "test"
            )
            .is_err()
        );
        for bad in [
            argv(&["git", "-c", "http.extraHeader=x", "commit", "-m", "y"]),
            argv(&["git", "--config", "a=b", "status"]),
            argv(&["git", "--git-dir=/etc", "status"]),
        ] {
            assert!(
                validate_argv_ex(&scfg.allowed_commands, &scfg.git_write_verbs, &bad, "test")
                    .is_err()
            );
            assert!(validate_argv(&exec_cfg(), &bad).is_err());
        }
    }

    #[test]
    fn git_clone_remote_url_policy() {
        let verbs: Vec<String> = ["clone", "fetch", "pull"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let git_only: Vec<String> = vec!["git".into()];
        assert!(
            validate_argv_ex(
                &git_only,
                &verbs,
                &argv(&["git", "clone", "--depth", "1", "https://example.com/r.git"]),
                "test"
            )
            .is_ok()
        );
        assert!(
            validate_argv_ex(
                &git_only,
                &verbs,
                &argv(&["git", "clone", "http://example.com/r.git"]),
                "test"
            )
            .is_ok()
        );
        for ok in [
            vec!["git", "fetch", "origin"],
            vec!["git", "fetch"],
            vec!["git", "pull", "origin", "main"],
            vec!["git", "pull"],
            vec!["git", "pull", "https://example.com/r.git", "main"],
        ] {
            let v = argv(&ok);
            assert!(
                validate_argv_ex(&git_only, &verbs, &v, "test").is_ok(),
                "fetch/pull with no URL operand use the configured origin: {ok:?}"
            );
        }
        for bad in [
            vec!["git", "clone", "file:///etc"],
            vec!["git", "clone", "https://user:pass@example.com/r.git"],
            vec!["git", "clone", "git@github.com:org/repo.git"],
            vec!["git", "clone", "/etc/passwd"],
            vec!["git", "clone", "~/repo"],
            vec!["git", "clone", "../local"],
            vec!["git", "clone"], // no URL operand at all
            vec!["git", "fetch", "file:///etc"],
            vec!["git", "fetch", "/etc/passwd"],
            vec!["git", "pull", "git@github.com:org/repo.git", "main"],
            vec!["git", "pull", "--upload-pack=sh", "origin"],
        ] {
            let v = argv(&bad);
            let err = match validate_argv_ex(&git_only, &verbs, &v, "test") {
                Ok(()) => panic!("ACCEPTED BUT SHOULD BE REFUSED: {bad:?}"),
                Err(e) => e,
            };
            assert!(
                matches!(err, AgentError::SandboxDenied(_)),
                "expected SandboxDenied for {bad:?}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn exec_in_sandbox_defaults_root_and_confines_cwd() {
        let tmp = TempRoot::new();
        let agent = sandbox_agent(tmp.0.as_ref(), dev_sandbox_cfg());
        let root = tmp.0.canonicalize().unwrap();
        let c = sandbox_ctx(&root, true);
        // `root` omitted → runs in the sandbox root; the sandbox
        // allowlist (not [agents.local_exec]) is in effect.
        let out = agent
            .invoke(&c, json!({"argv": ["printf", "hi-from-sandbox"]}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["exit_code"], 0);
        assert_eq!(v["data"]["root"], "");
        assert!(
            v["data"]["stdout"]
                .as_str()
                .unwrap()
                .contains("hi-from-sandbox")
        );
        let err = agent
            .invoke(&c, json!({"argv": ["printf", "x"], "cwd": "../.."}))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                AgentError::InvalidArguments(_) | AgentError::SandboxDenied(_)
            ),
            "got {err:?}"
        );
        let err = agent
            .invoke(&c, json!({"root": "/etc", "argv": ["printf", "x"]}))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        assert!(err.to_string().contains("relative path"), "got {err}");
        let out = agent
            .invoke(&c, json!({"argv": ["printf", "sub"], "cwd": "sub"}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["data"]["cwd"].as_str().unwrap().ends_with("sub"));
    }

    #[tokio::test]
    async fn exec_refused_when_sandbox_exec_capability_off() {
        let tmp = TempRoot::new();
        let agent = sandbox_agent(tmp.0.as_ref(), dev_sandbox_cfg());
        let root = tmp.0.canonicalize().unwrap();
        let c = sandbox_ctx(&root, false);
        let err = agent
            .invoke(&c, json!({"argv": ["printf", "x"]}))
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        assert!(err.to_string().contains("exec"), "got {err}");
    }

    #[tokio::test]
    async fn exec_without_sandbox_still_requires_explicit_root() {
        let tmp = TempRoot::new();
        let agent = sandbox_agent(tmp.0.as_ref(), dev_sandbox_cfg());
        let err = agent
            .invoke(&ctx(), json!({"argv": ["cargo", "--version"]}))
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "got {err:?}"
        );
        assert!(err.to_string().contains("no dev sandbox"), "got {err}");
    }

    #[test]
    fn child_env_allowlist_carries_no_secret_names() {
        for key in CHILD_ENV_ALLOWLIST {
            let k = key.to_ascii_lowercase();
            assert!(
                !["token", "secret", "password", "key", "api"]
                    .iter()
                    .any(|s| k.contains(s)),
                "env allowlist entry {key} looks sensitive"
            );
        }
    }
}

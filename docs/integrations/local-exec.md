# Local command execution (`local_exec`)

The `local_exec` agent (plan 1796022909851 gap G1) lets the chat run
**one allowlisted local command** inside the `local_fs` sandbox —
so it can run the test suite, boot a dev server or inspect git
history on the server's disk, complementing the read-only
`local_list_files` / `local_read_file` tools.

## Wire surface

| Tool | Kind | Confirmation | Args |
| --- | --- | --- | --- |
| `local_exec` | exec (sandboxed) | confirm (inline card) | `root`, `argv`, `cwd?` |

`argv` is an **array of strings executed directly — there is no
shell**, so `;`, `|`, `&&`, backticks and `$(…)` are inert literal
arguments. `argv[0]` must be a bare program name (no `/`) present in
`[agents.local_exec].allowed_commands`.

Every call triggers the inline approval card (it executes code on
the server); the "Toujours pour cette session" override applies,
and so does the persisted "Toujours autoriser" grant (revocable in
Settings → Tools). Tool
output is wrapped in the untrusted-input fence, because command
output from a cloned repo can carry prompt-injection content.

## Security model

- **Allowlist.** Only bare names in `allowed_commands` (default is
  the dev-loop profile: `cargo`, `rustc`, `rustfmt`, `go`, `gofmt`,
  `gopls`, `golangci-lint`, `staticcheck`, `golint`, `make`, `cmake`,
  `git`, `rg`, `grep`, `tail`, `head`, `find`, `ls`, `cat`, `wc`,
  `diff`, `deno`, `node`, `npm`, `npx`, `pnpm`, `yarn`, `bun`,
  `python3`, `pip3`) can run. Anything else — including paths like
  `/bin/sh` — is refused with `SandboxDenied`.
- **`git` is read-only by default, writable only by explicit grant.**
  The verbs `status`, `log`, `diff`, `show`, `branch`, `rev-parse`,
  `ls-files`, `grep`, `blame`, `describe`, `tag`, `shortlog`, `fetch`
  and `pull` are always accepted (`git remote` only for listing and
  `get-url`).
  Write verbs (`commit`, `add`, `rm`, `checkout`, `switch`, `merge`,
  `rebase`, `reset`, `tag`, `stash`, …) are refused unless the
  operator lists them in `git_write_verbs` — that is the explicit
  per-operator grant the dev loop needs to branch and commit.
  `push` and `remote add/set-url` are refused **even when granted**:
  the agent never pushes (AGENTS.md §7), and a rewritten remote could
  redirect a later push. `fetch` / `pull` need no grant but are held
  to the same remote-operand policy as `clone` (http(s) only, no
  embedded credentials). Dangerous flags
  (`-c` inline config which can smuggle `http.extraHeader` tokens,
  `-C` / `--git-dir` / `--work-tree` path changes, `--exec`,
  `--upload-pack`) are always refused, wherever they appear in argv.
- **Sandbox.** `root` is a RELATIVE path resolved against the active
  sandbox root (without a sandbox: against `[agents.local_fs].allowed_roots`,
  exactly one match required — empty list disables `local_exec` too).
  Absolute paths are refused. The optional `cwd`
  goes through the same four-layer validation as `local_read_file`
  (lexical → symlink components → canonicalise → confine) and must
  be a directory inside the root.
- **Scrubbed environment.** The child runs with `env_clear()` plus a
  small allowlist (`PATH`, `HOME`, `TERM`, `LANG`, `LC_ALL`,
  `LC_CTYPE`, `TMPDIR`, `CARGO_HOME`, `RUSTUP_HOME`), so toolchains
  work but no server secret (API keys, vault key, DB URL) is ever
  visible to the child process.
- **Caps.** Per-call timeout (`timeout_ms`, the child is killed on
  expiry, result carries `timed_out: true` and the partial output read
  so far), an output cap (`max_output_bytes` applied separately to
  stdout and stderr, read with a hard byte limit so a runaway command
  cannot exhaust memory), argv capped at 64 entries of 4 KiB each.
  An over-cap stream is returned **head+tail**: the first
  `max_output_bytes - output_tail_bytes` bytes and the last
  `output_tail_bytes` bytes joined by a `…[N bytes truncated]…`
  marker, so errors at the END of a build log survive truncation;
  `stdout_total_bytes` / `stderr_total_bytes` report the real sizes.
- **Flags.** Only `git` has per-verb rules; every other allowlisted
  program takes its flags freely — `rg -C 3 pattern`, `head -n 20 f`,
  `tail -n +10 f` all pass validation as-is.
- **Redaction (AGENTS.md §6).** The command is rendered through
  `redact_argv` in the confirmation card, in every error string and
  in the result envelope: `key=value` / `key:value` arguments with a
  sensitive key (`token`, `secret`, `password`, `api_key`,
  `authorization`, `credential`, `private_key`, …) and the value
  after a bare `--token`-style flag are replaced by `<redacted>`.
  Command output is never embedded in an error string.

## Configuration

### `[agents.local_exec]` (operator, optional)

```toml
[agents.local_exec]
allowed_commands  = ["cargo", "make", "git", "rg", "tail"]  # bare names, no paths; default is the dev-loop profile above
timeout_ms        = 60_000    # per-call timeout; child killed on expiry
max_output_bytes  = 65_536    # 64 KiB cap on stdout AND on stderr, per call (head+tail when over)
output_tail_bytes = 16_384    # bytes kept from the END of each over-cap stream
git_write_verbs   = []        # no git write verb unless granted here
```

The sandbox roots are **shared** with the read-only tools:
`[agents.local_fs].allowed_roots` (env `LOCAL_FS_ALLOWED_ROOTS`).

Env equivalents (`env > TOML > default`):

| TOML field                        | Env var                          |
| ---                               | ---                              |
| `agents.local_exec.allowed_commands` | `LOCAL_EXEC_ALLOWED_COMMANDS` (comma-separated) |
| `agents.local_exec.timeout_ms`    | `LOCAL_EXEC_TIMEOUT_MS`          |
| `agents.local_exec.max_output_bytes` | `LOCAL_EXEC_MAX_OUTPUT_BYTES` |
| `agents.local_exec.output_tail_bytes` | `LOCAL_EXEC_OUTPUT_TAIL_BYTES` |
| `agents.local_exec.git_write_verbs` | `LOCAL_EXEC_GIT_WRITE_VERBS` (comma-separated) |

Unknown and remote verbs in `git_write_verbs` are dropped at boot, so a
typo cannot silently widen the policy. `fetch` and `pull` are always
available and need no entry here.

### Long-build profile (dev loop)

The 60 s / 64 KiB defaults are tuned for inspection commands, not for a
full `cargo test --workspace`. For an agent-driven dev loop widen both:

```toml
[agents.local_exec]
timeout_ms       = 600_000     # 10 min per call
max_output_bytes = 262_144     # 256 KiB per stream
git_write_verbs  = ["add", "commit", "switch", "restore"]
```

Equivalently `LOCAL_EXEC_TIMEOUT_MS=600000` and
`LOCAL_EXEC_MAX_OUTPUT_BYTES=262144`. Granting the write verbs lets the
agent create a branch and commit on it; the human still reviews and
pushes.

### Cargo feature

`local-exec-agent` — **part of `all-agents`** (compiled in the
standard `make run` / Docker `all` builds; only a bare
`cargo build -p nagent-server` without features excludes it). At
runtime the agent is registered only when
`[agents.local_fs].allowed_roots` is non-empty or
`[sandboxes].enabled` is true — empty `allowed_roots` disables it
(fail-closed).

The agent is only registered when the feature is on AND
`allowed_roots` is non-empty; otherwise the descriptor table refuses
to build it and the LLM never sees the tool.

## Result envelope

```json
{
  "ok": true,
  "data": {
    "root": "/srv/repos/nagent",
    "cwd": "/srv/repos/nagent",
    "command": "cargo test -p nagent-server",
    "exit_code": 0,
    "timed_out": false,
    "duration_ms": 812,
    "stdout": "…",
    "stderr": "…",
    "stdout_truncated": false,
    "stderr_truncated": false,
    "stdout_total_bytes": 65536,
    "stderr_total_bytes": 1024,
    "max_output_bytes": 65536,
    "output_tail_bytes": 16384,
    "diagnostics": [
      {
        "tool": "rustc",
        "file": "/srv/repos/nagent/git/myrepo/src/main.rs",
        "line": 42,
        "col": 5,
        "severity": "error",
        "message": "error[E0308]: mismatched types"
      }
    ]
  }
}
```

`command` is the **redacted** rendering. `exit_code` is `null` when
the call timed out (the child was killed).

`diagnostics` (plan 1797854520000 phase 1, H1) is parsed from the
capped stdout+stderr by `nagent_support::diagnostics::extract_diagnostics`
— pure string parsing of untrusted output, which stays fence-wrapped
for the LLM unchanged. Recognised shapes: rustc/cargo
(`--> path:line:col` and `path:line:col: error:`), gcc/clang,
tsc/eslint (`path(line,col): error TS…`), Go, pytest/generic
(`path:line:`). Capped at 200 entries with 300-char messages. Relative
`file` paths are resolved against the resolved `cwd`, so in a
multi-repo sandbox a `file:line` always points into the right clone;
the run view surfaces them on `tool.local_exec` node steps.

## See also

- `docs/integrations/local-fs.md` — the read-only tools and the
  shared `FsSandbox`.
- `docs/architecture.md` §2.4 — agent table entry.
- `crates/nagent-agents/src/agents/local_exec.rs` — allowlist, git
  verb rules, redaction and caps, with unit tests.
- `docs/examples/config.toml.example` — commented `[agents.local_exec]`
  block.

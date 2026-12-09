# Per-user dev sandboxes (`[sandboxes]`)

Per-user filesystem **dev sandboxes** (plan 1796759253278, migration
`0025_sandboxes`). Each authenticated user can create named sandboxes
from the **Sandboxes** tab; the on-disk root lives under the
operator-configured `base_dir` as `<base_dir>/<user_id>/<sandbox_id>`.
A sandbox can be attached to a **chat session** (composer pill next to
the model picker, persisted in `chat_sessions.sandbox_id`, sent as
`body.sandbox` — an id only, never a path) or to a **task**
(`tasks.sandbox_id`, shown in the Tasks tab). When a sandbox is
active, the `local_*` tools confine to it and the `root` argument
becomes optional (defaults to the sandbox root).

## Operator configuration

```toml
[sandboxes]
enabled = true
base_dir = "/srv/nagent-sandboxes"     # REQUIRED when enabled (boot fails without it)
max_total_bytes_per_user = 53687091200  # 50 GiB default
# allowed_commands / git_write_verbs default to the dev-large
# profiles below; set to override (operator-only, no per-user subset)
# allowed_commands = ["node", "npm", "cargo", "git", ...]
# git_write_verbs = ["init", "clone", "add", "commit", ...]
# write_enabled / exec_enabled: Option<bool> GLOBAL LOCKS — when set
# they override the per-user preferences entirely
# write_enabled = true
# exec_enabled = true
```

Every field also has an env var with the `SANDBOXES_` prefix:
`SANDBOXES_ENABLED`, `SANDBOXES_BASE_DIR`,
`SANDBOXES_MAX_TOTAL_BYTES`, `SANDBOXES_ALLOWED_COMMANDS` (comma-
separated), `SANDBOXES_GIT_WRITE_VERBS` (comma-separated),
`SANDBOXES_WRITE_ENABLED`, `SANDBOXES_EXEC_ENABLED`. See
`examples/sandboxes.toml`.

Fail-closed: `enabled = true` without `base_dir` is a **boot error**.
When the section is off, the `/api/sandboxes*` routes are unmounted,
`/api/features` reports `sandboxes: false`, and the Sandboxes tab /
composer pill stay hidden.

## Capabilities: global lock vs user preference

Read is always on when the feature is enabled. Write and exec are
gated per user:

1. `[sandboxes].write_enabled` / `exec_enabled` set to `Some(b)` →
   **global lock**: every user gets `b`, per-user preferences are
   ignored.
2. Otherwise `user_preferences.sandbox_write` / `sandbox_exec`
   (Settings → Privacy, `PUT /api/me/preferences`) decide.
3. Otherwise the default is `true`.

The effective booleans are resolved server-side on every request/run
and travel on the per-request `UserContext` — the client never sends
them.

## Tool surface inside a sandbox

The granular `local_*` tools are unchanged in name; `root` becomes
**optional** on all of them when a sandbox is active (defaults to the
sandbox root; an explicit `root` must equal it for `local_exec` and
may be any allowed root for the fs tools):

| Tool | Change in sandbox mode |
| --- | --- |
| `local_list_files(root?, glob?)` | `root` optional |
| `local_read_file(root?, path)` | `root` optional |
| `local_find(root?, pattern, max?)` | new — basename glob, mtime-desc, cap 1000 |
| `local_grep(root?, pattern, glob?, max_matches?)` | new — literal substring in contents, line numbers, caps (no regex in v1) |
| `local_write_file(root?, path, content, overwrite?)` | `root` optional; requires the write capability + per-user quota |
| `local_edit_file(root?, path, old_string, new_string, replace_all?)` | same |
| `local_delete_file(root?, path)` | new — files only, symlinks refused; requires the write capability |
| `local_exec(root?, argv, cwd?)` | `root` optional; confined to the sandbox root ONLY; allowlist = `[sandboxes].allowed_commands`; git verbs = read-only ∪ `git_write_verbs` |

Registration gating: the `local-fs-agent` feature registers the read
tools (plus `local_find` / `local_grep`); `local-write-agent` adds the
write/delete tools; `local-exec-agent` adds `local_exec`. When
`[sandboxes].enabled = true` the `local_*` agents register even with
an empty `[agents.local_fs].allowed_roots` — they then only work
inside an active sandbox. The per-call enabled check runs on the
*extended* sandbox (operator `allowed_roots` ∪ the active sandbox
root, `FsSandbox::extend` in `resolve_root_arg`), so the sandbox path
must NOT be duplicated into `[agents.local_fs].allowed_roots`. The
cargo features must still be compiled in for the write/exec tools.

A server-side ephemeral system block tells the LLM the active sandbox
root and that it may omit `root`:

```
Active dev sandbox root: `<root>`
The `local_*` tools (...) default to this root when `root` is omitted — omit it.
```

It is injected into the outgoing request only — never persisted into
the session history — and the client never sends a path, so the hint
cannot be forged into pointing elsewhere. Enforcement is entirely the
server-resolved `sandbox_id`.

## Exec policy inside a sandbox

- **No shell ever**: one allowlisted argv array per call, executed
  directly (`tokio::process::Command`) — metacharacters are inert
  literals. Chaining = successive tool calls.
- `argv[0]` must be a bare name in `[sandboxes].allowed_commands`
  (default "dev large" profile: `node npm npx yarn pnpm bun deno
  python3 pip3 cargo rustc git make cmake rg grep tail head find ls
  cat wc diff mkdir touch cp mv ln tar unzip file which curl wget`).
- Git verbs: the hardcoded read-only set plus
  `[sandboxes].git_write_verbs` (default `init clone add commit branch
  checkout switch restore mv rm merge rebase reset tag stash` —
  deliberately **not** `push` / `fetch` / `pull` / `remote`, which
  would need a credential story). Denied flags are always refused:
  `-c` / `--config`, `-C`, `--git-dir`, `--work-tree`, `--exec`,
  `--upload-pack`.
- **Clone source rule (anti-exfiltration)**: for `clone` / `fetch` /
  `pull`, the URL operand must be `https://` or `http://` with **empty
  userinfo**. `file://`, absolute paths, `~`, scp-like `user@host:path`
  and `user:pass@host` are refused — the clone *source* is not covered
  by the path sandbox, only the cwd is. `--depth 1` is recommended
  against the quota.
- Child-process **network access is allowed** (npm install, cargo
  fetch, git clone over https, …).
- Child env is scrubbed (`env_clear()` + small allowlist), per-call
  timeout and output caps apply, and argv is rendered through
  `redact_argv` on every card/error (AGENTS.md §6).
- Without an active sandbox, `local_exec` behaves exactly as before
  (`[agents.local_exec]` allowlist, read-only git verbs, operator
  `allowed_roots`).

## Quota

Disk-size quota is **total per user** across all their sandboxes
(`[sandboxes].max_total_bytes_per_user`, default 50 GiB), checked
before every write/edit inside a sandbox (`user_total_bytes` +
incoming bytes must stay under the cap). Deletion is a hard delete
(confined `remove_dir_all` after a UI confirmation; the server
re-canonicalises the stored root and refuses if it no longer sits
under the canonical `base_dir` — a symlink swap is refused). Known
limitation: the cap is enforced at write time, not by a background
watcher — a single network-heavy exec can overshoot between checks.

## Approvals

Unchanged: every `local_*` call still fires the inline approval card
(the session "always allow" override still applies), even inside the
user's own sandbox. When a sandbox is active the card shows
sandbox-relative paths (display only — enforcement stays on absolute
paths).

## Security model

All four `FsSandbox` layers apply to every `local_*` call, with the
active sandbox root unioned into the allowed roots (or the single
root, for `local_exec`):

1. **Root confinement** — `root` must canonicalise to exactly one
   allowed root (component-wise equality).
2. **Lexical validation** — `path` must be relative; `..`, absolute
   paths, control chars, and components starting with `~` or `$` are
   refused before any filesystem access (no tilde/env expansion exists
   anywhere in the pipeline — Rust never expands `~` and exec is
   shell-less — so refusing them makes the guarantee explicit).
3. **Symlink refusal** — every existing component is checked with
   `symlink_metadata`; any symlink is refused even when its target
   would stay inside the root.
4. **Canonical confinement** — the joined path is canonicalised and
   must `starts_with` the canonical root, component-wise.

Writes anchor canonicalisation on the deepest *existing* ancestor and
are atomic temp-file + `rename` in the same directory (never a write
through a symlink). Ownership: every store/route/run operation is
scoped by `user_id`; the chat and task paths resolve the id through
the store, never trusting a client-sent path. Deleted sandbox →
`ON DELETE SET NULL` → the session/task falls back to no sandbox.

**TOCTOU honesty**: canonicalize-then-open has a race window. The
threat model is the chat/task LLM (possibly via prompt injection in
tool output or a cloned repo), not a racing local process — no
principal other than the LLM writes inside a sandbox.

**Why not chroot**: chroot needs `CAP_SYS_CHROOT` (often unavailable),
is not a security boundary (classic `fchdir` escape), and would break
dev toolchains that need `/usr`, `/lib`, `/etc`, `/proc`, `/dev` and
network. The app-level guarantee does not rely on the child staying in
a chroot.

**Exec children are NOT filesystem-confined** (documented limit):
path validation confines the nagent-side tools' file operations, but
a spawned program (e.g. `npm install` with a malicious postinstall
from a cloned repo) runs with the *server user's* privileges.
Mitigations: run the server as a dedicated low-privilege user with a
read-only home; the sandbox quota bounds damage inside `base_dir`.
Follow-up hardening (not v1): apply **Landlock** per exec child
(unprivileged Linux LSM) to restrict filesystem access to the sandbox
subtree, and/or run the whole server in a container
(bubblewrap/nsjail) at the operator level.

## Task attachment

A task can carry `sandbox_id` (Tasks tab dropdown, validated for
ownership on create/update — foreign/unknown → 400). At run time
(`resolve_task_run`, shared by the SSE run handler, the run-now
route and the headless scheduler) the id is resolved with an
ownership check; precedence is **task sandbox > chat-session sandbox
(for slash-command runs in Discussion) > none**. The per-run
`UserContext` gets the same `sandbox_root` / capability / quota
fields, and the run's LLM prompt gets the same ephemeral sandbox
hint. A run whose attached sandbox disappeared fails closed with a
clear error (the FK's `ON DELETE SET NULL` normally detaches first).

# Per-user dev sandboxes (`[sandboxes]`)

Per-user filesystem **dev sandboxes** (plan 1796759253278, the baseline
migration). Each authenticated user can create named sandboxes
from the **Sandboxes** tab; the on-disk root lives under the
operator-configured `base_dir` as `<base_dir>/<user_id>/<sandbox_id>`.
API responses never carry that absolute path: the `root` field of the
sandbox JSON is relative to `base_dir` (`<user_id>/<sandbox_id>`), and
project-map responses relativize their `root` the same way.
A sandbox can be attached to a **chat session** (the sandbox icon
dropdown in the chat header, persisted in `chat_sessions.sandbox_id`,
sent as `body.sandbox` — an id only, never a path) or to a **task**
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
# verify_command: H7 self-check hook (consolidated plan §2.1 / P0-2).
# When set, after a round that actually wrote inside the sandbox the
# tool loop runs this command — through `local_exec`, so allowlist-
# gated, sandbox-confined, env-scrubbed and output-capped, never a bare
# shell — at most once per turn, and feeds the result back as a bounded
# observation so the model can self-correct. The command is
# whitespace-split into argv (no shell); `argv[0]` must be in
# `allowed_commands` or the run is skipped. Off by default.
# verify_command = "cargo test"

# [sandboxes.git] — GitHub clone from the Sandboxes tab (below):
# [sandboxes.git]
# clone_hosts = ["github.com"]   # hosts the clone may fetch from
# clone_timeout_ms = 120000      # per-clone timeout (git child killed on expiry)
# max_clone_output_bytes = 65536 # cap on captured stdout/stderr per stream
```

Every field also has an env var with the `SANDBOXES_` prefix:
`SANDBOXES_ENABLED`, `SANDBOXES_BASE_DIR`,
`SANDBOXES_MAX_TOTAL_BYTES`, `SANDBOXES_ALLOWED_COMMANDS` (comma-
separated), `SANDBOXES_GIT_WRITE_VERBS` (comma-separated),
`SANDBOXES_WRITE_ENABLED`, `SANDBOXES_EXEC_ENABLED`,
`SANDBOXES_VERIFY_COMMAND`, and for
`[sandboxes.git]`: `SANDBOXES_GIT_CLONE_HOSTS` (comma-separated),
`SANDBOXES_GIT_CLONE_TIMEOUT_MS`, `SANDBOXES_GIT_MAX_CLONE_OUTPUT_BYTES`.
See `examples/sandboxes.toml`.

Fail-closed: `enabled = true` without `base_dir` is a **boot error**.
When the section is off, the `/api/sandboxes*` routes are unmounted,
`/api/features` reports `sandboxes: false`, and the Sandboxes tab /
chat header sandbox + worktree icons stay hidden.

**Default sandbox at account creation** (plan 1797854580000): when
the feature is on, every newly created user gets a sandbox named
`default` (`<base_dir>/<user_id>/<sandbox_id>`). All account-creation
paths (HTTP password registration, first-admin bootstrap,
`auth create-admin` CLI) go through the single choke point
`auth::accounts::create_local_account`, which calls
`sandboxes::provision_default_sandbox` (via
`sandboxes::state_from_config` for the non-HTTP entry points) after
inserting the user row and recording the auth event. Provisioning is
idempotent and never fails the user creation (a failure is logged
and skipped), so the sandbox pickers in the task form and the run
drawer always have an entry; both preselect the first sandbox.
Users created before this change are not backfilled — they create
their first sandbox from the Sandboxes tab.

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
sandbox root; an explicit `root` is a RELATIVE path resolved against the
sandbox root — for example `worktrees/<id>` names the session worktree —
and absolute paths are refused):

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
| `local_git_worktree(action, dest?, base?)` | new (plan 1797899000000 W1 phase 2) — the chat-session worktree lifecycle (`create` / `list` / `remove`); the session id is resolved server-side, argv is built server-side from validated inputs only, never a raw git escape hatch |

Registration gating: the `local-fs-agent` feature registers the read
tools (plus `local_find` / `local_grep`); `local-write-agent` adds the
write/delete tools **and `local_git_worktree`**; `local-exec-agent` adds
`local_exec`. When
`[sandboxes].enabled = true` the `local_*` agents register even with
an empty `[agents.local_fs].allowed_roots` — they then only work
inside an active sandbox. The per-call enabled check runs on the
*extended* sandbox (operator `allowed_roots` ∪ the active sandbox
root, `FsSandbox::extend` in `resolve_root_arg`), so the sandbox path
must NOT be duplicated into `[agents.local_fs].allowed_roots`. The
cargo features must still be compiled in for the write/exec tools.

A server-side ephemeral system block tells the LLM a sandbox is
active and that it may omit `root`. The absolute root is never
named — server-side paths must not reach the model (UI hygiene) —
and the block states the relative-path contract:

```
Active dev sandbox:
The `local_*` tools (`<registered local_* names>`) default to the active sandbox root when `root` is omitted — omit it, and pass `root`/`path` as paths RELATIVE to that root (absolute paths are refused).
If one is not in this request's `tools` array, call `search_tools` to load its schema for the next round — never emit a call for an undeclared tool.
```

The enumerated names are filtered on the live agent registry (only
`local_*` tools actually compiled in are listed), and the read-only
set (`local_list_files` / `local_read_file` / `local_find` /
`local_grep`) is pinned into every round's `tools=[]` while a sandbox
is active, so every name the hint can produce is declared in the
request — the serving layer rejects tool calls for names absent from
`tools=[]` and returns them as plain text.

Tool-call frames emitted to the browser carry a **display copy** of
the arguments: the absolute sandbox root is rewritten to the
`<sandbox>` marker (`mask_sandbox_root_for_display` in
`llm/tool_loop.rs`), so server-side layout never reaches the UI or the
client's local history (which feeds replay). The executed call keeps
the real arguments — an approval card shows the masked copy while the
server dispatches the original pending args. Free-form fields
(`command`, `content`) are masked only for this known prefix;
arbitrary absolute paths inside them remain an accepted limit, as do
tool *result* payloads.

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
  python3 pip3 go gofmt gopls golangci-lint staticcheck golint cargo
  rustc git make cmake rg grep sed tail head find ls cat wc diff mkdir
  touch cp mv ln tar unzip file which curl wget`).
- Git verbs: the hardcoded read-only set (which includes `fetch` and
  `pull`) plus `[sandboxes].git_write_verbs` (default `init clone add
  commit branch checkout switch restore mv rm merge rebase reset tag
  stash` — deliberately **not** `push` / `remote`, which stay refused
  even when granted). Denied flags are always refused:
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

## Cloning GitHub repos from the Sandboxes tab (plan 1796827409303)

The Sandboxes tab can clone a GitHub repo into a sandbox **without an
LLM turn**: a "Repos" button per sandbox opens a panel with a clone
form (repo, GitHub account, branch, local dir, depth) and the list of
already-cloned repos (branch / head / remote / size / diff / pull /
delete).

Routes (auth + CSRF + ownership-checked sandbox id; clone, pull and
delete additionally require the effective **write** capability):

- `POST /api/sandboxes/:id/clone` — body `{repo, account?, branch?,
  depth?, dest?}`. Synchronous in v1, bounded by
  `[sandboxes.git].clone_timeout_ms` (default 120 s). Success →
  `{ok, dest, remote, branch, commit, size_bytes, …}`; git failure →
  502 with the (token-scrubbed) stderr tail.
- `GET /api/sandboxes/:id/repos` — `{data: [{dest, remote, branch,
  commit, size_bytes}]}` for every git repo under `<root>/git/`.
  `commit` is the short HEAD sha, rendered as the **Head** column.
- `POST /api/sandboxes/:id/repos/:dest/pull` — body `{branch?,
  account?}`. Resets the repo to a clean state of its remote branch:
  `fetch --prune` → `checkout --force <branch>` (created from
  `refs/remotes/origin/<branch>` when absent) → `reset --hard` →
  `clean -fd`. **Destructive**: local modifications, staged work and
  untracked files are discarded, so the UI asks for confirmation
  first. `branch` defaults to the current branch (400 on a detached
  HEAD). The origin must be a credential-free `http(s)` URL — same
  rule as `local_exec`. Returns `{branch, before, after, duration_ms,
  steps[{argv, exit_code, stdout, stderr, timed_out, ok}]}` with both
  streams token-scrubbed; a failing step is reported in `steps`, not
  as an error, so the UI can show what git said. In the tab the Pull
  button itself carries the feedback: a spinner while the request
  runs, then green with the new short HEAD (`✓ a24cad4`, tooltip
  `before → after`), or red `Failed` with the git stderr tail in the
  tooltip plus the status line.
- `DELETE /api/sandboxes/:id/repos/:dest` — hard delete of one cloned
  repo (confined under `<root>/git/`, symlink refused), 204.
- `GET /api/sandboxes/:id/repos/:dest/ci?sha=&refresh=` — CI summary
  of one cloned repo (`{repo, sha, conclusion, detail, url, jobs[]}`
  with capped, token-scrubbed `log_excerpt` per failed job). Pure
  pass-through to the GitHub API at request time using the caller's
  saved GitHub account — **no CI state is stored server-side** (the
  only cache is the existing SHA-keyed GitHub response cache, which is
  immutable per head SHA). `sha` defaults to the repo HEAD. 400 when
  no GitHub account is configured (plan 1797854580000 phase 4).

## Per-run worktrees (`runs/`) and CI (plan 1797854580000 phases 3-4)

A blueprint run whose sandbox holds git clones executes in a per-run
worktree `<sandbox_root>/runs/<run_id>` on a local branch
`nagent/run-<run_id>` (recorded in `blueprint_runs.worktree`,
the baseline migration; the run JSON exposes `worktree` + `isolated`). The
run diff endpoint reads the diff inside that worktree. Worktree
add/remove are server-side **local** git calls only (scrubbed hermetic
env, no remote verb, no credential, AGENTS.md §6), every path is
canonicalised and required to stay under the canonical sandbox root,
and the branch is never pushed (product invariant).

- `GET /api/sandboxes/:id/worktrees` —
  `{data: [{run_id, path, branch, head, size_bytes, dirty}], count}`
  across all clones of the sandbox (`runs/<run_id>` entries only;
  `size_bytes` is a capped walk, `null` when the entry cap is hit).
  List capped at 100 entries.
- `DELETE /api/sandboxes/:id/worktrees/:run_id` — `git worktree
  remove --force` + `git worktree prune` for that run's worktree, then
  clears the run row's `worktree` field (so run deletion/pruning cannot
  double-remove). Requires the effective **write** capability, CSRF,
  404 when the worktree does not exist. Worktrees are also removed on
  run delete and by `prune_runs`.

Semantics:

- The clone lands in **`<sandbox_root>/git/<dest>`**; `dest` is a
  single directory name chosen in the form (default = repo name), and
  the target must not exist or be an empty directory.
- `repo` accepts `owner/name` or an `https://` URL. The clone URL is
  **rebuilt server-side** as `https://<host>/<owner>/<repo>.git` with
  `host` in `[sandboxes.git].clone_hosts` (default `["github.com"]`);
  userinfo, `file:`, ssh/scp-like and non-allowlisted hosts are
  refused (anti-exfiltration, same rule as `local_exec`).
- `account` resolves like the chat tools: explicit name →
  `github.default_account` → `"default"` (`personal_access_token`).
  The token is read server-side from the vault and **never** appears
  in argv, env values, logs, audit rows, errors or the UI (AGENTS.md
  §6): it is written to a `0600` file in a fresh `0700` temp dir
  outside the sandbox and handed to git via `GIT_ASKPASS` (the script
  holds only the file path), with `HOME` pointed at the temp dir,
  `GIT_CONFIG_NOSYSTEM=1` and `GIT_TERMINAL_PROMPT=0` so no gitconfig
  or credential helper can persist it. The temp dir is removed on
  every exit path, and clone output is additionally scrubbed of the
  token before it reaches the response.
- Before cloning, the repo is probed with the resolved token
  (`GET /repos/{owner}/{repo}` through the shared `GithubClient`, so
  the `[agents.github].allowlist` + egress SSRF pre-flight apply) —
  this verifies access (private repos included) and yields the
  default branch when `branch` is omitted.
- `git clone` runs as a direct argv spawn (no shell), cwd =
  `<root>/git`, scrubbed child env, `--depth` (UI default 1),
  per-call timeout and output caps (`[sandboxes.git].max_clone_output_bytes`).
- Quota: pre-check before the clone and post-check after; if the
  user's total across all sandboxes passes
  `[sandboxes].max_total_bytes_per_user`, the cloned directory is
  removed and the request fails with 409.
- Audit rows: `sandbox_clone_ok` / `sandbox_clone_failed` /
  `sandbox_repo_delete_ok` — kind only, never a token.

## Chat-session worktrees (`worktrees/`, plan 1797899000000 W1)

A chat session with an attached sandbox can own a dedicated git
worktree `<sandbox_root>/worktrees/<session_id>` on the local branch
`nagent/chat-<session_id>`, created from one clone under
`<root>/git/<dest>`. The binding lives in `chat_sessions.worktree`
(the baseline migration, JSON `{"dest": …, "name": …}`) and is exposed on
the session list (`GET /v1/chat/sessions` → `worktree` field). The
LLM creates / lists / removes it through the `local_git_worktree`
tool (or the user through the Sandboxes tab); the `local_*` file
tools work inside it like any directory (it sits under the sandbox
root). One worktree per session in v1 — the session picks one `dest`
at create time and keeps it (re-create after removal; a stale branch
left behind by a removal is deleted so re-creation starts clean).

- `POST /api/sandboxes/:id/chat-worktrees` — body
  `{session_id, dest, base?}`. The session must belong to the caller
  and be attached to sandbox `:id` (a foreign or mismatched pair is
  an indistinguishable 404); `dest` resolves through the same
  confinement as the diff endpoint; a session that already has a
  worktree is a 409. CSRF on the mutation; audit
  `sandbox_chat_worktree_ok` / `_failed` (kind only).
- `GET /api/sandboxes/:id/chat-worktrees` —
  `{data: [{session_id, title, dest, path, branch, head, size_bytes,
  dirty}], count}` across all clones of the sandbox (`worktrees/`
  entries only; list capped at 100).
- `DELETE /api/sandboxes/:id/chat-worktrees/:session_id` —
  `git worktree remove --force` + `prune`, CSRF, and the
  `chat_sessions.worktree` row cleared so a later create can re-use
  the session. Removing a chat session also removes its worktree
  (best-effort cascade in the session delete handler).
- `GET /api/sandboxes/:id/chat-worktrees/:session_id/diff` —
  read-only diff of the worktree (committed + uncommitted) against
  the commit it was created at: the stored creation sha when the
  binding row carries it, else the merge-base with the clone HEAD
  (same rule as the per-run worktree diff). JSON hunks or
  `application/x-patch` download.
- `POST /api/sandboxes/:id/chat-worktrees/:session_id/sync` — fetch
  the clone's origin and rebase the worktree's branch onto the fresh
  upstream (the remote branch of the clone's current branch when the
  fetch yields one, else the clone HEAD). CSRF + write capability.
  A worktree with uncommitted tracked changes is refused with an
  actionable message; on a rebase conflict the stopped state is
  **kept** and the conflicted files are reported, so the chat session
  resolves it (`rebase` is in `git_write_verbs`, the agent can
  `git rebase --continue` / `--abort` through `local_exec`). Audit
  `sandbox_chat_worktree_sync_ok` / `_failed`.
- `GET /api/sandboxes/:id/chat-worktrees/:session_id/checkpoints` +
  `POST …/checkpoints/restore` — the per-turn checkpoint commits
  (plan 1797985400000 H3). The tool loop commits the worktree with a
  `nagent-checkpoint: round N` message (identity `nagent
  <nagent@localhost>`, never the user's) before each round that
  dispatches a write tool (`local_write_file` / `local_edit_file` /
  `local_delete_file`); a clean worktree yields no empty commit.
  Restore is a destructive `git reset --hard <sha>` (CSRF + write
  capability, UI confirms first); the sha must be reachable from the
  worktree HEAD. Audit `sandbox_chat_worktree_restore_ok`.
- `POST /api/sandboxes/:id/chat-worktrees/:session_id/publish` +
  `POST …/publish/resume` — the deterministic publish pipeline (plan
  1798000000003), driven from the diff drawer's **Publish…** button.
  See below.

### Publish pipeline (plan 1798000000003)

`POST …/publish` runs a fixed step sequence — no LLM in the loop:

1. **Squash** — everything the session changed since the merge-base
   with the fresh upstream tip collapses into ONE commit authored by
   the caller (message from the dialog). The pre-squash HEAD is kept
   reachable under `refs/nagent/pre-publish/<session_id>` (restore
   point). The squash target is the merge-base, not the stored
   creation commit, so re-running a publish stays idempotent.
2. **Rebase** — the squashed commit is rebased onto
   `refs/remotes/origin/<default_branch>` (default branch resolved
   through the GitHub API, else `origin/HEAD`). On a conflict the
   stopped state is **kept** and the route answers
   `status = "conflict"` with the file list: the chat session
   resolves it (`git rebase --continue` / `--abort` through
   `local_exec`), then `POST …/publish/resume` continues — it
   finishes a resolved rebase (`--continue` with `core.editor=true`),
   or verifies the chat already finished it (clean tree + HEAD
   containing the upstream tip; an aborted rebase is never pushed).
3. **Push** — `git push -u origin <branch>` (optional rename first),
   only on this explicit user action, with the caller's vault token
   riding the clone askpass posture (`GIT_ASKPASS` in a 0700 temp
   dir, scrubbed env and streams). The chat agent itself never
   pushes. The origin must parse through the clone host allow-list
   (`[sandboxes.git].clone_hosts`, https, no embedded credentials) —
   that allow-list is what keeps the vault token away from arbitrary
   hosts; anything else fails closed **before** the first mutation
   with the manual-push guidance.
4. **PR** — `POST /repos/{owner}/{repo}/pulls` with `draft: true`
   hardcoded (the §9.3 ceiling: a human reviews and merges), base =
   the upstream default branch. The dialog shows the PR link.

Every step is audited (`sandbox_chat_worktree_publish_ok` /
`_conflict` / `_failed`, `…_resume_ok` / `_conflict` / `_failed`),
CSRF-checked and write-capability-gated like the sync route. The
local phase (squash + rebase) is unit-tested with real git fixtures
in `sandboxes::publish`; the route guards are covered by
`tests/sandboxes_publish_e2e.rs`.

## Project rules injection (plan 1797985400000 H5)

When a chat request carries an attached sandbox, each clone's
`AGENTS.md` is read (capped at 16 KiB per file, truncated with a
marker above the cap) and injected as its own ephemeral system block,
fenced `<untrusted_input source="project rules (AGENTS.md) of repo
…">` per AGENTS.md §6, with a lead sentence telling the model the user
overrides win. Operator decision 2026-12-14: **`AGENTS.md` only** —
`CLAUDE.md` and `.kilo/rules` are not read (this project is not Kilo
Code and the Claude convention is out of scope). Per-sandbox opt-out:
`sandboxes.rules_opt_out` (the baseline migration, INTEGER 0/1), toggled by
`PATCH /api/sandboxes/:id {rules_opt_out}` and the Sandboxes tab
checkbox. Clones without the file contribute nothing; the block is
never persisted.

The tool (`local_git_worktree`, `local-write-agent` feature) takes
`{action: create|list|remove, dest?, base?}` — the session id is
resolved server-side from the request context (never client-sent),
argv is built server-side from validated inputs only, and every call
surfaces the inline approval card like the other `local_*` tools.
When the session has a worktree, the ephemeral sandbox hint gains one
sentence announcing it (never persisted).

Invariants: worktree add/remove stay **local git verbs only** through
the `git_wt`-shaped scrubbed spawns; no `worktree` verb is added to
`[sandboxes].git_write_verbs` (the tool is the only way chat
worktrees come into existence, so policy stays auditable in one
place); the branch is never pushed; paths are canonicalised and
required under the canonical sandbox root; foreign
sandbox/session → indistinguishable 404.

## Reviewing diffs (plan 1797854580000 phase 1)

Each cloned repo has a read-only diff endpoint, used by the Sandboxes
tab's per-repo "Diff" button and by the run drawer's Diff section:

- `GET /api/sandboxes/:id/repos/:dest/diff?base=<ref>&format=json|patch`
  (auth, ownership-checked sandbox id, repo path confined under
  `<root>/git/`; cross-user → 404).

`format=json` (default) returns `{repo, base, files: [{path, old_path?,
status, added, deleted, hunks: [{header, lines: [{prefix, text}]}]}],
stats: {files, added, deleted}, truncated}` — `git diff --no-color
--no-ext-diff <base> --` (working tree vs base, so committed and
uncommitted changes both show; `added`/`deleted` come from
`--numstat`). `base` must resolve to a commit (`rev-parse --verify`);
it defaults to the clone-time commit recorded by `GET …/repos`, else
`HEAD`. `format=patch` returns the raw patch as an
`application/x-patch` attachment. Caps: 200 files, 50 hunks per file,
256 KiB JSON / 1 MiB patch — over cap the response is truncated with
`truncated: true`, never an error. Git runs with read-only verbs only
and a scrubbed env (`PATH`/`HOME`), never a remote verb and never a
credential in argv/env/logs (AGENTS.md §6). The UI HTML-escapes every
line; the JSON API returns raw text.

## Worktree explorer (plan 1797927782729)

Each cloned repo and chat-session worktree exposes a VS Code-like file
explorer: lazy-loaded tree, per-file diff badges (`+X -Y`), git status
indicators, file content viewer with syntax highlighting + diff gutter.

Routes (all read-only, auth + ownership-checked; cross-user → 404):

- `GET /api/sandboxes/:id/repos/:dest/tree?path=<rel>` — one directory
  level. `{path, entries: [{name, path, kind, size_bytes?}], truncated}`.
  Dirs first, then files, each alphabetical. `.git` + binary skipped.
  Cap: 1000 entries/level.
- `GET /api/sandboxes/:id/repos/:dest/file?path=<rel>` — one text file.
  `{path, content, truncated, total_lines, size_bytes}`. Binary refused.
  Cap: 256 KiB / 10 000 lines.
- `GET /api/sandboxes/:id/repos/:dest/status` — `git status --porcelain=v1`
  parsed. `{data: [{path, status}]}` (2-char XY code).
- `GET /api/sandboxes/:id/repos/:dest/numstat?base=<ref>` — lightweight
  diff stats without hunks, same base resolution as the diff endpoint
  above. `{files: [{path, added, deleted, status}], stats, truncated}`.

Same four endpoints for chat worktrees under
`/api/sandboxes/:id/chat-worktrees/:session_id/{tree,file,status,numstat}`
(their numstat base defaults to the binding's creation commit, else the
merge-base with the clone HEAD — the same rule as the worktree diff).

Confinement: same as `local_*` tools — lexical validation, symlink
refusal, canonical confinement. Git: read-only verbs only, scrubbed env,
no credential (AGENTS.md §6).

Frontend: `static/sandbox-explorer.js` (reusable), integrated in
Sandboxes tab (modal drawer) + chat view (side panel `#chat-explorer`,
left of the chat column). The tree is a real tree — directories expand
inline (lazy-fetch per level, VS Code-style, no back navigation). The
chat side panel mirrors the current chat: it shows the session's
worktree when one is attached and closes when the session has none; it
re-syncs on chat switch, on worktree tool activity and on the Sandboxes
tab's worktree notifications. Its header carries a discreet Diff button
(opening the worktree diff drawer) visible only while the session has
a worktree. Files open in a dedicated column
(`#chat-file`) between the tree and the chat — the chat column is
pushed right while it animates open — and the discussion view is
viewport-height, so messages and the side columns scroll internally
instead of stretching with the page. Neither surface has a manual
refresh button and neither polls: the chat panel re-pulls only on real
activity — tool writes (`nagent:tool-done`, debounced), round end
(`chat-stream-state`), return to the chat view, worktree changes and
chat switches — so an idle chat costs nothing.

## Project maps per clone (plan 1797854520000 phase 2, H2)

Each clone (or any subdir) of a sandbox gets a **detected project
map**: ecosystem + suggested build/test/lint/fmt/check commands,
derived from its root manifests (`Cargo.toml`, `package.json`,
`go.mod`, `pyproject.toml`/`requirements.txt`, `Makefile` fallback;
Rust monorepos also list their `workspace.members`). Maps are cached
in the `project_maps` table (the baseline migration), keyed by
`(user_id, canonical project root)`, invalidated when a manifest's
SHA-256 changes or after a 24 h TTL, and swept when the sandbox is
deleted.

- `GET /api/sandboxes/:id/project-map?repo=<dest>` — the map of one
  clone; `dest` must be one of `GET …/repos`. `?path=<rel>` targets a
  non-git subdir instead (containment-checked, `..` refused). Returns
  `{map: {root, repo, ecosystem, manifests, commands, …}, cached}` —
  `cached: true` when served from the table, `false` on compute.
- `GET /api/sandboxes/:id/project-maps` — `{data: [map…], count}` for
  every clone in the sandbox, capped at 25 entries.

Suggestions never widen the exec gate: each command carries
`not_allowed: true` when its `argv[0]` is not in
`[sandboxes].allowed_commands`, and `local_exec` still refuses it.
For blueprint runs with an attached sandbox, the compact maps of all
clones (capped at 10) are injected as an ephemeral
`<repo_project_maps>` system block in the run's LLM prompt, so the
model picks the right `cwd` without an extra call. All routes are
read-only, auth + ownership-checked; cross-user → 404.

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

1. **Root confinement** — `root` is a RELATIVE path resolved against the
   active sandbox root (or the allowed roots without a sandbox); absolute
   paths are refused, and the canonicalised result must stay inside the
   allowed roots (component-wise `starts_with`).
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

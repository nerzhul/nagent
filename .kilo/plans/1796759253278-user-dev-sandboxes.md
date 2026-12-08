# Plan — per-user filesystem dev sandboxes with an optional per-chat-session selector

Status: draft for implementation, written 2026-12-08 against HEAD
`fca2513`. Amended 2026-12-08 (operator): git **write** verbs locked for
sandboxes via a dedicated knob; sandboxes attachable to **tasks**;
agent surface rationalization (§3.7); path-traversal defense write-up
(§3.8 — why not chroot).
Motivation (operator, 2026-12-08): today the only filesystem
"sandbox" is the operator-level `[agents.local_fs].allowed_roots`
allowlist — the LLM may read (and, with opt-in features, write/exec)
under those fixed roots, but there is no per-user sandbox. The operator
wants each user to be able to create a dev sandbox from a new
"Sandboxes" tab, and the chat to be able to use one sandbox at a time,
chosen optionally through a selector next to the model picker in the
composer.

All decisions in §1 were locked with the operator in a Q&A on
2026-12-08. Related: `docs/integrations/local-fs.md`,
`docs/integrations/local-exec.md`, plan 1795894436141 residual §2
(`local_fs` tools + `FsSandbox`), plan 1796022909851 gap G1
(`local_exec`).

## 1. Locked decisions

| Topic | Decision |
| --- | --- |
| Location on disk | Operator-configured `[sandboxes].base_dir`; layout `<base_dir>/<user_id>/<sandbox_id>`; fail-closed when missing |
| Capabilities | Read always on when the feature is enabled. Write/exec gated by knobs `write_enabled` / `exec_enabled`: `Option<bool>` in `[sandboxes]` — when the operator sets them, they **lock everything** (no user override); when unset, per-user booleans `sandbox_write` / `sandbox_exec` in `user_preferences` (Settings UI) apply; when both unset, default `true` |
| Exec commands | "Dev large" profile by default (node, npm, npx, python3, pip, cargo, rustc, git, make, rg, tail, …), overridable via `[sandboxes].allowed_commands`; operator-only, no per-user subset in v1 |
| Git verbs in sandbox | Read-only verbs always allowed. **Write verbs** additionally allowed via `[sandboxes].git_write_verbs` (default: `init`, `clone`, `add`, `commit`, `branch`, `checkout`, `switch`, `restore`, `mv`, `rm`, `merge`, `rebase`, `reset`, `tag`, `stash` — deliberately **not** `push` / `fetch` / `pull` / `remote`). Denied flags unchanged (`-c`, `-C`, `--git-dir`, `--work-tree`, `--exec`, `--upload-pack`). `clone` URL argument must be `https`/`http` with empty userinfo — `file://`, local paths, ssh and `user:pass@host` are refused (the clone *source* is not covered by `FsSandbox`, only the cwd is). `--depth 1` recommended for the quota |
| No shell tool | Exec = one allowlisted argv array per call, **no interpreter ever**; chaining = successive tool calls in the same turn (the tool loop already supports several calls per round) |
| Child-process network | Allowed (npm install, cargo fetch, git clone over https, …) |
| Selector scope | Per **chat session**, persisted server-side on the session row, sent on every turn |
| Task attachment | A **task** can attach a sandbox (`tasks.sandbox_id`): resolved at run time with an ownership check. Precedence: **task sandbox > chat-session sandbox > none**. Applies to chat slash-command runs and scheduler headless runs |
| Sandboxes tab v1 | CRUD only (create / list / rename / delete). No file explorer, no HTTP preview |
| Tool approval | Unchanged: every `local_*` call still fires the inline approval card (session "always allow" still possible); when a sandbox is active the card shows sandbox-relative paths |
| Quota / deletion | Disk-size quota **total per user** (default 50 GiB, configurable); **hard delete** (confined `remove_dir_all` after confirmation). No per-user sandbox count limit |
| Tool surface (§3.7) | Keep the granular `local_*` tools — no merge, no rename. `root` becomes **optional** on all of them when a sandbox is active (defaults to the sandbox root; still required otherwise). New tools: `local_find` (basename glob, mtime desc, own cap), `local_grep` (literal substring in contents, glob filter, line numbers, caps), `local_delete_file` (files only, symlink refused) |

## 2. Current state (measured)

- **Sandbox = operator allowlist only.** `FsSandbox`
  (`crates/nagent-agents/src/agents/local_fs/sandbox.rs`) canonicalises
  the `root` argument and requires exact equality with one of
  `[agents.local_fs].allowed_roots` (canonicalised at construction).
  Layered guards: lexical relative-path validation, symlink-component
  refusal (`follow_symlinks = false` default), canonical confinement
  (`starts_with`, component-wise), write targets anchored on the
  deepest existing ancestor. Empty roots = feature disabled.
- **Tools.** `local_list_files` / `local_read_file` ship with
  `local-fs-agent`; `local_write_file` / `local_edit_file` behind
  `local-write-agent` (default OFF); `local_exec` behind
  `local-exec-agent` (default OFF) with a restricted command list
  (cargo, make, git read-only verbs, rg, tail), scrubbed child env and
  per-call timeout. Git verbs are a hardcoded const
  `GIT_READONLY_VERBS` (`agents/local_exec.rs:69-84`) validated by
  `validate_git_args` (local_exec.rs:196-233); `GIT_DENIED_FLAGS`
  (local_exec.rs:86-93) are always refused. Config structs in
  `crates/nagent-agents/src/agents/config_doc.rs`; TOML side in
  `crates/nagent-server/src/config_file.rs:459,533-564`.
  `local_list_files` applies its glob **during** the walk and the
  `max_files` cap counts matches, not walked entries (list_files.rs:142,
  172, 206) — so `glob: "**/Foo.rs"` already works as a find-by-name;
  `.git` is skipped wholesale and depth is capped at 16.
  `local_write_file` already creates missing parent directories
  (write_file.rs:197-198).
- **Chat request path.** `POST /v1/chat/completions`
  (`crates/nagent-server/src/llm/proxy.rs`): the body is parsed as a
  `serde_json::Value` (proxy.rs:170), mutated by `inject_*_block` /
  `strip_*_if_disabled` helpers (proxy.rs:212-371), then forwarded.
  `X-Chat-Session-Id` is parsed from headers (proxy.rs:131); `user_id`
  comes from the auth extension (proxy.rs:450) and both are threaded
  into `run_tool_loop`, which builds one `UserContext` per tool round
  (`crates/nagent-agents/src/agents.rs`). This is the injection point
  for an "active sandbox".
- **Task run path.** `tasks` / `blueprints` / `blueprint_runs` tables
  (migration `0020`, `tasks.params` from `0021`); runs are resolved by
  `resolve_task_run` (`scheduler/mod.rs`, `blueprints/routes.rs`,
  `scheduler/supervisor.rs` for headless runs) and each run builds a
  per-run `UserContext` in `blueprints/runtime.rs:737 user_ctx()` —
  the same injection point as the chat path, for task-attached
  sandboxes.
- **Frontend.** Tabs are declared in `static/mode.js` (`VALID_MODES`,
  `PAIRS`) with buttons + views in `static/index.html`; visibility can
  be feature-gated (`setStoriesEnabled` / `setPrsEnabled` pattern, or
  `/api/features` subscription as for the attach button). The composer
  (`#chat-form`, index.html:667) already hosts pill widgets next to each
  other: `#chat-model-wrap` (index.html:702, Vue `ModelCombo` in
  `chat-model-combo.js`) and `#chat-location-pill`. Request body is
  built in `static/chat/stream.js:121-173` (`body.model = …`) and
  POSTed at stream.js:186.
- **DB.** Migrations are up/down SQL pairs in
  `crates/nagent-db/src/migrations/` (latest `0024_webhooks`); ids are
  TEXT (uuid strings), FKs use `REFERENCES … ON DELETE CASCADE`.
  `chat_sessions` is created in `0004_chat_sessions.up.sql`;
  per-user preference columns were added by `0007` / `0008` / `0009`.

## 3. Proposal

### 3.1 Operator config `[sandboxes]` + feature flag

New `TomlSandboxesConfig` in `config_file.rs` (mirrors
`TomlLocalFsConfig`):

- `enabled: bool` (default `false`)
- `base_dir: PathBuf` — **required** when `enabled = true`; boot fails
  otherwise (fail-closed, same posture as `[voice.external]`)
- `max_total_bytes_per_user: u64` (default 50 GiB; env
  `SANDBOXES_MAX_TOTAL_BYTES`)
- `allowed_commands: Vec<String>` (default = dev-large profile; env
  `SANDBOXES_ALLOWED_COMMANDS`, comma-separated)
- `git_write_verbs: Vec<String>` (default list per §1; env
  `SANDBOXES_GIT_WRITE_VERBS`, comma-separated) — only consulted when a
  sandbox is active
- `write_enabled: Option<bool>`, `exec_enabled: Option<bool>` (env
  `SANDBOXES_WRITE_ENABLED` / `SANDBOXES_EXEC_ENABLED`; `Some` = global
  lock, `None` = user preference decides)
- env prefix `SANDBOXES_*` for every field, like `LOCAL_FS_*`

`GET /api/features` gains a `sandboxes: bool` flag (plus, optionally,
the effective capability booleans) so the frontend can show/hide the
tab and the composer pill. `examples/sandboxes.toml` documents the
section.

### 3.2 Migration `0025_sandboxes` (up + down)

- `CREATE TABLE sandboxes (id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE, name TEXT NOT NULL, root TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(user_id, name))`
- `ALTER TABLE chat_sessions ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL`
- `ALTER TABLE tasks ADD COLUMN sandbox_id TEXT NULL REFERENCES sandboxes(id) ON DELETE SET NULL`
- `ALTER TABLE user_preferences ADD COLUMN sandbox_write BOOLEAN NULL, ADD COLUMN sandbox_exec BOOLEAN NULL`

### 3.3 Sandbox service + HTTP routes (new module `crates/nagent-server/src/sandboxes/`)

`SandboxStore` over `nagent-db`:

- `create(user_id, name)` — validate name (charset/length, unique per
  user), `mkdir <base>/<user_id>/<id>`, canonicalise, assert
  `starts_with(canonical base_dir)`, insert row. Returns the row
  (including `root`).
- `list(user_id)` / `get(user_id, id)` — always scoped by `user_id`;
  the detail includes a size walk (depth-capped) for the UI.
- `rename(user_id, id, name)` — name rules as create.
- `delete(user_id, id)` — re-canonicalise the stored root, assert still
  under canonical `base_dir` (refuses if the directory was replaced by
  a symlink in the meantime), then `remove_dir_all`, then delete the
  row. Confirmation is a UI concern (`window.nagentConfirm`).
- `user_total_bytes(user_id)` — sum of depth-capped size walks over all
  the user's sandbox roots; used as the quota check before writes.
- `resolve_for_chat(user_id, sandbox_id)` — ownership-checked lookup
  returning the canonical root; used by the LLM proxy **and** by the
  task-run path.

Routes (`mount_sandboxes`, merged in `http/mod.rs` under the protected
subtree, `RequireAuth`, per-IP rate limit inherited):

- `GET /api/sandboxes` — list (id, name, root, size, created_at)
- `POST /api/sandboxes {name}` — create
- `PATCH /api/sandboxes/:id {name?}` — rename
- `DELETE /api/sandboxes/:id` — hard delete
- `PATCH /v1/chat/session/:sid {sandbox: <id|null>}` — persist the
  per-session selection; validates ownership (foreign/unknown id →
  400); `GET` on the session already returns the row, extended with
  `sandbox_id`.
- The existing task CRUD (`/api/tasks*`) accepts `sandbox_id` on
  create/update — validated for ownership (foreign/unknown → 400).

Audit rows `sandbox_{create,update,delete}_ok|err` on the existing
audit table — ids and names only, never file contents (AGENTS.md §6).

### 3.4 Chat + task wiring — the core

1. **Frontend (chat)**: the composer pill sends only the sandbox **id**.
   `stream.js` adds `body.sandbox = <id>` (omitted when "no sandbox")
   next to `body.model`. The pill's options come from
   `GET /api/sandboxes`; the current value is loaded from the session
   (`sandbox_id`) on session switch and saved via the `PATCH` endpoint.
2. **Proxy** (`llm/proxy.rs`): read `forward_body["sandbox"]`
   (manual extraction on the `Value`), then **remove the key** before
   forwarding upstream (same pattern as the `strip_*_if_disabled`
   helpers at proxy.rs:345-371). Resolve via
   `SandboxStore::resolve_for_chat(user_id, id)`; unknown or foreign
   id → HTTP 400 with a clear message (no path leaked).
3. **Per-request sandbox**: build `FsSandbox::extend(extra_root)`
   (new `Clone`-cheap helper on the existing `FsSandbox`: roots =
   configured `allowed_roots` ∪ {canonical sandbox root}) and thread it
   into `run_tool_loop` → `UserContext` as two new fields:
   `sandbox_root: Option<PathBuf>` and `sandbox_caps: SandboxCaps`
   (`write: bool`, `exec: bool` — effective knobs per §1:
   `global ?? user_pref ?? default(true)`).
4. **Agents** (`nagent-agents`): at invoke time, the `local_*` agents
   read `ctx.sandbox_root()` / `ctx.sandbox_caps()`:
   - read/list/find/grep: resolve `root` against the extended sandbox —
     `root` **optional** when a sandbox is active (§3.7, defaults to
     the sandbox root; required when none is active), validated as
     today otherwise. Operator roots remain valid — no regression —
     plus the active sandbox root. Confinement layers unchanged (§3.8).
   - write/edit/delete: additionally require `sandbox_caps.write` when
     the target is inside the active sandbox root, and enforce the
     per-user total quota (`user_total_bytes` + incoming
     `max_write_bytes` must stay under `max_total_bytes_per_user`);
     refuse with a clear error when over quota.
   - `local_exec`: when a sandbox is active, the cwd sandbox becomes
     **only** the active sandbox root (its `root` arg also optional per
     §3.7; `cwd` already defaults to the root, local_exec.rs:486),
     `allowed_commands` comes from `[sandboxes]` (dev-large profile)
     and the git verb policy is `GIT_READONLY_VERBS` ∪
     `[sandboxes].git_write_verbs` with `GIT_DENIED_FLAGS` still always
     refused. For the verbs `clone` / `fetch` / `pull`, the URL argument
     must parse with scheme `https` or `http` and empty userinfo —
     `file://`, absolute local paths, ssh URLs and `user:pass@host` are
     refused (the clone source is not validated by `FsSandbox`, only the
     cwd is; this is the anti-exfiltration rule). Without an active
     sandbox the existing `[agents.local_exec]` behavior is unchanged
     (read-only git verbs only). No shell ever: argv array, one
     allowlisted program per call. Child env scrubbing, timeout, output
     caps and `redact_argv` unchanged (AGENTS.md §6). Network access of
     the child stays allowed per §1.
   - Registration gating: the `local-write-agent` / `local-exec-agent`
     cargo features must still be compiled in (documented in
     `docs/integrations/sandboxes.md`); `[sandboxes].enabled` grants
     the write/exec *capability* inside sandboxes only.
5. **System hint**: server-side ephemeral system block, injected in
   `proxy.rs` with the existing `inject_*_block` pattern
   (proxy.rs:212-343): "Active dev sandbox root: `<root>`. The
   `local_*` tools (`local_list_files`, `local_find`, `local_grep`,
   `local_read_file`, `local_write_file`, `local_edit_file`,
   `local_delete_file`, `local_exec`) default to this root when `root`
   is omitted — omit it." Never persisted into the session history.
   The client never sends a path, so the hint cannot be forged into
   pointing elsewhere — enforcement is entirely the server-resolved
   `sandbox_id`.
6. **Task-attached sandbox**: `resolve_task_run`
   (`scheduler/mod.rs`, `blueprints/routes.rs`,
   `scheduler/supervisor.rs` for headless runs) resolves the task's
   `sandbox_id` through `SandboxStore::resolve_for_chat(user_id, id)`
   (unknown/foreign → the run fails closed with a clear error). The
   per-run `UserContext` built in `blueprints/runtime.rs:737 user_ctx()`
   gains the same `sandbox_root` / `sandbox_caps` fields, and the
   run's LLM prompt gets the same ephemeral sandbox system block.
   Precedence: task `sandbox_id` (when set) > chat session `sandbox_id`
   (for slash-command runs in Discussion) > none. Deleted sandbox →
   `ON DELETE SET NULL` → the run falls back to no sandbox.
   Parked `tool.*` approvals on sandbox tools behave as in chat.

### 3.5 Frontend

- **Tab**: add `sandboxes` to `VALID_MODES` + `PAIRS` in `mode.js`
  (`mode-sandboxes-btn` / `view-sandboxes`), button in the sidebar
  (`index.html`), view section in `index.html`, visibility gated on the
  `/api/features` `sandboxes` flag (hide button + fall back to default
  mode when off, same as `setStoriesEnabled`).
- **`static/sandboxes-view.js`** (new): CRUD-only list — name, size,
  created date; create form; inline rename; delete behind
  `window.nagentConfirm`. No file explorer in v1.
- **Composer pill**: `#chat-sandbox-wrap` next to `#chat-model-wrap`
  in `#chat-form` (index.html:702 area), a small dropdown
  ("No sandbox" + one entry per sandbox), visually matching
  `#chat-location-pill`. State lives in the chat store; on session
  switch the value is read from the session's `sandbox_id`; on change
  it is persisted via `PATCH /v1/chat/session/:sid`; on send,
  `stream.js` sets `body.sandbox`. If the selected sandbox is deleted,
  the pill falls back to "No sandbox".
- **Task editor**: the Tasks tab (`static/tasks-view.js`) and the
  blueprint run mode get a sandbox dropdown (same options as the
  composer pill, incl. "No sandbox"), persisted through the task
  create/update route; the tasks list shows the attached sandbox name.

### 3.6 Security model (summary)

See §3.8 for the full path-traversal defense and the honest residual
risks. Summary:

- Root confinement, lexical validation, symlink refusal and canonical
  `starts_with` all unchanged; the active sandbox root is itself
  re-canonicalised on every request/run and must stay under the
  canonical `base_dir`.
- Ownership: every store/route/run operation is scoped by `user_id`; the
  chat and task paths resolve the id through the store, never trusting
  a client-sent path.
- No shell tool: exec is one allowlisted argv array per call; the
  allowlist (`argv[0]`), the git verb policy and the denied flags are
  enforced server-side per call.
- Git in sandbox: write verbs per `[sandboxes].git_write_verbs`; clone
  restricted to https/http URLs without embedded credentials (anti-
  exfiltration: the clone source bypasses `FsSandbox`); cloned content
  is untrusted (fence-wrapped output, per-call approvals on any
  subsequent exec such as `npm install` / `cargo build`).
- Quota: per-user total disk cap checked before each write; caps
  (`max_file_bytes`, `max_write_bytes`, `max_files`, depth 16, binary
  skip list) unchanged. Known limitation to document: the cap is
  enforced at write time, not by a background watcher — a single
  network-heavy exec can overshoot between checks.
- Approvals: every `local_*` call still requires the inline approval
  (session override allowed), even inside the user's own sandbox; the
  card shows sandbox-relative paths when a sandbox is active.
- Redaction: error strings carry only ids/names/path arguments and
  sizes — never file contents or credentials (AGENTS.md §6).

### 3.7 Agent surface rationalization (locked 2026-12-08)

Keep the granular named tools (BM25 routing via `search_tools` + per-op
approval cards depend on distinct names) — **no merge, no rename**. The
ergonomic win is making `root` optional when a sandbox is active:

| Tool | Role | Change |
| --- | --- | --- |
| `local_list_files(root?, glob?)` | tree listing, glob applied during the walk (cap counts matches) | `root` optional (P1) |
| `local_find(root?, pattern, max?)` | **new** — find files by basename glob (no `**/` to construct), own cap (default 1000), mtime-desc sort, includes binaries by name, returns rel path + size + mtime | new, read-only, confirm-on-read |
| `local_grep(root?, pattern, glob?, max_matches?)` | **new** — literal substring search in file contents; walk with depth cap + binary skip list + `glob_match` filter; line numbers; caps on matches and bytes; no new deps (literal only, no `regex` crate in v1) | new, read-only, confirm-on-read |
| `local_read_file(root?, path)` | read one text file (binary skip list, byte caps) | `root` optional (P1) |
| `local_write_file(root?, path, content, overwrite?)` | create/overwrite; **already creates parent dirs** (write_file.rs:197) — documented in the schema so the LLM knows | `root` optional (P1) |
| `local_edit_file(root?, path, old_string, new_string, replace_all?)` | exact-string edit, atomic write | `root` optional (P1) |
| `local_delete_file(root?, path)` | **new** — delete one file (directories refused — use `git rm` or exec), symlink refused, `resolve_target` confinement, confirm-per-call | new |
| `local_exec(root?, argv, cwd?)` | one allowlisted argv, no shell; `cwd` defaults to root (local_exec.rs:486) | `root` optional (P1) |

- P1 mechanics: `parse_common` (local_fs/mod.rs) makes `root`
  `Option<String>`; each agent resolves `None` →
  `ctx.sandbox_root().ok_or("no active sandbox — pass `root`")`; `Some`
  → validated exactly as today against the extended `FsSandbox`.
  Backwards compatible (old calls with explicit `root` unchanged).
- P6: approval cards render paths relative to the active sandbox root
  when one is active (display only; enforcement stays on absolute
  paths).
- System hint (§3.4 item 5) tells the LLM it may omit `root`.
- New tool names are indexed by the BM25 router like any other agent.

### 3.8 Path-traversal defense & sandboxing — why not chroot (locked 2026-12-08)

**Threat model.** The adversary is the chat/task LLM — possibly via
prompt injection carried in tool output or in a cloned repo — issuing
`root` / `path` / `cwd` / `argv` arguments. It is *not* a local racing
process: the only writer inside a user's sandbox is the LLM itself
through these tools.

**The guarantee (in-process, before any filesystem syscall).** All four
`FsSandbox` layers (sandbox.rs) apply to every `local_*` call:

1. **Root confinement** — the `root` argument must canonicalise to
   *exactly* one allowed root (operator `allowed_roots` ∪ the active
   sandbox root via `FsSandbox::extend`). Exact component-wise equality.
2. **Lexical validation** (`validate_relative_path`) — `path` must be
   relative; `..`, absolute paths and control chars are rejected before
   any filesystem access. **Amendment 2026-12-08:** a leading `~`
   component and any component starting with `$` are *explicitly
   refused* in `validate_relative_path` and `resolve_root`. No
   tilde/env expansion exists anywhere in the pipeline (Rust paths
   never expand `~`; exec is shell-less so `$VAR` in argv is an inert
   literal; the child env is `env_clear()` + fixed allowlist,
   local_exec.rs:512-524) — today `~/x` would just become the literal
   directory `<root>/~/x`, confined but confusing — refusing it makes
   the guarantee explicit instead of relying on literal-name
   confinement. `$` stays allowed inside exec argv (regex anchors for
   `rg`); it is inert there because there is no shell.
3. **Symlink refusal** (`refuse_symlink_components`,
   `follow_symlinks = false` default) — every existing component is
   checked with `symlink_metadata`; any symlink is refused even when its
   target would stay inside the root.
4. **Canonical confinement** — the joined path is canonicalised and
   must `starts_with` the canonical root, component-wise (so
   `/srv/root2` never matches `/srv/root`).

Write/delete specifics: `resolve_new_target` anchors canonicalisation
on the deepest *existing* ancestor, refuses a symlinked final component,
and writes are atomic temp-file + `rename` in the same directory (never
a write through a symlink). Sandbox deletion re-canonicalises the stored
root and refuses if it no longer sits under the canonical `base_dir`
(symlink swap refused) before `remove_dir_all`. Exec: `cwd` passes the
same four layers and must be a directory inside the root; `argv[0]` is a
bare allowlisted name; no shell; `env_clear()` + allowlist; timeout and
output caps; `redact_argv` on every rendering (AGENTS.md §6).

**TOCTOU honesty.** Canonicalize-then-open has a race window. Mitigations:
per-component symlink refusal, atomic-rename writes, re-validation
before destructive ops. Residual: a process racing *inside* the sandbox
could swap a directory after validation — accepted, because no principal
other than the LLM writes inside a sandbox. See the exec limit below for
the case that matters (cloned-repo code).

**Why not chroot.** (a) chroot needs `CAP_SYS_CHROOT` — the server
usually runs as an unprivileged user, so it is often unavailable at all;
(b) chroot is *not* a security boundary (kernel documentation says so;
root escapes via `fchdir` on an outside fd are classic); (c) a chroot
would break the dev toolchains — node/cargo/git need `/usr`, `/lib`,
`/etc`, `/proc`, `/dev` and network sockets, so you would end up
bind-mounting most of the system: a hand-rolled container. The
app-level guarantee does not rely on the child staying in a chroot: the
*paths the LLM can name* are validated in-process before any syscall,
and exec children only get a validated cwd + allowlisted argv + scrubbed
env.

**Exec children are NOT filesystem-confined (documented limit).** Path
validation confines the nagent-side tools' file operations; a spawned
program (e.g. `npm install` with a malicious postinstall from a cloned
repo) runs with the *server user's* privileges and can write anywhere
that user can (including `$HOME`, which is on the child env allowlist).
v1 mitigations: run the server as a dedicated low-privilege user with a
read-only home; the sandbox quota bounds damage inside `base_dir`.
Proper fix, follow-up hardening (not v1 code): apply **Landlock**
(unprivileged Linux LSM, no root needed) per exec child to restrict its
filesystem access to the sandbox subtree (`landlock` crate), and/or run
the whole server in a container (bubblewrap/nsjail) at the operator
level. Landlock/containers are the answer to "malicious code runs
inside the sandbox"; path validation is the answer to "the LLM names a
path outside the sandbox". Both are needed for the full story.

### 3.9 Docs sync (AGENTS.md §5, same commit as the change)

- New `docs/integrations/sandboxes.md` (operator guide: `base_dir`,
  quota, command profile, git write verbs + clone URL rules,
  global-lock vs user-pref semantics, cargo features required, network
  note, no-shell rationale, §3.7 tool list, §3.8 security model incl.
  the exec-children limit + Landlock/container recommendation).
- New `examples/sandboxes.toml`.
- `docs/architecture.md`: §1.1 `mount_sandboxes` + features flag;
  §2.4 `local_fs` / `local_exec` rows mention the per-request sandbox
  extension, the git write-verb knob, `UserContext.sandbox_root` and
  the new tools; blueprint/task section mentions `tasks.sandbox_id` and
  the run-time resolution + precedence rule.
- `docs/ui_features.md`: new "Sandboxes" tab + composer pill + task
  sandbox dropdown.
- Commit body mentions the new `[sandboxes]` parameters and env vars.

### 3.10 Out of scope for v1

File explorer in the Sandboxes tab, HTTP preview route serving sandbox
statics, per-user `allowed_commands` subsets, sandbox sharing between
users, `git push` / `fetch` / `pull` (remote-mutating or remote-reading
verbs — revisit only with a credential story that does not put tokens
in argv or the server env), Landlock per exec child (§3.8 follow-up),
regex support in `local_grep` (literal substring only).

### 3.11 Validation

Unit tests:

- `SandboxStore`: create (dir under base, row inserted), duplicate
  name → 409, foreign user → not found, delete (row gone, dir gone,
  symlink-swapped root refused), quota refusal over
  `max_total_bytes_per_user`.
- `FsSandbox::extend` + traversal suite: `root` arg resolving to the
  extra root accepted; `..` / absolute / NUL / control chars refused at
  the lexical layer; leading `~`, `~/x`, `$HOME/x`, `${HOME}/x` refused
  explicitly (no expansion anywhere); symlink inside the root refused; symlinked root
  refused; canonical escape (`/srv/root2` vs `/srv/root`) refused;
  write through a symlink final component refused; new nested target
  anchored on deepest existing ancestor.
- New tools: `local_find` (basename glob, mtime sort, cap), `local_grep`
  (substring hits with line numbers, glob filter, binary skip, caps),
  `local_delete_file` (file ok, dir refused, symlink refused);
  `root` omitted + sandbox active → resolves to sandbox root; `root`
  omitted + no sandbox → clear error; explicit `root` still validated.
- Proxy: `sandbox` id unknown/foreign → 400; key stripped from the
  forwarded upstream body; `sandbox_caps` resolution matrix
  (global lock `Some(false)` beats user `Some(true)`, etc.).
- Exec git policy: `git commit` allowed inside an active sandbox when
  `git_write_verbs` includes it, refused without a sandbox;
  `git clone file:///etc …` and `git clone https://user:pass@host/x`
  refused; `git -c …` refused everywhere; `git push` refused by
  default; `git clone --depth 1 https://…` accepted in a sandbox.
- Task run: task with `sandbox_id` gets `sandbox_root` set on the
  per-run `UserContext` (`blueprints/runtime.rs user_ctx`);
  task update with a foreign sandbox id → 400; deleted sandbox →
  `ON DELETE SET NULL`, run falls back to no sandbox; precedence
  task > session verified.
- Migration up/down round-trip.

Integration smoke: create a sandbox via `POST /api/sandboxes`, select
it on a chat session (`PATCH …/session/:sid`), send a chat turn with
`body.sandbox` — `local_write_file` lands inside the sandbox, a
traversal attempt (`../..`, symlink) is refused, `local_find` /
`local_grep` work with `root` omitted, `local_exec` runs `git init` /
`add` / `commit` inside the sandbox, `git clone file:///…` is refused,
and a turn without `sandbox` behaves exactly as today (explicit `root`
still required). Attach the sandbox to a task (`PUT /api/tasks/:name
{sandbox_id}`) and run it — the run's `tool.*` nodes see the sandbox
root.

Per AGENTS.md §2-3 before any commit: `cargo fmt`, `cargo build
--all-targets` zero warnings, `cargo clippy`, `cargo audit`,
`cargo test`. Per AGENTS.md §7: no commit / push without an explicit
operator instruction.

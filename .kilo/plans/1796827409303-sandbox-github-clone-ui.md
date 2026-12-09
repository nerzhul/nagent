# Plan — clone a GitHub repo into a dev sandbox from the Sandboxes tab (UI-driven, credential-safe)

Status: **draft for operator review**, written 2026-12-09 against HEAD
`d6b2302`. Not started.

Motivation (operator, 2026-12-09): from the **Sandboxes tab**, the user
should be able to clone/download a git repo into one of their sandboxes
using their configured **GitHub account** — a direct UI action, no LLM
turn, no chat approval card. Locked adjustments (operator, 2026-12-09):

- the clone lands under `<sandbox_root>/git/<dest>`, where `dest` is
  chosen in the form (default = repo name) — not directly at the sandbox
  root;
- the UI can also **delete** a cloned repo;
- the UI shows each cloned repo's **current branch**.

Related: plan 1796759253278 (per-user dev sandboxes, landed — see
`docs/integrations/sandboxes.md`), `crates/nagent-server/src/sandboxes/`,
`crates/nagent-agents/src/agents/local_exec.rs` (credential-free
`git clone` policy in chat), `crates/nagent-agents/src/agents/github/accounts.rs`
+ `crates/nagent-server/src/credentials/github_accounts.rs` (multi-account
resolution), `docs/integrations/github.md`.

## 1. Locked decisions

| Topic | Decision |
| --- | --- |
| Clone destination | `<sandbox_root>/git/<dest>`; `dest` from the request body, default = repo name. `git/` is created on demand. `dest` is lexically validated (relative, no `..`, no absolute, no leading `~`/`$`, no NUL) and confined to `<root>/git`; the target must not exist or be an empty directory |
| Repo spec | `owner/repo` (strict charset) **or** a full URL. A URL must be `https`, host in `[sandboxes].git_clone_hosts` (default `["github.com"]`), **empty userinfo**, path of exactly `/owner/repo[.git]`. The clone URL is **rebuilt server-side** (`https://<host>/<owner>/<repo>.git`) — the client-sent URL is never used verbatim (anti-exfiltration, same rule as `local_exec`'s `validate_git_remote_args`) |
| Account resolution | Body field `account`: named account from the `github.accounts` vault blob, `"default"` → `personal_access_token`; absent → `github.default_account` → `"default"`. Same precedence as `resolve_account` but server-side, via `read_decrypted_field` + `nagent_github::parse_accounts`. UI dropdown fed by the existing `GET /api/integrations/github/accounts` (token-free metadata) |
| Access probe | Before cloning, `GET /repos/{owner}/{repo}` with the resolved token through `nagent_github::GithubClient` (built from `state.config.agents.github`, same as `github_api.rs`): verifies access (private repos included), fetches `default_branch` when `branch` is omitted. 404/403 → clean 400, token never in the error |
| Token handling (AGENTS.md §6) | Token never in argv, env values, logs, audit rows, error strings or UI. Injected via `GIT_ASKPASS` → a temp script in a fresh `0700` dir under `std::env::temp_dir()` (**outside** the sandbox); the script answers `Username*` with `x-access-token` and `Password*` with `cat <tmp>/token` (a `0600` file in the same dir). Child env = the `local_exec` scrubbed allowlist, with `HOME` pointed at the temp dir (no server/user gitconfig, no credential helper can persist the token), plus `GIT_ASKPASS`, `GIT_TERMINAL_PROMPT=0`, `GIT_CONFIG_NOSYSTEM=1`. Temp dir removed on every exit path (Drop guard) |
| Clone execution | Direct spawn, no shell: `git clone [--depth N] [--branch B] -- <url> <dest>`, cwd = `<root>/git`, stdin null. `depth` defaults to 1 (quota), `branch` optional. Timeout `[sandboxes].clone_timeout_ms` (default 120 000 ms, kill on expiry), per-stream output cap `[sandboxes].max_clone_output_bytes` (default 64 KiB, same read-capped pattern as `local_exec::read_capped`). On failure the response carries exit code + stderr tail — git does not echo credentials and the URL is credential-free by construction |
| Sync in v1 | The `POST` blocks until the clone finishes or times out; response `{ok, dest, remote, branch, commit, duration_ms, stderr_tail?}`. Async job + SSE progression = phase 2 |
| Gating | Auth + CSRF + ownership-checked sandbox id (same pattern as `delete_handler`); the effective **write** capability must be on (global lock `write_enabled` ?? user pref `sandbox_write` ?? `true` — same matrix as `resolve_sandbox`) |
| Quota | After a successful clone, re-check `user_total_bytes` against `[sandboxes].max_total_bytes_per_user`; if over cap, delete the cloned dir and return an error. `--depth 1` default bounds the size. Same documented limitation as sandboxes: enforced at operation time, no background watcher |
| Repo listing | `GET /api/sandboxes/:id/repos` → one entry per git repo under `<root>/git`: `{dest, remote, branch, commit, size_bytes}`. `remote`/`branch`/`commit` read with read-only git (`git -C <dest> config --get remote.origin.url`, `rev-parse --abbrev-ref HEAD`, `rev-parse --short HEAD`), 5 s timeout each, small output cap; fallback to parsing `.git/HEAD` when git is unavailable. Only directories containing `.git` are listed |
| Destroy | `DELETE /api/sandboxes/:id/repos/:dest` — `dest` validated + confined under `<root>/git`, symlink refused, `remove_dir_all` (same confinement posture as `delete_sandbox`), CSRF + ownership + write capability, UI `window.nagentConfirm` |
| Audit | `sandbox_clone_ok` / `sandbox_clone_failed` / `sandbox_repo_delete_ok` / `sandbox_repo_delete_failed` — kind only; never a token, never a URL with credentials (URL is built credential-free) |
| Config | New `[sandboxes]` fields: `git_clone_hosts` (default `["github.com"]`, env `SANDBOXES_GIT_CLONE_HOSTS`, comma-separated), `clone_timeout_ms` (default 120 000, env `SANDBOXES_CLONE_TIMEOUT_MS`), `max_clone_output_bytes` (default 65 536, env `SANDBOXES_MAX_CLONE_OUTPUT_BYTES`). No new DB migration — cloned repos are plain directories under `git/` |
| LLM path | Out of scope in v1. Chat already has credential-free `local_exec git clone`. Phase 2 (optional): a `sandbox_clone_repo` agent wrapping the same `sandboxes/clone.rs` core with `UserContext.sandbox_root` + the inline confirmation card in the tool loop (`llm/tool_loop.rs`) |

## 2. Current state (measured)

- **Routes**: `crates/nagent-server/src/sandboxes/routes.rs` — `GET/POST
  /api/sandboxes`, `GET/PATCH/DELETE /api/sandboxes/:id`,
  `GET/PATCH /v1/chat/session/:sid`; mounted by `mount_sandboxes`
  (`http/mod.rs:577`) only when `state.sandboxes.is_some()`; every write
  re-checks CSRF (`check_csrf`) and scopes DB access by `user_id`
  (`store.for_user(user.id).sandboxes()`, foreign id = 404).
- **Service**: `sandboxes/mod.rs` — `create_sandbox` / `delete_sandbox`
  re-canonicalise the stored root and require it under the canonical
  `base_dir` (symlink swap refused); `sandbox_size` (depth-16 walk),
  `user_total_bytes`, `resolve_sandbox` (root + write/exec capability
  matrix), `QuotaSource` impl for `SandboxQuotaSource`.
- **Store**: `nagent-db/src/sandboxes.rs` — `list/get/create/rename/
  delete/resolve/roots`, all scoped by user.
- **Config**: `config/sandboxes.rs` — `SandboxesConfig { enabled,
  base_dir, max_total_bytes_per_user, allowed_commands, git_write_verbs,
  write_enabled, exec_enabled }` + `SANDBOXES_*` env vars;
  `examples/sandboxes.toml` documents the section.
- **Frontend**: `static/index.html:858-885` (`#view-sandboxes`,
  `#sandbox-create-form`, `#sandbox-list` table: name / size / created /
  actions); `static/sandboxes-view.js` — CRUD + composer pill, wiring via
  `__nagentWired` expandos + `app-shell-mounted` / `nagent:composer-mounted`
  events; new `hidden`-toggled elements with author `display` rules need
  their own `#id[hidden]` CSS entry (AGENTS.md §8 rule 3).
- **GitHub accounts**: vault service `github` — `personal_access_token`
  (default account), `accounts` blob (named accounts, `echo_on_edit =
  false`), `default_account`; resolution precedence in
  `agents/github/accounts.rs::resolve_account`; server-side silent read via
  `credentials/resolver.rs::read_decrypted_field`; token-free account list
  already exposed at `GET /api/integrations/github/accounts`
  (`credentials/github_accounts.rs`); API client built from
  `state.config.agents.github` in `credentials/github_api.rs:1386-1418`.
- **Exec precedent**: `agents/local_exec.rs` — allowlist + git verb policy
  (`validate_git_remote_args`: https/http, empty userinfo only), scrubbed
  child env (`CHILD_ENV_ALLOWLIST`), `read_capped` output reader, timeout +
  kill, `redact_argv` (AGENTS.md §6).
- **Tests**: unit tests inline next to the code; e2e in
  `crates/nagent-server/tests/` (e.g. `github_accounts_e2e.rs`) with the
  shared harness in `tests/fixtures/`.

## 3. Proposal

### 3.1 Config (`config/sandboxes.rs` + env + example)

Add the three locked fields (`git_clone_hosts`, `clone_timeout_ms`,
`max_clone_output_bytes`) with `SANDBOXES_*` env vars, mirroring the
existing parsing; document them in `examples/sandboxes.toml`.

### 3.2 New module `crates/nagent-server/src/sandboxes/clone.rs`

- `parse_repo_spec(input) -> Result<RepoSpec { host, owner, repo }, String>`
  — pure; accepts `owner/repo` or an `https://` URL whose host is in
  `git_clone_hosts`, userinfo empty, path `/owner/repo[.git]`. Rejects
  `file:`, scp-like `user@host:path`, absolute paths, other hosts.
- `validate_dest(dest, git_dir) -> Result<PathBuf, String>` — lexical
  validation + canonical confinement under `<root>/git`; target must not
  exist or be an empty dir.
- `resolve_github_token(store, key, user_id, account) -> Result<SecretString, CloneError>`
  — `read_decrypted_field` for `personal_access_token` / `accounts` blob
  (`nagent_github::parse_accounts`) / `default_account`; error names the
  account, never the token.
- `probe_repo(client, token, owner, repo) -> Result<{default_branch, …}>` —
  `GET /repos/{owner}/{repo}` via the shared `GithubClient`.
- `AskpassGuard` — creates the `0700` temp dir + `askpass.sh` (script
  contains the token **file path**, never the token) + `0600` token file;
  `Drop` removes the dir. Unit-test: script content must not contain the
  token.
- `run_clone(...)` — spawns `git` directly (argv, no shell), cwd
  `<root>/git`, scrubbed env + askpass vars + `HOME`=temp dir,
  `GIT_TERMINAL_PROMPT=0`, stdin null, timeout + read-capped stdout/stderr
  (reuse the `read_capped` pattern), kill on timeout. Returns exit code,
  duration, redacted output tails.
- `list_repos(root) -> Vec<RepoInfo>` and `delete_repo(root, dest)` —
  confinement under `<root>/git`, symlink refusal, branch/commit/remote
  via read-only git with 5 s timeout (fallback: parse `.git/HEAD`),
  depth-capped size walk (reuse `dir_size_walk`).

### 3.3 Routes (`sandboxes/routes.rs` + mount)

- `POST /api/sandboxes/:id/clone` — CSRF, ownership, write capability;
  body `{repo, account?, branch?, depth?, dest?}`; probe → quota pre-check
  → clone → quota post-check (over cap: remove dir + error) → audit
  `sandbox_clone_ok/failed` → JSON result.
- `GET /api/sandboxes/:id/repos` — ownership; JSON `{data: [RepoInfo]}`.
- `DELETE /api/sandboxes/:id/repos/:dest` — CSRF, ownership, write
  capability, confinement, `remove_dir_all`, audit
  `sandbox_repo_delete_ok/failed`, 204.

### 3.4 Frontend (`index.html` + `sandboxes-view.js` + `style.css`)

- Per sandbox row: a **Clone repo** button opening an inline collapsible
  form (repo spec input, account `<select>` fed by
  `GET /api/integrations/github/accounts` — empty/404 → hint linking to
  Settings → Integrations, branch input optional, dest input optional with
  repo-name placeholder, depth number default 1), and an expandable
  **repos list** under the row: table `dest / branch / remote / size /
  actions` with a **Delete** button (`window.nagentConfirm`).
- `sandboxes-view.js`: `listRepos`, `cloneRepo`, `deleteRepo`,
  re-render on `refreshSandboxes`; status through the existing
  `setStatus`; wiring via the existing `__nagentWired` +
  `app-shell-mounted` pattern.
- `style.css`: `#id[hidden]` entries for every new hidden-toggled element
  that has an author `display` rule (AGENTS.md §8 rule 3).

### 3.5 Security model (summary)

- Token lifecycle: vault → memory → `0600` temp file → pipe to git via
  `GIT_ASKPASS`; never argv/env-value/log/audit/UI/error. `HOME` +
  `GIT_CONFIG_NOSYSTEM=1` + empty temp HOME mean no credential helper can
  persist it; temp dir removed on all paths. Response envelopes carry only
  exit code, duration, stderr tail (credential-free by construction) and
  the server-built URL.
- Clone source rebuilt server-side from a validated `owner/repo` and a
  host allowlist — `file://`, scp-like, local paths and `user:pass@host`
  are refused (anti-exfiltration, same as `local_exec`).
- `dest` confined under `<root>/git`; delete re-confined (symlink swap
  refused), same posture as `delete_sandbox`.
- Ownership + CSRF + write capability on every route; foreign sandbox id
  = 404, indistinguishable.
- TOCTOU honesty: same threat model as the sandboxes doc — the principal
  is the authenticated user / the LLM acting on their behalf, not a racing
  local process.

### 3.6 Docs sync (AGENTS.md §5, same commit)

- `docs/integrations/sandboxes.md`: new "Cloning GitHub repos from the UI"
  section (routes, `git/<dest>` layout, account resolution, askpass token
  lifecycle, host allowlist, quota post-check, sync-in-v1 note).
- `docs/architecture.md`: §1.1 `mount_sandboxes` bullet + §1.3 sandboxes
  subsystem row mention the three new routes.
- `examples/sandboxes.toml`: the three new keys + env vars.
- `docs/ui_features.md` §1.4b: clone form, repos list (branch/remote/
  size), delete button.
- Commit body names the new `[sandboxes]` parameters and env vars.

### 3.7 Out of scope for v1

Async clone jobs with SSE progression; the `sandbox_clone_repo` LLM tool
(phase 2, wraps the same core via `UserContext.sandbox_root` +
confirmation card in `llm/tool_loop.rs`); `git push`/`fetch`/`pull` with
credentials; hosts beyond `git_clone_hosts`; file explorer / preview in
the Sandboxes tab; per-user clone quotas (the global per-user total quota
applies).

### 3.8 Validation

Unit tests (pure, no spawn):

- `parse_repo_spec`: `owner/repo` ok; `https://github.com/o/r` and
  `.git` suffix ok; refused: `file://`, `git@github.com:o/r`,
  `https://user:pass@github.com/o/r`, `https://evil.com/o/r` (host not
  allowlisted), path with 3 segments, empty owner/repo, `../` tricks.
- `validate_dest`: default repo name ok; `..`, absolute, `~`, `$VAR`,
  existing non-empty dir refused; nested `a/b` confined under `git/`.
- askpass guard: script content and env contain no token; temp dir
  removed on drop; token file perms `0600` (unix).
- clone argv builder: `--` before URL, no token anywhere in argv/env
  values; timeout/caps wired.
- `.git/HEAD` fallback parsing: `ref: refs/heads/main` → `main`;
  detached sha → short sha.
- Error envelopes never contain the token (feed a fake stderr containing
  the token, assert the returned tail is scrubbed or the assertion fails).

E2E (`crates/nagent-server/tests/sandboxes_clone_e2e.rs`, harness from
`tests/fixtures/`):

- unauthenticated → 401; missing CSRF → 403; foreign/unknown sandbox id →
  404 on all three routes; invalid repo spec → 400; no GitHub credential →
  400 `configured: false`-style message; write capability off (global
  lock) → 403; audit rows `sandbox_clone_*` written without token.
- happy path marked `#[ignore]` unless `NAGENT_E2E_GIT_HTTP_URL` points at
  a locally served repo (e.g. `git http-backend`); asserts dest layout
  `git/<repo>`, branch in `GET …/repos`, delete removes the dir.

Manual smoke: create sandbox → clone a small public repo with the default
account → repos list shows branch `main` → delete → row gone; private repo
with the owning account → clone ok; private repo with a non-owning account
→ clean 400.

## 4. Implementation order

1. Config fields + `examples/sandboxes.toml` (§3.1).
2. `sandboxes/clone.rs` pure parts (repo spec, dest, askpass guard) +
   unit tests (§3.2, §3.8).
3. Routes + audit (§3.3).
4. Frontend (§3.4).
5. Docs sync (§3.6) in the same commit.
6. E2E (§3.8), then `cargo fmt` / `cargo build --all-targets` (zero
   warnings) / `cargo clippy` / `cargo test` / `cargo audit` per AGENTS.md §2.

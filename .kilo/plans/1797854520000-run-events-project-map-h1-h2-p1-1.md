# H1 + H2 — structured run feedback (`file:line` diagnostics) and cached project map per sandbox root

Status: **all phases implemented** (phases 1, 2, 3-minimal, 4).
Phase 1 H1: `nagent-support/src/diagnostics.rs`
(`extract_diagnostics`, rustc/gcc/tsc/go/pytest shapes, 200-entry cap)
+ `diagnostics` field in the `local_exec` envelope with `file`
resolved against the resolved `cwd` (integration test in
`local_exec.rs`). Phase 2 H2: project-map detector in
`sandboxes/project_map.rs`, migration `0033_project_maps`,
`nagent-db/src/project_maps.rs`, `GET /api/sandboxes/:id/project-map`
+ `…/project-maps`, compact maps injected into run LLM prompts,
e2e `sandboxes_project_map_e2e.rs`. Phase 3: run-view steps of
`tool.local_exec` nodes show the diagnostics summary
(`blueprint-run.js`); `file:line` deep links deferred until a file
preview endpoint exists, as the plan states. Phase 4: docs
(`local-exec.md`, `sandboxes.md`, `architecture.md`). Phase 1 item 3
(run events carrying diagnostics) intentionally not done — the
envelope is the contract, per the plan. Source: roadmap
`1796658886857` §8 item **P1-1** (H1 + H2 of §5): "JSON run events
with `file:line` + cached project map per root — makes agent loops on
user projects deterministic", effort S–M.

Goal: give an agent driving a user's project two deterministic inputs
— (H1) a structured feedback contract on top of the existing
`local_exec` envelope, extracting `file:line:col` diagnostics from
compiler/test output so the loop (and the run view) can jump straight
to the failure; (H2) a cached per-root project map (detected
ecosystem + build/test/lint/fmt commands) so the agent does not
re-discover the toolchain on every run.

## 0. Measured today (why this plan exists)

- `local_exec` already returns a JSON envelope:
  `ExecOutcome { exit_code, stdout, stderr, out_truncated,
  err_truncated, duration_ms }`
  (`crates/nagent-agents/src/agents/local_exec.rs:430-437`), serialized
  at `local_exec.rs:694-700` with caps on combined stdout+stderr
  (`:37-42,441`). What is missing for an agent loop is any
  *structured* view of that output: the LLM must eyeball raw text to
  find `src/main.rs:42:5: error[E0308]…`.
- The command gate is `DEV_LOOP_ALLOWED_COMMANDS` plus
  `git_write_verbs` (`local_exec.rs:14-20,231,284-296`); roots must be
  configured allowed roots (`:474`). A project map must **suggest**
  commands, never widen the gate — detection output feeds the LLM
  prompt, not the allowlist.
- No project-map cache exists anywhere (grep for `project_map` /
  "project map" across `crates/` and `docs/`: no hits). Every run
  re-detects the ecosystem by hand.
- Sandboxes: root is `<base_dir>/<user_id>/<sandbox_id>` under the
  operator-configured `[sandboxes].base_dir`
  (`crates/nagent-server/src/sandboxes/mod.rs:5-8,37-41`), with
  canonicalize-and-containment checks (`mod.rs:121-141,159-163`),
  `ResolvedSandbox { root, write, exec_ }` (`mod.rs:278-306`), routes
  at `sandboxes/routes.rs:588-609`. Repos cloned under
  `<root>/git/<dest>` (`clone.rs`, askpass guard).
- **Multiple git projects per sandbox**: clones live under
  `<sandbox_root>/git/<dest>`, one `dest` per repo
  (`sandboxes/routes.rs:310-311` clone body, `:523-539`
  `list_repos_handler` via `clone::list_repos`, `:549-553` delete per
  dest). In sandbox mode `local_exec`'s `root` must equal the sandbox
  root and `cwd` is any directory inside it (`local_exec.rs:474-497`)
  — e.g. `cwd: "git/myrepo"`. So one sandbox root hosts **N
  projects**; the project map must be keyed per **project root**
  (`git/<dest>`), not per sandbox root, and the exec envelope must
  carry the resolved `cwd` so diagnostics' relative `file` paths
  resolve to the right clone.
- Run events (landed: `run_events` table, migration `0031`) persist `RunEvent`s;
  H1's `file:line` extraction should ride on `local_exec` output and
  be referenceable from those events / the run view.

## 0.1 Existing seams (verified anchors at `8aec18c`)

| Concern | Anchor |
| --- | --- |
| Exec envelope | `local_exec.rs:430` `ExecOutcome`, `:694-700` JSON result, caps `:441,716-770` |
| Command/root gate | `local_exec.rs:474` (root must be an allowed root), `config.rs` `DEV_LOOP_ALLOWED_COMMANDS`, `git_write_verbs` `:284-296`, `ALLOWABLE_GIT_WRITE_VERBS` `:20,1176,1208` |
| Sandbox state/roots | `sandboxes/mod.rs:37` `SandboxesState`, `:121-141` containment, `:278` `ResolvedSandbox`, `:221` `sandbox_size` |
| Sandbox routes | `sandboxes/routes.rs:588-609` (`/api/sandboxes`, `:id`, `:id/clone`, `:id/repos`, session binding) |
| Run context | `nagent-blueprints/src/runtime.rs:48` `RunCtx { sandbox_root, sandbox_write, sandbox_exec, … }`; server runtime threads it into the per-run `UserContext` (`blueprints/runtime.rs`) |
| Shared utils crate | `nagent-support/src/lib.rs` — `ttl_map` (bounded TTL cache), `bm25`, `egress`, …; right home for a diagnostics parser |
| Run events (landed) | `run_events` table (migration `0031`) + `GET /api/runs/:id/events`; dual-write in `execute_run` |
| Docs | `docs/integrations/local-exec.md`, `docs/integrations/sandboxes.md`, `docs/architecture.md` (sandbox row ~`:147`) |

## 1. Phase 1 — H1: diagnostics extraction in the `local_exec` envelope

**Implemented.** `nagent-support/src/diagnostics.rs` (pure parser,
unit-tested per shape); `local_exec` envelope gains `diagnostics`
(files resolved against the resolved `cwd`) — `cwd` was already in
the envelope; integration test
`exec_envelope_carries_cwd_resolved_diagnostics` in `local_exec.rs`.
Item 3 (run events carrying diagnostics) skipped: the envelope is the
contract, as the plan allows.

1. New module `nagent-support/src/diagnostics.rs` (registered in
   `lib.rs`): pure functions `extract_diagnostics(text) ->
   Vec<Diagnostic>` where `Diagnostic { tool, file, line, col,
   severity, message }`. Recognize, in order: rustc/cargo
   (`file:line:col: error|warning: …` + `--> path:line:col`), gcc/clang
   (`path:line:col: error:`), tsc/eslint (`path(line,col): error TS…`),
   Go (`path:line:col: message`), pytest (`path:line: …`), generic
   `path:line: message`. Cap the number of diagnostics (e.g. 200)
   and the message length; input is untrusted output, so the extractor
   is pure string parsing — the fence-wrapping of the raw output for
   the LLM is unchanged (AGENTS.md §6 / roadmap §3.4).
2. `local_exec` result envelope gains two additive fields (old
   consumers ignore them): `"diagnostics": [...]` (empty array when
   none) computed from stdout+stderr, and `"cwd"` — the resolved
   working directory inside the allowed root. Each diagnostic's
   `file` is resolved against `cwd` when relative (cargo emits paths
   relative to the crate/workspace dir), so in a multi-repo sandbox
   the `file:line` always points into the right clone; unresolvable
   paths stay relative and the UI resolves them against the run's
   repo. Unit tests in `nagent-support` with pinned sample outputs
   per tool; one integration test in `local_exec.rs` running a
   failing command from a `cwd` subdir.
3. Blueprint runs: when a `tool.local_exec` node produces output,
   the run event (`NodeOutput`) can carry `diagnostics` alongside — so
   `GET /api/runs/:id/events` consumers get `file:line` without
   re-parsing. (The envelope is the contract; this plan does not
   require it.)

## 2. Phase 2 — H2: project map detection + cache per allowed root

**Implemented** (migration `0033`; numbering landed as planned).
Detector: `crates/nagent-server/src/sandboxes/project_map.rs`
(`detect_project_map`, pure; ecosystems Rust / JS-TS / Go / Python /
Make fallback; `not_allowed` flags from `[sandboxes].allowed_commands`;
workspace members for Rust monorepos). Cache: `project_maps` table
keyed by `(user_id, canonical project_root)`, upsert on miss,
invalidated on manifest sha256 change or 24 h TTL, swept on sandbox
delete. Routes: `GET …/project-map?repo=|path=` and `GET
…/project-maps` (cap 25) in `sandboxes/routes.rs`. Prompt injection:
compact maps (cap 10) of all clones injected as a fenced
`<repo_project_maps>` system block in `blueprints/runtime.rs::run_llm`
(`build_project_maps_hint` in `llm/prompt.rs`). Docs:
`docs/integrations/sandboxes.md`, `docs/architecture.md`. e2e:
`tests/sandboxes_project_map_e2e.rs` (compute → cache → manifest
invalidation, list, `?path=` + validation, cross-user 404, delete
sweep).

1. Detection (pure, testable): given a **project root** (a clone
   `<sandbox_root>/git/<dest>`, or any allowed subdir), read manifests
   and produce `ProjectMap { root, repo, ecosystem, manifests:
   [{path, sha256, mtime}], commands: { build, test, lint, fmt,
   check } }` (`repo` = the `dest` when the root is a clone).
   Ecosystems v1: Rust (`Cargo.toml` → `cargo build/test/clippy/fmt`,
   plus `workspace.members` listed in the map for monorepos), JS/TS
   (`package.json` + lock → scripts: `build`/`test`/`lint`), Go
   (`go.mod` → `go build/test/vet/fmt`), Python
   (`pyproject.toml`/`requirements.txt` → `python -m build` /
   `pytest` / `ruff`). Scanning one level of well-known subdirs
   (`frontend/`, `web/`, `services/*`) inside a monorepo clone is a
   follow-up (§6). Commands are **suggestions** rendered into the
   agent context; the `DEV_LOOP_ALLOWED_COMMANDS` allowlist still
   gates execution — a detected command outside the allowlist is
   marked `not_allowed` in the map, never silently allowed.
2. Cache: new migration `0033_project_maps` (`user_id, project_root,
   map JSON, manifests JSON, detected_at, expires_at`) keyed by the
   **canonical project root** — one row per clone in a multi-repo
   sandbox (both engines, pair pattern like `pending_approvals.rs`),
   OR an in-memory `ttl_map` keyed by project root when the DB route
   is overkill — decide in implementation; recommend the DB table so
   it survives restarts and is auditable. Numbering at current HEAD:
   `0027` = `0027_blueprint_runs_sandbox`, `0028` =
   `0028_chat_sessions_title`, `0029` = `blueprint_runs.worktree`
   (landed), `0030` = `tasks.require_green_ci` (landed),
   `0032` reserved for X1 `chat_sessions.archived` (plan
   `1797897660000`), so this plan's pair is `0033`; renumber at
   implementation time if another migration lands first. Invalidate
   when any manifest's (mtime, sha256) changes; TTL default 24 h.
3. Surface (sandboxes routes, `for_user` + ownership check +
   containment re-validation of the path against the canonical
   `base_dir`, `mod.rs:121-141`):
   - `GET /api/sandboxes/:id/project-map?repo=<dest>` — `dest` must
     be one of `clone::list_repos` (`routes.rs:533-535`); returns the
     cached map (compute + store on miss). `?path=<rel>` is accepted
     for non-git subdirs, containment-checked the same way.
   - `GET /api/sandboxes/:id/project-maps` — the maps of **all**
     clones in the sandbox (compute-on-miss per repo, capped at 25),
     each labeled with its `repo` dest. `GET /api/sandboxes/:id/repos`
     (`routes.rs:600`) already lists the clones themselves.
   - Injected into the run's `UserContext` for `tool.*` nodes (like
     `sandbox_root` today, `runtime.rs:57`): a compact list
     `[{ repo, ecosystem, commands }]` for every repo in the sandbox,
     capped at 10, so the LLM picks the right `cwd` without an extra
     call.

## 3. Phase 3 — run-view deep links (optional)

**Partially implemented.** `blueprint-run.js` renders the diagnostics
summary (`file:line:col severity`, first 3 + count) on the step of
`tool.local_exec` nodes, both in the live SSE path and when reloading
a persisted run. The `file:line` **links** stay deferred: they need a
file preview endpoint, which does not exist yet — as this section
already stated.

## 4. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | `nagent-support::diagnostics` + `local_exec` envelope field + unit/integration tests | S–M | none |
| 2 | project-map detector (pure, keyed per project root = each `git/<dest>`) + cache (migration `0033`) + `GET …/project-map?repo=<dest>` + `GET …/project-maps` + injection into run `UserContext` | M | none |
| 3 | run-view `file:line` deep links | S | landed run events, file preview |
| 4 | docs (`docs/integrations/local-exec.md` envelope fields, `docs/integrations/sandboxes.md` project-map endpoint, `docs/architecture.md`) + e2e | S | all |

## 5. Invariants (never regress)

- The allowlist gate is absolute: detection never adds an allowed
  command, never adds a root, never touches `git_write_verbs`; a
  suggested-but-not-allowed command is flagged `not_allowed`
  (fail-closed, roadmap §6).
- `local_exec` output stays untrusted: fence-wrapped for the LLM,
  capped, `redact_argv` unchanged; diagnostics are parsed from that
  same untrusted text and stay inside the envelope (AGENTS.md §6).
- Every route/repo stays `for_user`-scoped; the project-map root is
  re-validated against the canonical `base_dir` (symlink containment,
  `sandboxes/mod.rs:121-141`); cross-user → 404.
- No credential in the map, events, or logs (a `Cargo.toml` can
  embed URLs — stored as-is, it is repo content, not a secret; never
  log env). Paths in the map/envelope (`project_root`, `cwd`,
  diagnostic `file`) are the user's own sandbox paths — not
  credentials: returnable to that user, never logged with env, never
  visible cross-user (404).
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); runtime `sqlx::query` only; English-only (§1);
  docs synced in the same commit (§5); e2e suites stay green.

## 6. Open questions

1. Cache in DB (migration `0033`) vs in-memory `ttl_map`? (Recommend:
   DB — survives restarts, auditable, and `nagent-db` already has the
   pair pattern.)
2. Project map injected into every run's `UserContext` prompt block,
   or only exposed via the endpoint and `local_fs` reads? (Recommend:
   both — small JSON block, fenced as repo-derived data.)
3. Ecosystem coverage beyond Rust/JS-TS/Go/Python in v1 (Make-only,
   CMake)? (Recommend: generic fallback `make` targets if a Makefile
   exists, marked `not_allowed` unless allowlisted.)
4. Should `file:line` diagnostics also be extracted from GitHub CI
   logs (`get_job_log`) for the run CI summary gate? (Recommend: yes, reuse
   the same parser — same untrusted-input rules.)
5. Monorepo with several ecosystems in **one** clone (Cargo
   workspace + `frontend/package.json`): root manifests + workspace
   members in v1, one-level subdir scan later — or scan
   `frontend/`, `web/`, `services/*` from day one? (Recommend:
   workspace members only in v1.)
6. Run touching several repos at once: inject all repo maps (capped
   at 10) or only the task's bound repo? (Recommend: all, capped — a
   blueprint may legitimately cross repos.)

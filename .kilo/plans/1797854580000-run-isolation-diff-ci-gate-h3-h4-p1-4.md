# H3 + H4 — run isolation (worktree per run), diff endpoints + Diff tab + patch export, user-CI gate

Status: **phases 1-2 shipped** (2026-12-21, diff endpoints + Diff UI +
patch export, per-repo routes — see the correction note in §1), phases
3-5 (worktree isolation, CI gate, remaining docs/e2e) **not started**.
Original plan written 2026-12-21, anchors verified against HEAD
`8aec18c`. Source: roadmap `1796658886857` §8 item **P1-4** (H3 + H4
of §5, plus the two decisions recorded at the top of the roadmap on
2026-12-21): "safety + reviewable patch before the human push; green
before anything lands on user repos", effort M–L.

Goal: (H3) every blueprint run that mutates a repo executes in an
isolated `git worktree` of the sandbox clone instead of the working
copy itself, and the patch is a first-class artifact reviewable in the
UI before the human push; (H4) the run reports the user's CI state
(local checks via `local_exec` + GitHub workflow runs/logs) so
"green" is machine-checked before anything is proposed.

## 0. Measured today (why this plan exists)

- **No isolation**: runs execute inside the sandbox root directly —
  `RunCtx.sandbox_root` (`crates/nagent-blueprints/src/runtime.rs:57`)
  is threaded from `execute_run`
  (`crates/nagent-server/src/blueprints/routes.rs:519`) into the
  per-run `UserContext`. `grep worktree` over `crates/`: zero hits.
- **No diff surface**: sandbox routes are only
  `/api/sandboxes`, `/:id`, `/:id/clone`, `/:id/repos`, session binding
  (`sandboxes/routes.rs:588-609`); run routes have no diff endpoint
  (`blueprints/routes.rs:1466-1490`). The 2026-12-21 decision fixes
  the contract: `GET /api/blueprints/:name/runs/:run_id/diff` and
  `GET /api/sandboxes/:id/diff?base=…` — capped JSON file list +
  hunks, HTML-escaped rendering, plus a patch export download.
- **Git writes are local-only**: `local_exec` restricts git to
  read-only verbs plus the operator-granted
  `ALLOWABLE_GIT_WRITE_VERBS` (`crates/nagent-agents/src/agents/local_exec.rs:14-20,231,284-296,1176,1208`);
  `push`/`fetch`/`pull`/`remote` are rejected outright. Server-side
  worktree add/remove must obey the same rule: local history only,
  never a remote verb, never a credential in argv/env/logs (the
  clone's askpass guard in `sandboxes/clone.rs` is the precedent,
  AGENTS.md §6).
- **CI read tools landed**: `github_list_workflow_runs`
  (`nagent-agents/src/agents/github/list_workflow_runs.rs`) and
  `github_get_job_log` (`get_job_log.rs`); local checks go through
  `local_exec` (`DEV_LOOP_ALLOWED_COMMANDS`).
- Sandbox roots: `<base_dir>/<user_id>/<sandbox_id>` with
  canonicalize-and-containment checks
  (`sandboxes/mod.rs:5-8,121-141,159-163`); `ResolvedSandbox { root,
  write, exec_ }` (`mod.rs:278-306`); repos cloned under
  `<root>/git/<dest>` (`clone.rs`, `GET /api/sandboxes/:id/repos`,
  `routes.rs:600`).

## 0.1 Existing seams (verified anchors at `8aec18c`)

| Concern | Anchor |
| --- | --- |
| Run execution context | `nagent-blueprints/src/runtime.rs:48-62` `RunCtx`; `blueprints/routes.rs` `execute_run` (`:464`) + `RunCtx` build (`:519`) |
| Sandbox routes | `sandboxes/routes.rs:588-609`; handlers above |
| Sandbox model/containment | `sandboxes/mod.rs:37` `SandboxesState { base_dir }`, `:121-141` root containment, `:278` `ResolvedSandbox`, `:221` `sandbox_size` |
| Clone (askpass precedent) | `sandboxes/clone.rs` (1030 lines; temp `GIT_ASKPASS`, scrubbed env) |
| Git verb gate | `local_exec.rs:14-20` docs, `:231` git rules, `:284-296` write-verb grant, `ALLOWABLE_GIT_WRITE_VERBS` `:1176,1208` |
| CI tools | `nagent-agents/src/agents/github/list_workflow_runs.rs`, `get_job_log.rs` |
| Run view / sandboxes UI | `static/blueprint-run-view.js`, `static/blueprint-run.js`, `static/sandboxes-view.js` |
| UI checklist | AGENTS.md §8 (mode/mount-point/`[hidden]` traps) |
| Docs | `docs/integrations/sandboxes.md`, `docs/architecture.md` (~`:100,147`), `docs/blueprints.md` |

## 1. Phase 1 — diff endpoints (before any isolation) — SHIPPED 2026-12-21

> **Correction vs the original plan text (multi-repo sandboxes):**
> a sandbox holds **several** git clones under `<root>/git/<dest>`
> (one per `POST /api/sandboxes/:id/clone`), not "the single clone".
> The shipped routes are therefore **per-repo**, and the run endpoint
> takes an explicit `?repo=<dest>` when the run's sandbox has more
> than one.

Server-side `git diff` helpers in `sandboxes/diff.rs` (new): git is
only ever invoked with read-only verbs (`diff`, `numstat`,
`rev-parse`) and a scrubbed env (`env_clear` + `PATH`/`HOME`, same as
`clone.rs::git_read`) — never a remote verb, never a credential
(AGENTS.md §6). The diff is `git diff --no-color --no-ext-diff <base>
--` (working tree vs base — covers committed **and** uncommitted
changes), parsed into
`{ repo, base, files: [{ path, old_path?, status, added, deleted,
hunks: [{ header, lines: [{ prefix, text }] }] }], stats: { files,
added, deleted }, truncated }` (`added`/`deleted` from `--numstat`).
Caps: `MAX_DIFF_FILES=200`, `MAX_HUNKS_PER_FILE=50`,
`MAX_DIFF_BYTES=256 KiB` (JSON), `MAX_PATCH_BYTES=1 MiB` (patch) —
over cap, truncate with `truncated: true`, never fail. `base` is
validated (no leading `-`, no whitespace/control) and verified with
`rev-parse --verify <base>^{commit}`; default base = the clone-time
commit recorded by `list_repos` (`RepoInfo.commit`), else `HEAD`.
Routes (auth, `for_user` + ownership + root containment re-check;
CSRF n/a for GET; cross-user → 404):

- `GET /api/sandboxes/:id/repos/:dest/diff?base=<ref>&format=json|patch`
  (`sandboxes/routes.rs::repo_diff_handler`).
- `GET /api/blueprints/:name/runs/:run_id/diff?repo=<dest>&base=<ref>&format=json|patch`
  (`blueprints/routes.rs::run_diff_handler`) — the run's sandbox comes
  from the new `blueprint_runs.sandbox_id` column (migration `0027`);
  run without sandbox → 400. `repo` is optional when the sandbox has
  exactly one repo, required (400 listing the dests) when it has
  several. Until H3 worktrees land, this reads the sandbox working
  tree (documented).
- `format=patch` (both) → `application/x-patch` download
  (`Content-Disposition: attachment; filename="<dest>-<base12>.patch"`),
  capped at `MAX_PATCH_BYTES`.

Rendering rule (roadmap decision): the UI HTML-escapes every line
(Vue `{{ }}` interpolation / `textContent`); the JSON API returns raw
text (it is data, not markup).

Tests: unit tests for the parser/caps in `diff.rs`;
`crates/nagent-server/tests/sandboxes_diff_e2e.rs` (auth 401, JSON
shape + stats, patch download headers/body, bad base → 400, unknown
repo → 400, cross-user → 404 with no content leak, run diff incl.
no-sandbox 400, cross-user 404, multi-repo `?repo=` requirement) with
real local git fixtures under a temp `base_dir`.

## 2. Phase 2 — Diff section in the run drawer and Sandboxes tab — SHIPPED 2026-12-21

- Run drawer (`#bp-run-drawer`, Vue mount point in `index.html`, logic
  in `blueprint-run-view.js` + `blueprint-run.js`): a Diff section
  (hidden unless the run has a diff) fed by
  `GET /api/blueprints/:name/runs/:run_id/diff` on `viewRun`, with
  per-file hunks, `status +added -deleted` per file, stats line, and a
  "Download patch" button (`format=patch`, blob download).
- Sandboxes tab (`sandboxes-view.js`): a "Diff" button per repo row
  toggling a diff panel inside the sandbox detail row (same JSON
  shape + "Download patch"), imperative DOM with `textContent` so
  every line is escaped.
- AGENTS.md §8 respected: `.bp-run-diff[hidden]` /
  `.sandbox-diff-host[hidden]` entries in `style.css`, the Diff
  section lives in the in-DOM Vue template of `#bp-run-drawer`, label
  is consistently "Diff" / "Download patch". Zero comments in
  HTML/CSS/JS.
- This is the **pre-publish review surface** for the human push
  (roadmap decisions 2026-12-21; H3/H10).

## 3. Phase 3 — H3 run isolation via `git worktree`

> **Prerequisite shipped 2026-12-21 (UI makes the sandbox mandatory):**
> when the `sandboxes` feature is on, the task form no longer offers
> "No sandbox" (save is blocked without one) and the run drawer's form
> has a required sandbox dropdown. `POST /api/blueprints/:name/run`
> accepts an explicit `sandbox_id` in the body (ownership-checked, 400
> on unknown/foreign/disabled; the chat-session header sandbox still
> wins when present), so bare runs from the Blueprints tab also get a
> sandbox — which the phase-1 run diff endpoint needs. e2e:
> `run_with_explicit_sandbox_id_attaches_it` in
> `tests/sandboxes_diff_e2e.rs`. Server-side hard enforcement for
> pre-existing sandbox-less tasks stays a phase-3 decision.
>
> **Default sandbox at user creation (same day):** every new user
> gets a `default` sandbox; all three creation paths (password
> register handler, first-admin bootstrap, `auth create-admin` CLI)
> funnel through the single choke point
> `auth::accounts::create_local_account`, which calls
> `sandboxes::provision_default_sandbox` (idempotent, failure logged
> and non-fatal) after the user row + auth event. The task/run
> forms preselect the first sandbox.
> e2e: `register_provisions_default_sandbox` in
> `tests/sandboxes_diff_e2e.rs`. No backfill for pre-existing users.

1. When a run has an attached sandbox with a git clone, create
   **per-run worktree**: `git -C <repo> worktree add --detach
   <base_dir>/<user_id>/<sandbox_id>/runs/<run_id> <base>` (or a run
   branch `nagent/run-<run_id>` when the task wants a named branch —
   the branch must stay local). The run's `UserContext.sandbox_root`
   is repointed at the worktree; `sandbox_write`/`sandbox_exec`
   unchanged. Worktrees live under the sandbox root, so the existing
   containment checks (`mod.rs:121-141`) cover them.
2. Server-side git calls only — never through `local_exec`, never a
   remote verb, no credentials (local operations need none).
3. Lifecycle: worktree removed on run delete and by `prune_runs`
   (needs the run row to remember its worktree path — add a
   `worktree` column to `blueprint_runs` in a migration `0029`, or
   derive it as `runs/<run_id>` deterministically + `worktree prune`).
4. `GET /api/blueprints/:name/runs/:run_id/diff` then runs **inside
   the run worktree** (same `git diff <base>` as shipped in phase 1 —
   working tree vs base, so it covers both committed and uncommitted
   run changes) — the patch the run produced. The diff is also stored
   as a run artifact (`patch` kind) when P0-2 artifacts land (plan
   `1797854400000`).
5. Non-git sandbox roots: v1 keeps direct execution but the run is
   flagged `isolated: false` in the run JSON; snapshot-by-copy is a
   follow-up decision (§6).
6. Product invariants stay absolute: the agent never pushes and never
   merges; harness PRs are always draft; the head branch is
   human-pushed (roadmap §5 hard rules, AGENTS.md §7 mirrored).

## 4. Phase 4 — H4 user-CI gate surface

1. Local checks: blueprint authors add `tool.local_exec` nodes
   (`cargo test`, `npm test`, …) — already possible; surface their
   exit codes + extracted diagnostics (plan `1797854520000` phase 1)
   as a `checks` summary on the run JSON.
2. GitHub CI: after the human pushes the run branch, poll
   `github_list_workflow_runs` for the head sha + `github_get_job_log`
   on failures; expose `GET /api/blueprints/:name/runs/:run_id/ci` and
   `GET /api/sandboxes/:id/repos/:dest/ci?sha=…` returning
   `{ conclusion, url, jobs: [{ name, conclusion, log_excerpt }] }`
   (log excerpt capped + redacted per AGENTS.md §6 — CI logs can
   leak env names; no secret values, `redact`-style scrub).
3. Gate semantics v1: informational on the run + a `require_green_ci`
   flag on tasks/blueprints that only affects the *optional*
   per-task `auto_create_draft_pr` (roadmap decision; the
   `github_create_pr` tool stays confirm-on-write by default).

## 5. Phasing

| Phase | Content | Effort | Status |
| --- | --- | --- | --- |
| 1 | `sandboxes/diff.rs` + per-repo diff endpoints (JSON + patch) + caps + tests | M | shipped 2026-12-21 |
| 2 | Diff section in run drawer + Sandboxes tab + patch download (AGENTS.md §8 checklist) | S–M | shipped 2026-12-21 |
| 3 | per-run worktree isolation + `blueprint_runs.worktree` (migration `0029`) + lifecycle + run diff reads the worktree + e2e with a fixture clone | M–L | not started (depends on phase 1) |
| 4 | CI summary on run/sandbox (`/ci` endpoints, local checks + workflow runs/logs, redacted excerpts) | M | not started (depends on phase 3, P1-1 diagnostics) |
| 5 | remaining docs (`docs/blueprints.md` run lifecycle) + e2e for phases 3-4 | S | not started (depends on all) |

Note: migration `0027` (`blueprint_runs.sandbox_id`) shipped with
phase 1 — it is the link the run diff endpoint uses to find the run's
sandbox; `0029` (worktree path) is still reserved for phase 3.

## 6. Invariants (never regress)

- **Never push, never merge, draft-only PRs** (product invariant,
  roadmap §5/§6; AGENTS.md §7 governs the nagent repo itself). No
  remote git verb anywhere in this plan; worktree add/remove are
  local. The head branch is human-pushed before PR creation.
- No credential in argv/env/logs/responses/diffs — the askpass guard
  pattern (`clone.rs`) is the model; diff output is capped and
  HTML-escaped in the UI; CI log excerpts scrubbed (AGENTS.md §6).
- Fail-closed containment: worktree paths must canonicalize under the
  sandbox root under the canonical `base_dir` (`mod.rs:121-141`);
  per-user scoping on every route (`for_user`, ownership checks,
  cross-user → 404); CSRF on mutations.
- Untrusted-input fences: PR diffs and CI logs fed to the LLM stay
  fence-wrapped (roadmap §3.4/§6).
- Caps everywhere: diff files/hunks/bytes, patch size, log excerpts,
  per-run wall clock, run slots.
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); runtime `sqlx::query` only; English-only (§1);
  docs synced in the same commit (§5); e2e suites green.
- UI additions follow AGENTS.md §8 (mount-point trap, `[hidden]`
  entries, one consistent label "Diff").

## 7. Open questions

1. Detached worktree vs named local branch `nagent/run-<run_id>` per
   run? (Recommend: named branch — the human push needs a branch
   name anyway; `--detach` only for read-only runs.)
2. Non-git sandbox roots: keep direct execution flagged
   `isolated: false`, or copy-snapshot? (Recommend: direct execution
   in v1, snapshot is a follow-up.)
3. Base for the diff: clone-time default branch, or a per-task
   `base` field? (Recommend: per-task optional `base`, default the
   clone's default branch recorded at clone time.)
4. Patch artifact storage: BLOB in `run_artifacts` (P0-2) vs
   regenerated on demand from the worktree? (Recommend: store at
   finish_run when the worktree still exists, cap 1 MiB; regenerate
   otherwise.)
5. May `require_green_ci` ever block *parked approval* release
   server-side, or only gate `auto_create_draft_pr`? (Recommend: only
   the latter in v1 — approvals stay human.)

# H3 + H4 — run isolation (worktree per run) + user-CI gate

Status: **phases 1-2 shipped and committed in `fa4b687`** (capped
per-repo/per-run `git diff` endpoints — JSON + patch, migration `0027`
`blueprint_runs.sandbox_id`, Diff section in the run drawer, per-repo
Diff in the Sandboxes tab) — removed from this plan. Also shipped:
sandbox required in the task/run forms when the feature is on,
`RunBody.sandbox_id` (ownership-checked), and the `default` sandbox at
user creation via the `auth::accounts::create_local_account` choke
point. What remains: **phases 3-4 below** (worktree isolation, CI
gate), not started. Source: roadmap `1796658886857` §8 item **P1-4**.

Context: sandboxes live at `<base_dir>/<user_id>/<sandbox_id>` with
canonicalize-and-containment checks (`sandboxes/mod.rs`); git clones
land under `<root>/git/<dest>` (`sandboxes/clone.rs`, askpass guard,
scrubbed env — the AGENTS.md §6 precedent); git write verbs stay
local-only, `push`/`fetch`/`pull`/`remote` rejected outright; runs
execute inside the sandbox root directly today (`RunCtx.sandbox_root`
threaded from `blueprints/routes.rs` into the per-run `UserContext`).

## 1. Phase 3 — H3 run isolation via `git worktree`

1. When a run has an attached sandbox with a git clone, create a
   **per-run worktree**: `git -C <repo> worktree add --detach
   <base_dir>/<user_id>/<sandbox_id>/runs/<run_id> <base>` (or a run
   branch `nagent/run-<run_id>` when the task wants a named branch —
   the branch must stay local). The run's `UserContext.sandbox_root`
   is repointed at the worktree; `sandbox_write`/`sandbox_exec`
   unchanged. Worktrees live under the sandbox root, so the existing
   containment checks cover them.
2. Server-side git calls only — never through `local_exec`, never a
   remote verb, no credentials (local operations need none).
3. Lifecycle: worktree removed on run delete and by `prune_runs`
   (needs the run row to remember its worktree path — add a
   `worktree` column to `blueprint_runs` in a migration `0029`, or
   derive it as `runs/<run_id>` deterministically + `worktree prune`).
4. `GET /api/blueprints/:name/runs/:run_id/diff` (shipped in phase 1)
   then runs **inside the run worktree** (same `git diff <base>` —
   working tree vs base, covering committed and uncommitted run
   changes). The diff is also stored as a run artifact (`patch` kind)
   when P0-2 artifacts land (plan `1797854400000`).
5. Non-git sandbox roots: v1 keeps direct execution but the run is
   flagged `isolated: false` in the run JSON; snapshot-by-copy is a
   follow-up decision.
6. Product invariants stay absolute: the agent never pushes and never
   merges; harness PRs are always draft; the head branch is
   human-pushed (roadmap §5 hard rules).
7. Worktree visibility + cleanup in the Sandboxes UI. Because every
   worktree lives under its sandbox root (`<root>/runs/<run_id>`),
   surface them there like repos:
   - `GET /api/sandboxes/:id/worktrees` →
     `[{ run_id, path, branch, head, size_bytes, dirty }]`. `branch` /
     `head` from local read-only git verbs (`rev-parse --abbrev-ref
     HEAD`, `rev-parse --short HEAD`); `size_bytes` from a capped
     server-side recursive walk (entry cap + best-effort, `null` when
     the walk is truncated); `dirty` from `git status --porcelain`.
     List itself capped (e.g. 100 entries), response size capped.
   - Sandboxes tab: a "Worktrees" section per sandbox (next to the
     repo list) with the human-readable size of each worktree, the
     branch/head, and a per-entry **Clear** button plus a **Clear all**
     in the sandbox menu. Clear = `DELETE /api/sandboxes/:id/worktrees/:run_id`
     → `git -C <repo> worktree remove --force <path>` then
     `git worktree prune` (same helper as the run-delete lifecycle in
     item 3, which also clears the run row's `worktree` field so
     `prune_runs` doesn't double-remove). Local-only verbs, no
     credentials, canonicalize-and-containment under the sandbox
     root, per-user `for_user` scoping, CSRF on the DELETE.
   - UI additions follow AGENTS.md §8 (mount-point trap, `[hidden]`
     CSS entries, one consistent label: "Worktrees" for the section,
     "Clear" for the action).

## 2. Phase 4 — H4 user-CI gate surface

1. Local checks: blueprint authors add `tool.local_exec` nodes
   (`cargo test`, `npm test`, …) — already possible; surface their
   exit codes + extracted diagnostics (plan `1797854520000` phase 1)
   as a `checks` summary on the run JSON.
2. GitHub CI: after the human pushes the run branch, poll
   `github_list_workflow_runs` for the head sha + `github_get_job_log`
   on failures; expose `GET /api/blueprints/:name/runs/:run_id/ci` and
   `GET /api/sandboxes/:id/repos/:dest/ci?sha=…` returning
   `{ conclusion, url, jobs: [{ name, conclusion, log_excerpt }] }`
   (log excerpt capped + redacted per AGENTS.md §6).
3. Gate semantics v1: informational on the run + a `require_green_ci`
   flag on tasks/blueprints that only affects the *optional*
   per-task `auto_create_draft_pr`; the `github_create_pr` tool stays
   confirm-on-write by default.

## 3. Phasing

| Phase | Content | Effort | Status |
| --- | --- | --- | --- |
| 3 | per-run worktree isolation + `blueprint_runs.worktree` (migration `0029`) + lifecycle + run diff reads the worktree + worktree list/size/clear UI in the Sandboxes tab (`GET/DELETE /api/sandboxes/:id/worktrees…`) + e2e with a fixture clone | M–L | not started |
| 4 | CI summary on run/sandbox (`/ci` endpoints, local checks + workflow runs/logs, redacted excerpts) | M | not started (depends on phase 3, P1-1 diagnostics) |
| 5 | remaining docs (`docs/blueprints.md` run lifecycle) + e2e for phases 3-4 | S | not started (depends on all) |

## 4. Invariants (never regress)

- **Never push, never merge, draft-only PRs** (product invariant,
  roadmap §5/§6; AGENTS.md §7 governs the nagent repo itself). No
  remote git verb anywhere in this plan; worktree add/remove are
  local. The head branch is human-pushed before PR creation.
- No credential in argv/env/logs/responses/diffs — the askpass guard
  pattern (`clone.rs`) is the model; diff output is capped and
  HTML-escaped in the UI; CI log excerpts scrubbed (AGENTS.md §6).
- Fail-closed containment: worktree paths must canonicalize under the
  sandbox root under the canonical `base_dir`; per-user scoping on
  every route (`for_user`, ownership checks, cross-user → 404); CSRF
  on mutations.
- Untrusted-input fences: PR diffs and CI logs fed to the LLM stay
  fence-wrapped.
- Caps everywhere: diff files/hunks/bytes, patch size, log excerpts,
  per-run wall clock, run slots.
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); runtime `sqlx::query` only; English-only (§1);
  docs synced in the same commit (§5); e2e suites green.
- UI additions follow AGENTS.md §8 (mount-point trap, `[hidden]`
  entries, one consistent label).

## 5. Open questions

1. Detached worktree vs named local branch `nagent/run-<run_id>` per
   run? (Recommend: named branch — the human push needs a branch
   name anyway; `--detach` only for read-only runs.)
2. Non-git sandbox roots: keep direct execution flagged
   `isolated: false`, or copy-snapshot? (Recommend: direct execution
   in v1.)
3. Base for the diff: clone-time default branch, or a per-task
   `base` field? (Recommend: per-task optional `base`, default the
   clone's default branch recorded at clone time.)
4. Patch artifact storage: BLOB in `run_artifacts` (P0-2) vs
   regenerated on demand from the worktree? (Recommend: store at
   finish_run when the worktree still exists, cap 1 MiB.)
5. May `require_green_ci` ever block *parked approval* release
   server-side, or only gate `auto_create_draft_pr`? (Recommend: only
   the latter in v1 — approvals stay human.)
6. Worktree size in the Sandboxes UI: compute on every sandbox view,
   or cache with a TTL / compute lazily behind a "show sizes" toggle?
   (Recommend: computed on demand when the sandbox detail loads, with
   the per-walk entry cap from item 7 and a short in-memory TTL; a
   worktree can be hundreds of MiB and the walk must never block the
   list route past its cap.)

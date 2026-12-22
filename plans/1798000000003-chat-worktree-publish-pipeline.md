# Plan — Chat-worktree publish pipeline (squash → rebase → push → draft PR)

> Status: implemented 2026-12-22. Plan ID `1798000000003-chat-worktree-publish-pipeline`.
> Goal: close the workflow gap between "the chat session worked in its worktree" and
> "a reviewable PR exists" — deterministically, with the LLM involved only when a
> step parks (rebase conflict).

---

## Problem

A chat-session worktree accumulates per-turn checkpoint commits
(`nagent-checkpoint: round N`) plus uncommitted changes. The diff
drawer offered a "Commit…" button that only added one more LOCAL
commit — no squash, no push, no PR — and the branch lived in the
sandbox clone, invisible from the user's main checkout. The path to a
PR was entirely manual.

## Design decisions

- **Deterministic pipeline, LLM on the failure path only.** The
  server runs a fixed step sequence (squash → rebase → push → PR).
  The chat/LLM intervenes only when the rebase parks on a conflict:
  it resolves the files in the worktree, then the user clicks Resume.
- **Push posture = the clone/pull posture.** The push happens only on
  the user's explicit Publish click, with the caller's vault token
  riding the clone askpass posture (GIT_ASKPASS in a 0700 temp dir,
  scrubbed env and streams). This is the product acting for the user
  at their request — same as the clone route and the destructive pull
  route — not the chat agent pushing. The origin must parse through
  `clone::parse_repo_spec` (https, no embedded credentials, host in
  `[sandboxes.git].clone_hosts`): the allow-list is the control that
  keeps the vault token away from arbitrary hosts. Everything fails
  closed before the first mutation, with manual-push guidance.
- **Draft PR only** (`draft: true` hardcoded) — the §9.3 ceiling
  ("a human merges") stays true by construction, like
  `github_create_pr`.
- **Squash target = merge-base with the fresh upstream tip**, not the
  stored creation commit: re-running a publish after a successful one
  stays idempotent (the merge-base advances with the rebase).
- **Backup ref** `refs/nagent/pre-publish/<session_id>` keeps the
  pre-squash HEAD (checkpoints included) reachable.
- **Stateless server**: the parked state lives in git itself (stopped
  rebase + backup ref); Resume re-verifies everything locally before
  the network steps. No migration, no new config knob.

## Steps

1. `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish`
   body `{message, pr_title?, pr_body?, branch?, account?}`:
   validate → resolve worktree (ownership + write capability) →
   refuse when a rebase is already in progress → resolve origin +
   vault token + default branch (fail closed) → fetch → squash
   (backup ref, `reset --soft <merge-base>`, `add -A`, one commit
   with the caller identity) → rebase onto
   `refs/remotes/origin/<default_branch>` → on conflict answer
   `status: "conflict"` + file list; else push (optional branch
   rename) → create the draft PR → `status: "published"` + PR link.
2. `POST …/publish/resume` body `{pr_title, pr_body?, branch?,
   account?}`: require the backup ref (a publish is parked) →
   still-conflicted → 409; stopped but resolved → `rebase --continue`
   (`core.editor=true`); no rebase → clean tree + HEAD containing
   the upstream tip (an aborted rebase is never pushed) → push + PR.
3. UI: "Publish…" button in the chat-worktree diff drawer
   (`sandboxes-view.js`) opening a dialog (commit message, optional
   branch / PR title / PR body). On `conflict`: file list + "Copy
   chat prompt" (a ready-to-paste instruction for the chat session) +
   "Resume". On `published`: the PR link.
4. Audit kinds: `sandbox_chat_worktree_publish_ok` / `_conflict` /
   `_failed`, `sandbox_chat_worktree_publish_resume_ok` / `_conflict`
   / `_failed`.

## Refactor shared with sync

`pull.rs` exposes `run_git` / `run_git_local` as `pub(crate)` and the
rebase tail of `sync_worktree` is extracted into `rebase_onto` +
`rebase_in_progress` + `unmerged_files`, reused by the publish
pipeline. `rebase_in_progress` now resolves the `--git-path`
answer against the worktree dir (git answers cwd-relative for plain
repos, absolute for linked worktrees) — a latent bug the new unit
tests caught on plain-repo fixtures.

## Tests

- `sandboxes::publish` unit tests: validation helpers + the local
  phase with real git fixtures (squash collapses N checkpoints into
  one commit with the caller identity, backup ref, rebase onto the
  advanced upstream, idempotent re-run; conflict parks with the file
  list and the chat-style resolution completes; nothing-to-publish
  refused).
- `tests/sandboxes_publish_e2e.rs`: fail-closed without origin (no
  mutation), input validation, rebase-in-progress guard (409),
  cross-user 404, resume without a parked publish (409), resume
  while conflicts remain (409).
- The network happy path (fetch/push/PR against a real host) is not
  automated — same posture as the clone route's `#[ignore]`d happy
  path.

## Docs

`docs/integrations/sandboxes.md` (Publish pipeline section),
`docs/architecture.md` (mount_sandboxes bullet), routes.rs module
doc — synced per AGENTS.md §5. No new configuration parameter.

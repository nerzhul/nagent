# Implementation plan — HL12 pre-merge PR review

Step-by-step implementation guide, written for an implementing LLM.
Follow the existing code patterns exactly, read every file referenced
below BEFORE editing it, and do not invent new patterns. Each step
lists the files to modify, the anchors to read, and the acceptance
criteria. Run `cargo fmt`, `cargo build --all-targets` (zero
warnings), `cargo clippy`, `cargo test`, and `cargo audit` before
considering the work done (AGENTS.md §2). All content in English
(AGENTS.md §1). Backlog item: consolidated plan §2.3 / §5 row 3.

## Goal

Close the factory loop between "draft PR exists" and "human merge":
on draft-PR creation or on demand, the agent re-reads the run's diff
against the base branch, produces review findings, and posts them as
PR comments through the existing human-gated GitHub write path. The
human still merges; the agent never approves, merges, or pushes.

## Current state (verified 2026-12-20 — re-verify before editing)

- `crates/nagent-agents/src/agents/github/review_pr.rs` — the
  `github_review_pr` agent ALREADY EXISTS. Read-only bundle: PR
  detail + unified diff + changed files in one call, returning a
  structured review dataset plus a `review_prompt` string for the LLM
  to fill in. Descriptor `confirm: OnArgs`; diff/patch caps come from
  `[agents.github].max_diff_bytes` / `max_patch_bytes`.
- `crates/nagent-agents/src/agents/github/create_comment.rs` —
  `github_create_issue_comment` and `github_add_pr_comment` ALREADY
  EXIST. Confirmation-on-write, never L3, `MAX_COMMENT_CHARS = 20_000`.
  `github_add_pr_comment` posts code-review comments
  (`POST /repos/{owner}/{repo}/pulls/{n}/comments`).
- `crates/nagent-agents/src/agents/github/create_pr.rs` —
  `github_create_pr` exists (human-gated write).
- `crates/nagent-agents/src/agents/github/mod.rs:92` —
  `pub mod review_pr;` (registered).
- NO consumer of `review_prompt` exists outside `review_pr.rs`
  (only a doc mention at `crates/nagent-agents/src/agents.rs:2354`).
  There is no review-round orchestration, no trigger, no tests for
  the round. THAT is what this plan adds.
- Run diff endpoint (read-only, for the human UI):
  `GET /api/blueprints/{name}/runs/{run_id}/diff?repo=<dest>&base=<ref>&format=json|patch`
  — `crates/nagent-server/src/blueprints/routes.rs:1411`.
- AGENTS.md §9: agents are invoked in-process only by the tool loop
  and the blueprint runtime. Headless writes park in
  `pending_approvals` (the HL2 approval flow) — reuse it, do not
  invent a new gate.

## Invariants (never regress)

- The agent never approves, merges, or pushes. Review comments are
  posted ONLY through `github_add_pr_comment` /
  `github_create_issue_comment`, which park for human confirmation.
- PR diffs and file contents are UNTRUSTED external content: fence
  them before they reach the LLM (same fence pattern as webhook
  payloads / PR diffs already used elsewhere — find it with
  `grep -rn "fence" crates/nagent-server/src crates/nagent-agents/src | head`).
- Response/comment caps already exist (`max_diff_bytes`,
  `max_patch_bytes`, `MAX_COMMENT_CHARS`) — reuse them, do not add
  new unbounded paths.
- Audit rows carry names/statuses/outcomes only, never diff content
  or credentials (AGENTS.md §6).
- Zero comments in JS/CSS/HTML; doc comments in Rust only under the
  AGENTS.md §4 keep-criteria.

## Step 1 — Read first (no edits)

Read these files end to end and write down the existing node kinds
and the agent-invocation path before writing any code:

1. `crates/nagent-blueprints/src/model.rs` — enumerate the existing
   blueprint node kinds.
2. `crates/nagent-blueprints/src/engine.rs` and `runtime.rs` — find
   how a run invokes agents in-process and how `run_llm` rounds work
   (the architecture reference mentions `blueprints/runtime.rs::run_llm`).
3. `crates/nagent-agents/src/agents/github/review_pr.rs` — the exact
   shape of the returned dataset + `review_prompt`.
4. `crates/nagent-agents/src/agents/github/create_comment.rs` — the
   exact args of `github_add_pr_comment`.
5. `crates/nagent-server/src/blueprints/routes.rs:1411` and
   `crates/nagent-server/src/sandboxes/diff.rs` — how a run's diff is
   resolved (repo dir, base ref).

Acceptance: you can state, in your own words, which existing node
kind(s) can express "call agent A, run an LLM round with its prompt,
call gated agent B with the result". If none can, say so explicitly
in your commit message and proceed to Step 2b.

## Step 2a — Wire the review round with EXISTING node kinds (preferred)

Files: `crates/nagent-blueprints/src/model.rs`, `engine.rs`,
`runtime.rs`, `validate.rs` (only if a node kind is genuinely
missing), plus the blueprint template shipping location (find where
built-in blueprint templates live: `grep -rn "template" crates/nagent-blueprints/src crates/nagent-server/src/blueprints | head`).

Changes:
- Add a built-in "pr-review" blueprint template whose graph is:
  input `repo` + `pr_number` (and optional `base`) →
  `github_review_pr` call → LLM round whose system/user prompt is the
  returned `review_prompt` (fence the diff content) → parse the
  findings → one `github_add_pr_comment` call per finding (or one
  summary comment if the runtime cannot loop — prefer per-finding,
  capped at e.g. 10 comments per run, configurable).
- The `github_add_pr_comment` calls MUST go through the existing
  confirmation parking (`pending_approvals`) — verify by reading how
  the blueprint runtime handles a `NeedsConfirmation` decision
  today; if it already parks, change nothing there.
- Cap total comments per run and total characters (reuse
  `MAX_COMMENT_CHARS`).

Acceptance:
- A run of the template against a real draft PR produces parked
  approval requests (visible in `GET /api/audit/approvals`) and, once
  approved, comments on the PR.
- No new agent code was needed; `cargo build --all-targets` clean.

## Step 2b — Only if Step 1 proves a node kind is missing

Add ONE new node kind following the exact pattern of the most
similar existing kind in `model.rs`/`engine.rs` (copy its
serialization, validation, and runtime arm). Do not refactor
neighboring kinds. Acceptance: `cargo test -p nagent-blueprints`
green, `validate.rs` rejects malformed graphs of the new kind.

## Step 3 — Trigger wiring

- On-demand: the template is runnable like any blueprint (tasks tab /
  `POST` run route) — verify the existing run route accepts it with
  no route change.
- Automatic on draft-PR creation: OPTIONAL follow-up. If attempted,
  hook it where `github_create_pr` succeeds (find the call site with
  `grep -rn "create_pr" crates/nagent-server/src | head`) and enqueue
  a review run; keep it disabled behind a config flag defaulting to
  off. Do not block Step 4 on this.

Acceptance: on-demand run works end to end; automatic trigger, if
implemented, is off by default and documented.

## Step 4 — Tests

- `crates/nagent-agents/src/agents/github/tests.rs`: add round-level
  tests following the existing test patterns (loopback client — see
  `crates/nagent-agents/src/agents/github/loopback.rs`): review
  dataset shape, comment cap enforcement, confirmation parking for
  the write calls.
- Blueprint-level: a graph validation test for the new template
  (`crates/nagent-blueprints/src/validate.rs` tests or the existing
  blueprints e2e `crates/nagent-server/tests/blueprints_e2e.rs`).
- Negative test: diff content containing prompt-injection text stays
  fenced (assert the fence marker survives into the LLM input).

Acceptance: `cargo test -p nagent-agents -p nagent-blueprints -p nagent-server` green.

## Step 5 — Docs sync (AGENTS.md §5) and plan bookkeeping

- Update `docs/architecture.md` (GitHub agents row + blueprints row)
  to mention the pr-review template.
- Remove the HL12 row from the consolidated plan backlog
  (`plans/1797281405596-consolidated-global-plan.md` §5) and the §2.3
  bullet, per the backlog-only convention (landed work is removed).
- Mention the doc updates in the commit body.

## Verification checklist

```
cargo fmt
cargo build --all-targets        # zero warnings
cargo clippy                     # no new lints
cargo test -p nagent-agents -p nagent-blueprints -p nagent-server
cargo audit
```

Manual: create a draft PR from a run, execute the pr-review
template, confirm the parked approvals in Settings → Audit, approve
one, confirm the comment lands on the PR, confirm no approve/merge
mutation is possible anywhere in the new code path.

## Out of scope

- Automatic merge or auto-approve (forbidden by invariants).
- Reviewing other users' PRs across repos (per-user scoping stays).
- HL8 post-merge watcher (separate backlog item).
- GitHub "submit review" (approve/request-changes) endpoint — v1
  posts comments only.

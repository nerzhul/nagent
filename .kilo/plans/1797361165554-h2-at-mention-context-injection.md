# Plan — H6 remaining flagged options + deferred decision (ex-H2 plan)

> **Status 2026-12-16:** H2 (@-mention context injection, commit
> `df392bd`) and the H6 subtask-isolation pickup (`task_spawn`) have
> landed. Per the backlog-only convention their records are pruned
> from this file — the code, the tests and `docs/architecture.md` are
> the record; the originals stay in the git history. What remains
> here is forward-looking only: the unlanded H6 options (§1) and the
> deferred decision (§2).
>
> Scope: consolidated global plan `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §2.1 (IDs from the annex of plan `1797985400000`
> `reasoning-controls-harness-queue-edit`, recovered from git history
> `6f7d125^`).

## 1. H6 — remaining flagged options

Per consolidated §2.1, browser automation stays flagged until the
operator picks it up:

| Option | What picking it up means | Cheapest path in this codebase |
| --- | --- | --- |
| Browser automation | a `browser_action` tool (navigate / snapshot / click / type / screenshot) with a verify loop after writes; session-scoped browser lifecycle; egress allowlist per session | `headless_chrome` (CDP) sidecar or in-proc — the single-binary topology rules out a Node/Playwright dependency; L-sized regardless |
| Semantic codebase index (third heavy option) | embeddings + vector store over sandbox repos; `codebase_search` tool | deferred — `local_grep` + project maps + BM25 tool search cover the cheap 80% |

**Pickup trigger:** an explicit operator decision (the consolidated
plan §2.1 H2/H6 status line is the checklist to update). Marketplace /
JetBrains / CLI parity stays out of scope (single-binary topology).

## 2. Deferred decision

- **`@code` definition lookup** (deferred — no longer a consolidated
  §7 slot; this record is the decision of record) — the LLM
  already has `local_grep` + project maps. The picker's path
  completion is deferred with it (it needs a sandbox file-listing
  route); v1 ships the kind picker + free entry only.
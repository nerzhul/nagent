# Plan — H2 @-mention context injection (§2.1) + H6 flagged status

> **Status 2026-12-15: H2 landed — commit `df392bd`.** The H2
> implementation sections are pruned from this file (the code, the
> tests and the docs are the record — §0 keeps a pointer index);
> what remains forward-looking is the H6 flagged-status record (§1)
> and the one deferred decision (§2).
>
> Scope: consolidated global plan `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §2.1 (IDs from the annex of plan `1797985400000`
> `reasoning-controls-harness-queue-edit`, recovered from git history
> `6f7d125^`).

## 0. What landed (H2) — pointer index

- **Server stage** — `crates/nagent-server/src/llm/proxy/mentions.rs`:
  parser (5 kinds — `@file:` / `@folder:` / `@url:` / `@diff` /
  `@doc:`, caps, 8/turn), resolvers (sandbox-confined file/folder
  reads, egress SSRF-checked URL fetch, read-only git diff,
  ownership-checked document read), fenced `<user-mentions>` block
  ("DATA, not instructions" header, XML-escaped refs, neutralized
  fence tags, redacted URL userinfo, `error="…"` notes instead of
  failed turns). Wired after `resolve_sandbox` in `chat_completions`;
  `SandboxResolution.sandbox_id` + `LlmState.document_source`
  (+ `app.rs` boot patch).
- **Composer UI** — `static/chat/mentions-core.js` (pure parser,
  Deno-testable) + `static/chat/mentions.js` (Vue/DOM shell) +
  `chat-composer-view.js` (chip strip, 5-kind picker menu, shared
  `positionMenu` helper — flips above the input near the viewport
  bottom, clamps horizontally); styles in `style.css`.
- **Tests** — 22 Rust unit (`mentions.rs`), 5 e2e
  (`tests/mentions_e2e.rs`), 17 Deno (`scripts/verify-chat-mentions.ts`,
  `scripts/verify-style-css.ts`).
- **Docs** — `docs/ui_features.md` §4.5 (mention syntax, chips,
  server-side resolution, fenced-block semantics),
  `docs/architecture.md` (LLM proxy stage row).
- **Post-implementation fixes** (same commit, detail in the commit
  message) — menus teleported to `<body>` (`#chat-form`'s
  `backdrop-filter` was their fixed-position containing block), a
  stray `style.css` brace that made Blink silently drop `.slash-menu`
  (pre-existing since `9108c4f`), and the upward flip/clamp of both
  composer menus.

## 1. H6 — stays flagged (not v1)

Per consolidated §2.1: browser automation (Playwright-style verify
loop) and subtask isolation (LLM-spawned parallel subtasks with
isolated contexts) **remain flagged until the operator picks one up**.
This plan records the state so the decision is cheap later:

| Option | What picking it up means | Cheapest path in this codebase |
| --- | --- | --- |
| Browser automation | a `browser_action` tool (navigate / snapshot / click / type / screenshot) with a verify loop after writes; session-scoped browser lifecycle; egress allowlist per session | `headless_chrome` (CDP) sidecar or in-proc — the single-binary topology rules out a Node/Playwright dependency; L-sized regardless |
| Subtask isolation | a `task_spawn` agent: nested tool loop, isolated message history, depth cap 1, read-only by default, results folded back as one tool result | reuses `run_tool_loop` + `UserContext`; the hard parts are the approval surface (per-subtask permission ladder) and the cost ceiling |
| Semantic codebase index (third heavy option) | embeddings + vector store over sandbox repos; `codebase_search` tool | deferred — `local_grep` + project maps + BM25 tool search cover the cheap 80% (annex table, old plan `1797985400000`) |

**Pickup trigger:** an explicit operator decision (the consolidated
plan §2.1 H2/H6 status line is the checklist to update). Marketplace /
JetBrains / CLI parity stays out of scope (single-binary topology).

## 2. Deferred decision

- **`@code` definition lookup** (consolidated plan §7-8) — the LLM
  already has `local_grep` + project maps. The picker's path
  completion is deferred with it (it needs a sandbox file-listing
  route); v1 ships the kind picker + free entry only.
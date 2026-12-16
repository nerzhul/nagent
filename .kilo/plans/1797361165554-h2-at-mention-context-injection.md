# Plan — H2 @-mention context injection (§2.1) + H6 flagged status

> **Status 2026-12-16: H2 landed (commit `df392bd`); H6 subtask
> isolation picked up by the operator — the scoped `task_spawn` agent
> landed (§1.1, pending operator validation/commit).** The H2
> implementation sections are pruned from this file (the code, the
> tests and the docs are the record — §0 keeps a pointer index);
> what remains forward-looking is the H6 flagged-status record
> (§1.2) and the one deferred decision (§2).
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

## 1. H6 — status

Per consolidated §2.1, H6 carried three heavy options. Status
2026-12-16:

### 1.1 Subtask isolation — picked up, `task_spawn` landed (scoped v1)

The operator picked this up on 2026-12-16, at the §7-18 recommended
ceiling (read-only only). What landed:

- **Agent** — `crates/nagent-server/src/agents/task_spawn.rs`:
  `task_spawn` runs ONE nested **read-only** tool loop in an isolated
  message history — the parent conversation never leaks into the
  subtask — and folds the final report back as ONE tool result
  fenced `<untrusted_input source="task_spawn">` (data, not
  instructions).
- **Read-only surface** — `SUBTASK_READ_ONLY_TOOLS`
  (`nagent-llm/src/prompt.rs`): a `PLAN_MODE_TOOLS` fork minus
  `todo_write` (the todo store is keyed `(user, session)` — the
  subtask inherits the parent's session and must not overwrite its
  checklist). `task_spawn` is absent from the set, so the **depth cap
  of 1 is structural**; enforced the same two ways as Plan mode
  (advertise + dispatch gate).
- **Runner** — `crates/nagent-server/src/llm/subtask.rs`
  (`UpstreamRunner` implements the new `SubtaskLlmSource` trait over
  the caller's resolved upstream — same provider/model/key as the
  parent turn; non-streaming, mirroring the compaction-summarizer
  precedent including the Anthropic wire translation). Attached
  per-request through `UserContext` (the `SecretSource` pattern) in
  both the tool loop and the approval intercept, so an approved spawn
  runs the same nested loop as an in-loop one.
- **Rails** — the spawn always parks for per-call approval (no
  session or permanent override — every spawn burns nested LLM
  budget); hard caps: 8 nested rounds, 300 s wall clock, 4 000-char
  task, 6 000-char tool results; a read-only agent that gates on its
  args (e.g. `web_fetch`'s host allowlist) turns the gate into a tool
  error, never a park (the parent turn is blocked on the result —
  parking would deadlock it).
- **Tests** — 10 unit (`task_spawn.rs`: schema, confirmation policy,
  structural depth cap, isolated-history happy path, out-of-set
  rejection, gate→error, round cap, truncation) + 1 e2e
  (`tests/task_spawn_e2e.rs`: park → `[APPROVE:]` → isolated nested
  loop against the resolved upstream → fenced report spliced into the
  parent history → parent continues; sentinel never reaches the
  upstream).
- **Docs** — `docs/architecture.md` (tool table row + proxy stage
  list + crate-split note).
- **Deferred from the full H6 vision** (recorded so the decision
  stays cheap): the per-subtask permission ladder for write tools
  (v1 ships read-only only — §7-18's recommended ceiling) and
  parallel subtask fan-out (v1 spawns one subtask per call,
  sequentially). The approval-surface hard part the original row
  flagged is handled by construction: a subtask can never park
  (gates become tool errors), so the permission ladder question only
  reopens if write tools ever join the surface.

### 1.2 Still flagged

| Option | What picking it up means | Cheapest path in this codebase |
| --- | --- | --- |
| Browser automation | a `browser_action` tool (navigate / snapshot / click / type / screenshot) with a verify loop after writes; session-scoped browser lifecycle; egress allowlist per session | `headless_chrome` (CDP) sidecar or in-proc — the single-binary topology rules out a Node/Playwright dependency; L-sized regardless |
| Semantic codebase index (third heavy option) | embeddings + vector store over sandbox repos; `codebase_search` tool | deferred — `local_grep` + project maps + BM25 tool search cover the cheap 80% (annex table, old plan `1797985400000`) |

**Pickup trigger (remaining options):** an explicit operator decision
(the consolidated plan §2.1 H2/H6 status line is the checklist to
update). Marketplace / JetBrains / CLI parity stays out of scope
(single-binary topology).

## 2. Deferred decision

- **`@code` definition lookup** (consolidated plan §7-8) — the LLM
  already has `local_grep` + project maps. The picker's path
  completion is deferred with it (it needs a sandbox file-listing
  route); v1 ships the kind picker + free entry only.
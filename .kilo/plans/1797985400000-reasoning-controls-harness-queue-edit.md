# Plan — reasoning controls, Kilo-Code-inspired dev harness, editable queue

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §1.1 (R survivors) and §2.1 (H2/H6/H7), 2026-12-14. The R workstream
> is closed, H1/H3/H4/H5 and Q1 have landed, and the remaining work
> items live in the consolidated plan. This annex retains the two
> baseline records the harness work keeps referring back to: the
> context-management inventory and the Kilo Code comparison table. The
> full original is in the git history.

## Context management — what exists (harness comparison base)

- `estimate_prompt_tokens` + `Budget` (`context_budget.rs`),
  `auto_compact` with `max_compactions_per_turn`, reactive compaction
  after a 400 (`tool_loop.rs:483-507`), `compacted_messages` /
  `shrink_history` / `messages_to_summarize` (`1470480`), manual
  one-shot compaction: `POST /v1/chat/session/:sid/compact` +
  `chat/context-pill.js` UI with `suggest_compact` + `context_compacted`
  SSE event (`stream.js:260`), `summarize_client_tool_history` (P0-1,
  `1f72721`), `llm_visible_tool_content` summarization
  (`tool_output.rs`), client tool-history cap (`1f72721`),
  `context_usage_in_ui` (`3fc83c6`).
- Tool loop: `max_rounds` + `max_auto_continues`, `idle_timeout`,
  reasoning-truncation recovery.
- Sandboxes: project maps (H2, `0033`), diagnostics (H1), `local_fs`
  tools (`local_read_file` line windows, `local_grep` with context,
  `local_edit_file` targeted string replacement, `local_find`,
  `local_list_files`), `local_exec` with `DEV_LOOP_ALLOWED_COMMANDS` +
  `git_write_verbs` + 16 KiB head/tail output caps, run worktrees +
  per-run CI (`0030`), chat-session worktrees (W1, landed 2026-12-14
  in `a5ab696` — `local_git_worktree` tool, `<root>/worktrees/
  <session>`, migration `0035`; spec file deleted).

## Kilo Code comparison (repo reviewed 2026-12-14)

Kilo Code = open-source coding agent for VS Code / JetBrains / CLI
(MIT; CLI forked from OpenCode). README-verified surface: 500+ models
with **mid-task switching**, specialized agents (Code / Plan / Ask /
Debug + custom), **self-checking** (reviews and corrects its own work),
terminal + browser control, marketplace (agents, skills, MCP servers,
plugins), autonomous `--auto` mode for CI/CD. First-hand knowledge of
the harness (running inside it) adds:

- **Context**: automatic condensing at a threshold with a summary
  prompt (not only reactive-after-400); persistent context-window
  percentage indicator; **@-mentions** (`@file`, `@folder`, `@url`,
  `@code`, `@docs`, `@git-changes`, `@terminal`) for precise
  user-controlled context injection; codebase indexing (vector search)
  for large repos; **checkpoints** (shadow-git snapshots) with
  per-task restore.
- **Tooling**: structured edit tools (search/replace diff blocks
  instead of whole-file rewrites), `list_code_definition_names`,
  `codebase_index` (semantic), `browser_action` (Playwright E2E
  verification), `execute_command` with output truncation + problem
  detection, `task_progress` (visible todo state),
  `plan_mode_respond` (Plan/Act separation, read-only enforcement in
  Plan mode), subtasks (`new_task`, isolated context), per-mode tool
  restrictions + auto-approve rules, rules files
  (`.kilocode/rules/*.md`) glob-injected per mode/workspace.
- **Map to nagent** — what already covers it vs the real gaps:

| Kilo Code capability | nagent today | Gap |
| --- | --- | --- |
| auto condensing + budget indicator | `auto_compact` + reactive-after-400 + manual `/compact` + context pill (`suggest_compact`) + **proactive threshold + pre-send gate (H1, landed)** | covered |
| mid-task model switching | model combo (per-send model pick) | covered |
| terminal allow/deny + auto-approve | `DEV_LOOP_ALLOWED_COMMANDS`, `git_write_verbs`, permission ladder L0–L3 | covered |
| skills / rules files | skills (per-user runbooks, prompt-block injection) + **AGENTS.md auto-injection per attached sandbox (H5, landed)** | covered |
| run/checkpoint isolation | run worktrees + `git pull`-back; W1 chat worktrees; **per-turn checkpoints + restore (H3, landed)** | covered |
| Plan/Act modes | permission ladder + **Plan/Apply per-session mode, read-only toolset (H4, landed)** | covered |
| diff-based edits | `local_edit_file` (targeted string replacement) | covered |
| task progress list | `todo_write` per-session checklist + chat popover (P1-8, landed `36498c2`/`775f23f`/`00e71d6`) | covered |
| @-mention context injection | attachments + documents drawer | gap = **@-mentions in the composer** (H2) |
| codebase semantic index | `local_grep` + project maps + BM25 tool search | optional gap (heavy) — deferred |
| browser automation | none (`web_fetch` only) | heavy — deferred (flagged, not v1) |
| subtask isolation (LLM-spawned) | blueprints (static graphs, wave concurrency) | heavy — deferred (flagged, not v1) |
| self-check loop | `[sandboxes] verify_command` post-write hook (H7, landed `e18b86f`) | covered |
| reasoning display + control | Think selector, capability hints, persisted trace (R round) | covered (only Anthropic signature re-send deferred) |
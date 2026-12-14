# nagent roadmap — product/UX, architecture, autonomy, dev harness

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> (2026-12-14) — the backlog, harness items (HL1–HL5), autonomy work,
> invariants and open decisions all live there. This annex retains the
> measured baseline records (surface, measured state, findings, trust
> model) that the next re-audit will need as comparison points. The full
> original is in the git history.

## Product & UX — surface today (measured 2026-12-11)

- SPA, no build step: vendored Vue 3.5.47 ESM, hash router, **9 modes**
  (welcome, transcript, discussion, tasks, blueprints, settings,
  stories, prs, sandboxes); ~21.4k LOC first-party JS, 8.8k LOC CSS,
  1.9k-line `index.html` with 62 `<script>` tags, 23 `*-view.js`
  components, reactive `store.js` plus a legacy `window.__nagent*`
  bridge (51 files touching it).
- Panels: Welcome (2 count cards only), Transcript (voice STT),
  Discussion (chat: sessions, slash commands, attachments, streaming,
  approval cards, fork/export), Tasks, Blueprints (SVG editor + run
  view), Settings (privacy/llm/integrations/mcp/tools/skills +
  export/import), Stories, PRs, Sandboxes, chat drawers, auth portal,
  voice (external voice service, JWT). Documents exist only as a chat
  drawer.
- Integrations: GitHub (22 read-only + 4 write tools + PR dashboard),
  Shortcut (13 agents + Stories), CalDAV, email (`email_send`
  always-ask + allowlist), X, MCP (operator + per-user), memory (4
  tools + settings), local_fs/local_exec (sandboxed), web/misc. Tool
  surface uses progressive disclosure (`search_tools` + BM25).

## Product & UX — open pain points

1. **Context leak on every turn (mostly fixed):** the client stores full
   tool output in history (`chat/tools.js`) and `toWireMessages`
   (`chat-fork-core.js`) re-sends `role:"tool"` content each turn; the
   proxy now caps oversized client-sent tool messages server-side
   (`summarize_client_tool_history`, P0-1 done). Residual: the client
   still re-sends everything under the cap, and the durable fix is the
   L7 server-side rebuild.
2. Sibling tool calls of a gated round are dropped without any UI
   signal (the tool loop parks on the first gated call and leaves the
   loop); the transcript does not mark them as dropped.
3. Mobile patchwork remains outside Tasks/Blueprints: wrapping tab bar,
   no drawer, no `visualViewport`, hover-only actions.
4. Theme is tracked twice (`store.ui.theme` mirroring
   `window.__nagentTheme`); CalDAV/email/X have no dashboard; settings
   has no search.
5. Settings export writes preferences, integrations, blueprints and
   tasks only — schedules and skills are not covered.

## Architecture — measured state (2026-12-14)

- 11 crates, ~167k Rust LOC; **34 migration pairs** (latest
  `0034_chat_tool_events_duration`; `0035` = worktrees, `0036` = rules
  opt-out since landed);
  ~352 runtime `sqlx::query`, 0 compile-time macros; 241 env-var names in
  `config*`; **75** `AGENT_DESCRIPTORS` entries; **26** remaining
  `#[allow(dead_code)]`.
- Release: `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes
  ~7 MB vendor JS into the binary; voice-service hard-depends on
  `whisper-rs-backend`.
- Frontend: 62 eager `<script>` tags; no root `deno.json`, no
  `vendor/MANIFEST.json`, no layering test.
- God functions: `llm/proxy.rs` 1532 LOC with `chat_completions` at
  `proxy.rs:86`; `llm/tool_loop.rs` ~1.9k LOC with `run_tool_loop`
  taking 25 positional parameters.
- `local_fs` since `ddf4364`: one shared DFS walker with `.git` /
  build-dir / `.gitignore` skips (`detect_project_dirs`), grep context
  lines, `local_read_file` line window, `local_exec` head+tail on
  over-cap output (16 KiB tail, `LOCAL_EXEC_OUTPUT_TAIL_BYTES`);
  `local-exec-agent` + `local-write-agent` are now in `all-agents`.

## Architecture — findings

- Duplication: `egress_config_for` still defined in 5 agent files
  (partly factored into `egress_util`); github/shortcut client
  skeletons; config mirrors in `config/agents.rs` (1.9k LOC)
  duplicating `nagent-agents` structs.
- Policy implemented in code, not data: 96 `requires_confirmation` + 67
  `untrusted_output` impls vs the descriptor table.
- Ad-hoc HTTP clients: `reqwest::Client` built inline in the github and
  shortcut crates, 8 `credentials/*` probe builders and `mcp/routes.rs`
  — timeouts/pool/UA drift between call sites.
- Mega-files mixing prod and tests (`github/mod.rs`, `permission.rs`,
  `config_file.rs`).
- Whisper worker pool serializes inference behind one mutex.

## Autonomy — trust model

L0 observe → L1 preview → L2 confirm → L3 scoped autonomous grants.
Writes are never L3; `email_send` always-ask; `push` never (AGENTS.md
§7). Hard ceilings: per-run wall clock, per-user run slots, min
schedule interval, egress allowlists, sandbox roots, output caps,
secret-free audit rows. **Open:** L3 grants as per-`(user, task, tool,
arg-pattern)` scope rows on `tool_permissions` — the git-write grant is
still per-operator only. First concrete use case: the per-task
`auto_create_draft_pr` option (consolidated plan §2.3 HL1/HL2).
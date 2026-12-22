# nagent — Architecture

This document describes the architectural breakdown of the `nagent`
workspace. It is **descriptive, not a tutorial**: it maps the
codebase into the three primary subsystems (API, agents, tools)
and explains how they interact at runtime, with concrete file
references.

It is the canonical reference for "where does this code live?" and
"what is this crate responsible for?". New contributors must read
it before working on the codebase (see `AGENTS.md` §"Required
reading"); reviewers must update it whenever the breakdown changes
(see `AGENTS.md` §5 — Documentation Sync).

## Workspace layout

The workspace has ten crates, listed under `Cargo.toml`
`[workspace.members]` in dependency order:

| Crate | Role | Layer |
| --- | --- | --- |
| `crates/stt-proto` | Wire types and `postcard` codec for the WS protocol. | leaf |
| `crates/stt-core` | `WhisperBackend` trait, `whisper-rs` implementation, inference worker and queue. | infra |
| `crates/nagent-support` | Shared small types and utilities (TTL-map, bounded-blocking, the `governor`-backed rate-limit bucket maps + sweep clock in `ratelimit`, the HS256 JWT facade over `jsonwebtoken` used by the voice split) **plus the hardened HTTP egress client** (`egress` module: SSRF pre-flight, hostname allow-list, timeouts, body-size budget, and the per-host circuit breaker (AR1): N consecutive service failures — transport / DNS / 5xx, never a 4xx — open the circuit for one host for a cooldown, then admit one half-open probe; the breaker registry is installed once at boot (`install_shared_circuit_breaker`) and every `EgressClient` picks it up at construction) shared by every wire client, and the **shared REST client** (`rest` module: `RestConfig` + `client()` builder and `get_json`/`request` helpers) used by the operator-configured integration endpoints (GitHub / Shortcut API, MCP, credential probes) — never the untrusted-fetch path, which stays `egress`'s exclusive job. | infra |
| `crates/nagent-llm` | Provider-facing, DB-free LLM primitives extracted out of `nagent-server/src/llm` (consolidated plan §1.2 workstream B). The P1-5 increment finished the extraction: the SSE frame parser + tool-loop event builders + `UpstreamByteStream` (`sse`), the context-budget history rewriting (`context_budget`), the provider-facing config types (`config`: `LlmConfig`, `LlmProvider`, `LlmAuthMode`, the reasoning capability map), the per-provider wire rules (`openai` generic OpenAI-compatible, `ollama` native `options.*`, `mistral` strictness, `anthropic` `/v1/messages` translation) dispatched exhaustively from `provider::adapt_request_body`, the discovered per-model capabilities registry (`capabilities`: `/v1/models` cards + in-memory TTL cache resolved discovered-first by the wire rules, the context-window resolution and the UI), the upstream client handle + shared error + response detectors (`client`), the context-window resolution (`context_window`), the privacy kill-switches (`privacy`), the clean prompt layer (`prompt`) and the non-streaming response normalizer (`response`: the visible assistant text across content shapes — string, typed parts arrays, Anthropic top-level content — plus the shape diagnostics loud failures report). What stays in `nagent-server` is what touches `AppState` / the DB / the agent registry: `proxy`, `tool_loop`, `permission`, `debug_log`, `discovered_tools`, `compaction`, `tool_output`, `subtask`, `send` (the single upstream-POST assembler — wire-format translation + request url + auth headers — that every one-shot caller routes through, plan `1797532119304` P3), `providers` (DB-backed provider catalog), `resolve` (vault/state glue) and the five `prompt` builders that name server/agent types. **Layer boundary**: may depend on `nagent-support` only among internal crates — never `nagent-server`, `nagent-db`, or `nagent-agents` (external crates like reqwest/axum/tokio are allowed) — machine-checked by `crates/nagent-server/tests/layering.rs`. | domain |
| `crates/nagent-shortcut` | Pure Shortcut REST API v3 client (`ShortcutClient`, token as a parameter, response cache, JSON projections). No LLM / agent dependency, so both `nagent-agents` (chat tools) and `nagent-server` (pure-API dashboard endpoints) share it. | domain |
| `crates/nagent-github` | Pure GitHub REST API client (`GithubClient`, PAT as a parameter, two-tier response cache — in-process L1 + persistent L2 behind the `GithubCacheStore` trait with ETag revalidation and per-account rate-limit tracking — JSON projections + the PR-dashboard aggregation). Same split as `nagent-shortcut`: shared by the `github_*` chat tools and by `nagent-server`'s pure-API PR dashboard endpoints + repo probe. | domain |
| `crates/nagent-db` | `Db` wrapper around `sqlx::Pool` plus migrations / row types shared by auth, credentials, documents, and the `github_cache` L2 table. Migrations are periodically squashed (plan 1797500000001 C1): `0001_baseline` carries the full schema as of the squash point, followed by the incremental migrations (`0002`+); pre-squash deployments are reconciled by the compatibility shim in `src/migrate.rs` (`ensure_baseline_compat`) before the migrator runs — it rewrites version 1 to the baseline, drops the superseded versions, and renumbers the surviving incrementals, failing closed when a database stopped below the squash point. | infra |
| `crates/nagent-blueprints` | Pure blueprint pipeline engine (plan 1796228370881, v2 tool nodes per plan 1796658886857 §4.2 P1-2, typed ports per plan 1797432465368): graph model (`PortType` / `PortSpec` declared ports, graph `version` stays 1), validation (DAG/ports/caps + the edge type-compatibility matrix — exact match, scalar→`text`, any→`json`, plus `text→number` which the engine parses into a JSON number at the edge — unparseable text fails the central args validator at run time; `text→bool` stays rejected at save), topological execution, `{{port}}` template rendering with the untrusted-input fence, and v2 `tool.<agent>` nodes (args templating + parked-approval events; typed edge values override the rendered args after `render_args`, untrusted text keeping its fence). Runtime primitives (LLM, external fetchers, agent registry + approval channel) are injected behind its `Runtime` trait; only `nagent-server` depends on it. | domain |
| `crates/nagent-agents` | Chat-agent subsystem (§2). Pure: no dependency on `nagent-server`, `sqlx`, or `whisper-rs`. Re-exports `nagent_support::egress` as its own `egress` module, `nagent_shortcut::ShortcutConfig` as `ShortcutAgentConfig`, and `nagent_github::GithubConfig` as `GithubAgentConfig`. The `Agent` trait carries `parameters_schema()` (LLM tool args) and, since the typed-ports plan 1797432465368, `output_schema()` (default `None`): a JSON schema whose `x-extract` JSON pointers name the blueprint node's typed output ports — the pilot agents are `github_list_prs` / `github_list_issues` (`number`) and `shortcut_search_stories` (`id`). | domain |
| `crates/nagent-tts` | TTS engines behind a plain `TtsSettings` projection: Piper (default, `tts` cargo feature) and Kokoro-82M (opt-in, `kokoro` cargo feature — plan 1797500000003), plus the mock synthesizer for tests. `TtsSettings::engine` selects the backend at boot. | infra |
| `crates/nagent-server` | The `axum` HTTP server (§1, §3). One of the two binaries in the workspace — voice-less by construction since the voice split (plan 1791998742957). | transport |
| `crates/nagent-voice-service` | The standalone STT (Whisper WebSocket `/ws`) + TTS (`/v1/audio/*`) binary (§1.4). The other binary in the workspace. Stateless; authenticates browser traffic with the HMAC JWT minted by `nagent-server`. | transport |

Dependency direction is strictly top-down: `nagent-server` and
`nagent-voice-service` are the only binaries; `nagent-server` pulls
in `nagent-agents` and `nagent-db`, while `nagent-voice-service`
pulls in `stt-proto` / `stt-core` / `nagent-tts`. Agents
reach the credentials and documents subsystems exclusively through the
`SecretSource` and `DocumentSource` capability traits so the crate
boundary stays clean (see §2.2).

## 1. API (HTTP transport)

**Files:** `crates/nagent-server/src/http/`,
`crates/nagent-server/src/app.rs`,
`crates/nagent-server/src/main.rs`.

The API layer is the `axum::Router` assembled by
[`http::build_router`](../../crates/nagent-server/src/http/mod.rs)
from a set of `mount_*` helpers, one per subsystem. The router is
the composition root for every external surface of the main server;
nothing else in the codebase reaches the network.

### 1.1 Composition

`http::build_router` reads top-to-bottom:

1. **Public subtree** — `/`, `/healthz`, `/metrics`, `/api/version`,
   `/static/*`, plus `POST /api/webhooks/:source` when
   `AppState.webhooks` is `Some` (its own HMAC + body-cap + per-IP
   rate-limit layers; see `docs/webhooks.md`).
   No auth required. Operators can scrape the health probe and
   version probe without a session, the browser can load the
   login page before authenticating, and providers can deliver
   webhooks (the signature is the credential). `/metrics` (HL3 run
   observability, consolidated plan §2.3) serves the process-wide
   run/approval counters — `nagent_runs_started_total`,
   `nagent_runs_succeeded_total`, `nagent_runs_failed_total`,
   `nagent_approvals_approved_total`, `nagent_approvals_denied_total` —
   plus the per-agent invocation counters (AR3):
   `nagent_agent_invocations_total{agent,status}` (`status` =
   `ok` / `error` / `denied`) and the dispatch-latency aggregate
   `nagent_agent_duration_ms_total` / `nagent_agent_duration_count`,
   fed by the chat tool loop's dispatch tasks and the blueprint
   run executor (`observability::AGENT_METRICS`, a `DashMap` keyed
   by agent name; denied calls count but never enter the duration
   aggregate — they never dispatched). All counters render in
   Prometheus text format from the lock-free registry in
   `src/observability.rs`; the counters are aggregate counts only (no
   per-user data, no credential — AGENTS.md §6). Run lifecycle events
   (start, finished ok/failed) are also logged with the `run_id` via
   `tracing`, so a run is traceable end-to-end in the server log.
2. **Protected subtree** — every other route, gated by `RequireAuth`
   when `auth.enabled = true`. Each per-subsystem `mount_*` helper
   returns a `Router<Arc<AppState>>` already wrapped in the shared
   `/v1/*` envelope (CORS, per-IP rate limit, bearer-auth gate).
   The subtree is built by conditionally merging:
   - `mount_features` — `GET /api/features` (feature discovery).
   - `mount_blueprints` — `/api/blueprints*` (CRUD + node-type meta +
     `GET …/{name}/export` (portable JSON: name/description/graph/skills,
     no internal id/timestamps) + `POST …/import` (create from exported
     JSON, same validation as create) + `POST …/run` SSE + run history)
     and `/api/tasks*` (plan
     1796228370881; powers the "Blueprints" editor tab, the always-visible
     "Tasks" tab and the `/name` composer slash commands). Mounted only
     when `[blueprints].enabled` and a credentials key is configured.
    - `mount_scheduler` — `/api/schedules` and `/api/tasks/:name/schedule*`
      (plan 1796658886857 Axis 3; cron schedules over tasks, plus a boot
      supervisor spawned in `app::build_app`). Mounted only when
      `[scheduler].enabled` and blueprints are on. See
      `docs/scheduler.md`.
    - `mount_webhook_bindings` — `/api/webhook-bindings*` (plan
      1797490828000, P1-4; the `(source, repo, event)` → task bindings the
      webhook drain launches). Mounted only when `[webhooks].drain_enabled`
      and blueprints are on. See `docs/webhooks.md`.
    - `mount_monitors` — `/api/monitors*` (plan 1797490828000, P1-4;
      polling monitors over tasks, plus a boot supervisor spawned in
      `app::build_app`). Mounted only when `[monitors].enabled` and
      blueprints + credentials key are on. See `docs/monitors.md`.
    - `mount_specs` — `/api/specs*` (plan 1797495944528, HL6; the
      spec-first-loop lifecycle: list / get / document / decide /
      delete). Mounted only when `[specs].enabled` and the sandboxes
      subsystem are on. See `docs/specs.md`.
   - `mount_agents` — `GET /v1/agents`, `GET /v1/agents/:name/schema`.
     There is no invoke route in any build (AGENTS.md §9).
   - `mount_link_preview` — `POST /api/chat/link-preview`, the
     dedicated endpoint behind the chat UI's link preview: a fixed
     handler invoking the fixed `link_preview` agent in-process
     (AGENTS.md §9).
   - `mount_mcp` (feature `mcp-agent`, when at least one MCP server is
     configured) — `GET/POST /v1/mcp/servers`, `PUT/DELETE
     /v1/mcp/servers/:name`, `POST /v1/mcp/servers/:name/probe`
     (per-user MCP server registry, plan 1796030114001).
   - auth subtree, when the MCP OAuth state is wired — `GET
     /api/auth/mcp/:name/start`, `GET /api/auth/mcp/callback`
     (RFC 9728 discovery + RFC 7591 DCR + PKCE round-trip for
     per-user MCP servers, plan 1796030114001 phase 2b).
   - `mount_skills` — `GET/POST /api/skills`, `PUT/DELETE /api/skills/:name` (per-user skills CRUD, plan 1796053196518, the baseline migration; mounted on the auth-protected subtree, powers the Settings → Skills tab and the `load_skill` / `save_skill` agents). See `docs/integrations/skills.md`.
   - `reminders::routes::build_reminders_router` — `GET /api/reminders` (+ `?include_cancelled=`), `POST /api/reminders/:id/cancel`, `GET /api/timers`, `POST /api/timers/:id/cancel` and `GET /api/events` (the server→browser push WebSocket, consolidated plan §3.1 L1, migration `0002`). Mounted only when `[reminders].enabled` and the auth DB is reachable; `/api/features` gains a `reminders` flag. The `/api/events` socket is server-push only (`reminder_due` / `timer_due` / `schedule_report` frames) and replays fired-but-undelivered reminder rows on connect, so a reminder that came due while the tab was closed is never lost. `schedule_report` (L2 daily brief, plan `1797365547598`) is broadcast by the blueprints `deliver_chat_report` after a scheduled run posts its report — an ephemeral browser notification (the `EventHub` is shared with the blueprints subsystem); the persisted chat message stays the durable copy, so a missed push is never lost, only deferred to the next history fetch (no catch-up replay for it). A boot supervisor (`reminders::supervisor`) claims due reminders every `[reminders].tick_secs` (atomic `pending` → `fired`, the `schedules` claim contract) and sweeps the in-memory timers on the same tick.
   - `notifications::routes::build_notifications_router` — `GET /api/notifications`, `POST /api/notifications/:id/read`, `POST /api/notifications/read-all` (unified notification center, N7, migration `0013`: `notifications` table). The reminders supervisor persists a `reminder` row when it claims a due reminder and the blueprints `deliver_chat_report` persists a `schedule_report` row after posting the digest — both best-effort at broadcast time. The sidebar bell (`static/notifications.js`) lists the rows unread-first with an unread-count badge; mutations are CSRF-checked and the scoped repo makes foreign rows invisible. Mounted on the auth-protected subtree whenever the auth DB is reachable (no config gate).
   - `mount_llm_proxy` — `POST /v1/chat/completions`, `GET /v1/models`.
   - `mount_documents` — Discussion-mode document upload/download.
   - `mount_chat_sessions` — `POST /v1/chat/session` (chat-session id mint), `GET /v1/chat/sessions` (per-user session list, `for_user`-scoped), `GET /v1/chat/search/messages?q=` (S4: cross-session message content search — LIKE-based, user-scoped, capped at 50, plan 1798000000001), plus the `/v1/chat/session/:sid/messages*` family and `POST /v1/chat/session/:sid/fork` (plan C5: conversation forking — mint + bind a new session id and copy the parent's prefix into it). Plan 1796922474025: the server is the source of truth for messages — `POST /v1/chat/completions` upserts the turn's user message when a session is bound (`X-Chat-Session-Id`), and the tool loop persists the final assistant message before `[DONE]` (emitting a `message_saved` SSE frame); the SSE stream itself is unchanged. Every route re-verifies the `(user, session)` binding — a foreign or missing session is an indistinguishable 403 (e2e: `tests/chat_sessions_cross_user_e2e.rs`). The UI session id **is** the server session id: the browser lists sessions via `GET /v1/chat/sessions`, mints new ones with `POST /v1/chat/session`, renames with `PATCH /v1/chat/session/:sid/title` and deletes with `DELETE /v1/chat/session/:sid` (the baseline migration moves the title server-side), and loads a session's messages from `GET …/messages` on first open (`server-sync.js`), plus the persisted tool-call trace from `GET …/tool-events` (the baseline migration, rendered as collapsible per-turn entries); `POST …/session/:sid/compact` flags a one-shot history compaction on the session's next turn (context pill). Compaction summaries persist per session (`chat_compactions`, migration `0003`, consolidated plan §1.3 P0-1): every compaction funnel (proactive, reactive-after-400, pre-send gate) stores the raw summary + a covered-through `chat_messages` marker, and the server-side conversation rebuild then starts from the summary instead of replaying the full history — the per-turn summarize cost stops growing with the session length, while `chat_messages` keeps the complete history for the UI (only the LLM-facing context is compacted). A summary whose kept tail cannot be aligned against the store replay is never persisted (fail-open: the next turn replays the full history, the pre-P0-1 behaviour). The chat turn timeline UI (plan `1797354386849`) persists every assistant turn as an ordered block timeline (`chat_message_blocks`, migration `0004` — `reasoning` / `text` / `tool` blocks, the tool payload carrying the `tool_call_id` that joins `chat_tool_events`); `GET …/messages` returns them per assistant message and the UI renders the turn as an ordered timeline — inter-tool narration stays visible, tool calls render as inline cards at their arrival positions — while the SSE stream emits `event: round` boundary frames (and a 1-based `round` index on `tool_call` frames) so live and reload render the same strings by construction. Pre-`0004` rows carry no blocks and fall back to the legacy render. Nothing chat-related is stored in localStorage anymore — only an in-memory cache per page lifetime; only non-chat prefs (model picker, TTS, theme, …) stay local.
   - `mount_sandboxes` — `GET/POST /api/sandboxes`, `GET/PATCH/DELETE /api/sandboxes/:id`, `POST /api/sandboxes/:id/clone`, `GET /api/sandboxes/:id/repos`, `GET /api/sandboxes/:id/repos/:dest/diff?base=&format=json|patch` (read-only per-repo diff + patch download, plan 1797854580000 phase 1 — the diff drawer (run view + sandbox explorer) offers a Unified/Split toggle, plan 1798000000000: split view is a frontend-only transformation of the existing JSON diff payload; the drawer supports j/k/a keyboard navigation — N6: j/k move between files, a toggles all — and the CI section renders the log tail of failed jobs — N2), `GET …/repos/:dest/{tree,file,status,numstat}` and `GET …/chat-worktrees/:sid/{tree,file,status,numstat}` (worktree explorer: lazy file tree + file content + git status + lightweight numstat, plan 1797927782729), `GET /api/sandboxes/:id/repos/:dest/ci?sha=&refresh=` (CI summary pass-through, phase 4), `POST /api/sandboxes/:id/repos/:dest/pull` (destructive clean-state pull: fetch → checkout -f → reset --hard → clean -fd, askpass token, credential-free http(s) origin only), `GET /api/sandboxes/:id/worktrees` + `DELETE /api/sandboxes/:id/worktrees/:run_id` (per-run worktree list/clear under `<root>/runs/`, phase 3), `GET/POST /api/sandboxes/:id/chat-worktrees` + `DELETE /api/sandboxes/:id/chat-worktrees/:session_id` (chat-session worktree lifecycle under `<root>/worktrees/`, the baseline migration, plan 1797899000000 W1 phase 1 — created/removed by the `local_git_worktree` tool or the Sandboxes tab, cascade-removed on session delete), `GET /api/sandboxes/:id/chat-worktrees/:session_id/diff` (read-only worktree diff against the creation commit, JSON hunks or patch) + `POST …/sync` (fetch + rebase onto the fresh upstream; a conflict leaves the rebase stopped for the chat session to fix) + `GET …/checkpoints` + `POST …/checkpoints/restore` (per-turn checkpoint commits and destructive restore, plan 1797985400000 H3), `POST …/chat-worktrees/:session_id/commit-message` (LLM-drafted commit message for the commit / publish side pane: the caller's model selector — resolved through the same `resolve_upstream` path as the chat proxy, so per-user providers work — drafts from the worktree patch through read-only git verbs, CSRF-checked, the diff never enters an error path), `POST …/publish` + `POST …/publish/resume` (the deterministic publish pipeline, plan 1798000000003: squash the session's work into one commit behind a `refs/nagent/pre-publish/<sid>` backup ref, rebase onto the fresh upstream default branch, push with the caller's vault token on the explicit user action only, open a draft PR; a rebase conflict parks the pipeline for the chat session to fix and resume continues), `GET /api/sandboxes/:id/project-map?repo=|path=` + `GET /api/sandboxes/:id/project-maps` (cached per-clone project maps, the baseline migration, plan 1797854520000 phase 2 H2 — detected ecosystem + suggested commands with `not_allowed` flags; compact maps injected into run LLM prompts), `DELETE /api/sandboxes/:id/repos/:dest` (UI-driven GitHub clone into `<root>/git/`, plan 1796827409303), and `GET/PATCH /v1/chat/session/:sid` for the per-session sandbox attach (plan 1796759253278, the baseline migration; mounted only when `[sandboxes].enabled` and auth is on; `/api/features` gains a `sandboxes` flag). See `docs/integrations/sandboxes.md`.
   - `GET /api/voice/token` — mints the short-lived HS256 JWT the browser presents to the external `nagent-voice-service` (§1.4). Always mounted; 503 if `[voice.external]` is missing (boot already fails in that case).
3. **Auth subtree** (when `auth.enabled = true`) — login routes
   (`/api/auth/login/*`) merge into `public`; identity routes
   (`/api/me`, `/api/me/preferences`, `POST /api/me/settings/export`
   (plan C7: password-gated settings export returning preferences +
   decrypted integration fields + blueprints and tasks for instance
   migration), `/api/auth/logout`, passkey register) and credentials
   routes (`/v1/credentials/*`) merge into `protected` and are
   wrapped with `RequireAuth`.
4. **Outermost layers** — security headers
   (`security_headers::*`) plus the access log. Applied as the
   outermost layer so a single header copy runs regardless of
   which subtree handled the request.

### 1.2 State

[`AppState`](../../crates/nagent-server/src/state.rs) is a single
`Arc`-shared struct built once per process by
[`app::build_app`](../../crates/nagent-server/src/app.rs). It is
composed of sub-state groups (`LlmState`, `AuthState`,
`DocumentsState`, `ChatSessionsState`, agents, services). Every axum
handler extracts its sub-state through
`FromRef<Arc<AppState>>`, so the whole router keeps the
`Router<Arc<AppState>>` type without per-handler state plumbing.
There is no `SttState` / `TtsState` here: the voice pipeline lives
in `nagent-voice-service` (§1.4).

`AppState` is `Clone`-cheap: every sub-state group is internally an
`Arc<...>`, and `Arc::clone` is the only work the clone does. That
is what makes it safe to share one state instance across every
concurrent axum task.

### 1.3 Subsystems that plug into the API

The API layer is plumbing — it does not implement business logic.
The subsystems it stitches together:

| Subsystem | Module | Role |
| --- | --- | --- |
| LLM proxy | `llm/` | Optional OpenAI-compatible proxy to a local LLM or a hosted provider. The `internal` instance provider comes from `[llm].provider` (`ollama` / `mistral` / `anthropic` / `openai-compatible`); per-user providers are managed via `/api/llm/providers` (`llm/providers.rs`, resolved per request by `llm/resolve.rs`). `nagent-llm`'s `provider.rs` (shared helpers + the exhaustive dispatch) + its per-provider modules `openai.rs` / `ollama.rs` / `mistral.rs` / `anthropic.rs` adapt the request wire format per provider, and `response.rs` normalizes the non-streaming response side (visible assistant text across content shapes + shape diagnostics). The handler is decomposed into per-request stage modules under `llm/proxy/`: `user_blocks` (per-user prompt blocks + privacy kill-switch strips), `sandbox` (ownership-checked sandbox attach + the ephemeral hint / project rules / project-memory blocks), `mentions` (consolidated plan §2.1 H2: the `@file:` / `@folder:` / `@url:` / `@diff` / `@doc:` tokens of the last user message are resolved server-side at send time — sandbox-confined reads, egress SSRF pre-flight, read-only git diff, ownership-checked document read — and injected as one fenced, untrusted-marked `<user-mentions>` ephemeral system block; a failing mention becomes an `error="…"` note, never a failed turn), `persistence`, `round_zero`, `subtask` (the per-request `task_spawn` nested-loop runner bound to the resolved upstream, plus the per-spawn model resolver ladder), `tools` and `images` (X14: the `[image:<uuid>]` markers of the user messages are resolved against the session's document store after the conversation rebuild and rewritten into `image_url` content parts — fail-open, capped at 8 parts per message). Hosts the tool loop (§3). |
| Agents | `agents/` + `nagent-agents` | Chat-agent subsystem (§2). |
| MCP client | `mcp/` + `nagent-agents/src/agents/mcp/` | Remote MCP servers (streamable HTTP, official `rmcp` SDK) projected into the agent registry as `mcp_<server>_<tool>` agents. Operator-level servers from `[agents.mcp].servers[]` at boot + per-user servers from the `mcp_servers` table (the baseline migration) at request time. Feature `mcp-agent`; when off, `AppState.mcp` is `None` and the `/v1/mcp/servers*` routes are not mounted. |
| Documents | `documents/` | Discussion-mode document uploads, extraction, the `read_document` tool. Image uploads (`.png` / `.jpg` / `.webp` / `.gif`, allow-list `[documents].allowed_image_types`, cap `max_image_bytes`) take the X14 multimodal path: stored without text extraction, answered with a `data_url` preview, and resolved by the LLM proxy's `images` stage into `image_url` content parts (the composer inserts `[image:<id>]` markers into the outgoing message). |
| Skills | `skills/` + `nagent-db/src/skills.rs` | Per-user named bundles of markdown instructions (plan 1796053196518, the baseline migration: `skills` table, plaintext like `mcp_servers` — never a credential). Shipped: scoped repo + `/api/skills*` CRUD + Settings → Skills tab, plus the LLM wiring — `SkillSource` capability trait on `UserContext`, `load_skill` / `save_skill` agents (`skills-agent` feature, `save_skill` pinned always-ask), and a per-user skills block (`USER_SKILLS_MARKER`) injected at `messages[1]` each round, BM25-ranked and byte-capped; `search_tools` also surfaces matching skills. Kill-switches `[skills].enabled` / `SKILLS_ENABLED` and `[llm].allow_user_skills` / `LLM_ALLOW_USER_SKILLS`. See `docs/integrations/skills.md`. |
| Reminders | `reminders/` + `nagent-db/src/reminders.rs` | One-shot reminders + timers + activity center (consolidated plan §3.1 L1, migration `0002`: `reminders` table, plaintext — a reminder message is not a credential). Reminders are persisted rows claimed atomically (`pending` → `fired` at claim time, the `schedules` contract) by a boot supervisor every `[reminders].tick_secs`; timers are in-memory entries swept on the same tick (ephemeral by design in v1). Delivery is the `EventHub` server→browser WebSocket (`GET /api/events`, server-push only, connect-time catch-up of fired-but-undelivered rows): the browser appends a system chat bubble, fires a browser notification (Settings → Notifications toggle) and reads the text aloud when "Read aloud" is on. The `reminder_set` / `reminder_list` / `reminder_cancel` / `timer_set` / `timer_list` / `timer_cancel` agents (`reminders-agent` feature) reach the stores through the `ReminderSource` / `TimerSource` capabilities on `UserContext`, all `Allow` (ephemeral, reversible, user-originated, per-user caps `[reminders].max_pending_per_user` / `max_timers_per_user`). Kill-switch `[reminders].enabled` / `REMINDERS_ENABLED`: no routes, no supervisor, no agent sources. |
| Memory consolidation | `consolidation/` | PM3 background job (consolidated plan §2.2): a boot supervisor ticks every `[consolidation].interval_hours` and, per user, (1) decays the confidence of memories not recalled for 7 days (`max(confidence * 0.9, 0.05)` per pass — stale facts sink in the recall ranking, never to zero) — the same pass also decays the user's PROJECT memories through `project_memories.decay_stale` with the identical factor / floor / cutoff (plan `1797586592010` §5.5; digest handoff ordering uses the revision / `created_at`, not confidence, so decay never hides the latest handoff), and (2) opt-in (`[consolidation].llm_adjudication`) adjudicates duplicate / contradictory memories within each `subject` group through the instance LLM: a validated merge folds the duplicates into one row (upsert before the forgets) and a validated contradiction demotes the loser to the floor (non-destructive — a human can still see and delete it). LLM adjudication stays personal-only. Fail-closed throughout: an LLM failure or malformed JSON skips the group, ids are validated against the group, no id is consumed by a rejected decision. **Opt-in** (`[consolidation].enabled`, default `false`): the LLM step decrypts memory values and sends their content to the configured provider — the same egress the chat recall path performs, from a background job with no active chat — and the whole job also honors the `[llm].allow_user_memory` kill switch and needs the vault `credentials_key`. Each pass writes one `memory_consolidated` audit row per user (counts live in the log line; the event carries no memory content — AGENTS.md §6). The PM2 digest pieces landed with plan `1797586592010` (session digests + X5 memory browser — see the `session_digests` module row below); reflection / adjudication OVER digests stays deferred (P2-9). |
| Session digests + memory browser | `session_digests/`, `memory_browser.rs`, `project_memories/routes.rs`, `memories/routes.rs` | PM2 session digests + X5 Settings → Memory browser (plan `1797586592010`, migration `0011`): ONE refreshable automatic digest per `(user, project, source session)` — `kind = "digest"` + `origin = "automatic"` rows in `project_memories`, guarded by a partial unique index — produced by the compaction choke point (the raw summary + the covered-through marker, no second LLM call), the archive ensure-digest hook (best-effort, detached, never fails the archive), and the manual `POST /v1/chat/session/:sid/digest` route (always refreshes). The narrow `SessionDigestWriter` port (implemented by the project-memory adapter, which owns the vault key) is threaded through `LlmState` / `ToolLoopCtx`; the writer credential-scans the content before encrypting. The browser exposes both memory families over HTTP (`/api/memories*` + `/api/project-memories*`): metadata-only lists / bounded BM25 search (decrypted candidate set ≤ 256 rows), explicit id-addressed plaintext detail (credential-scanned, 422 on refusal, 503 without a vault key), optimistic-revision edits (stale → 409; every project edit flips `origin` to `manual`), forget, and a capped read-only Markdown export (`<redacted>` substitution). Injection split: the `<project_memory>` facts block excludes digests; a NEW EMPTY session on a project receives at most ONE latest other-session digest in a fenced `<project_session_digest>` block; the two blocks share one ~4 KiB budget (`PROJECT_MEMORY_SHARED_BUDGET_CHARS`). No new config knob — digest creation honors `memory_enabled` + `LLM_ALLOW_USER_MEMORY`. |
| Auth | `auth/`, `credentials/`, `oauth/`, `memories/`, `blueprints/`, `scheduler/` | Multi-user auth (password / OIDC / passkey — OIDC is a functional authorization-code + PKCE flow (`auth/oidc.rs`): boot-time discovery (`<issuer>/.well-known/openid-configuration` + JWKS), ID-token verification (signature / `iss` / `aud` / `exp` / `nonce`), in-memory single-use pending-state store, group allow-list via `role_claim`, auto-provisioning labelled `oidc:<issuer>`; any OIDC-compliant IdP — Dex, Keycloak, Authentik, Zitadel) + per-user credentials vault + per-user UI preferences row (location / timezone sharing opt-ins + reply-language picker, the baseline migration; additional-instructions textarea + per-turn temperature via the baseline migration; long-term memory opt-in via the baseline migration + `memories` table via the baseline migration; per-project learned memory via `project_memories` table through the baseline migration, consolidated plan §2.2 PM1 — encrypted at rest with the same vault key, keyed by a normalized remote URL (`git:<host>/<owner>/<repo>`) or canonical-path fallback so it survives re-clones and unifies a clone with its worktrees, surfaced through the `project-memory-agent` feature's `project_memory_store` / `project_recall` / `project_memory_forget` agents + an auto-injected `<project_memory>` block) + per-user blueprints / tasks / run history (`blueprints`, `tasks`, `blueprint_runs` tables via the baseline migration, plan 1796228370881; replaced `saved_prompts`) + the HL7 opt-in self-review pass (`[blueprints].self_review_enabled`, `blueprints/self_review.rs`): after a successful run that executed in a per-run worktree, a doc-sync check (AGENTS.md §5) + the sandbox `verify_command` run over the run's diff, findings appended to the run result under `self_review` before the row is finalized — informational only, never blocks or fails the run + per-user cron schedules over tasks and headless approvals (`schedules`, `pending_approvals` tables via the baseline migration, plan 1796658886857 Axis 3) + L2 daily proactive brief (plan `1797365547598`, consolidated §3.5): five `input.*` data providers (`input.email_inbox` / `input.caldav_today` / `input.github_notifications` / `input.reminders` / `input.weather`, `blueprints/inputs.rs`) that run ungated (no confirmation ladder, no `tool_agents` allowlist) and are task-`params` customizable, a shipped `daily-brief` blueprint template embedded via `include_str!` (`blueprints/templates.rs`) — plus the HL12 `pr-review` template: `tool.github_review_pr` → one `llm.prompt` findings round (the diff arrives fenced as untrusted) → the human-gated `tool.github_add_pr_comment` (parked approval), so a draft-PR review is posted as a PR comment and the agent never approves, merges or pushes — + `GET /api/blueprints/templates` / `POST /api/blueprints/templates/:name/install` materialization routes, and a `schedule_report` push broadcast through the shared reminders `EventHub` after a scheduled run posts its chat report (`deliver_chat_report`). No migration, no config knob. |
| Webhooks | `webhooks/` | Inbound webhook receiver `POST /api/webhooks/:source` (public subtree; plan 1796658886857 Axis 3 §3.4 item 1, the baseline migration): HMAC-SHA256 verification, body cap, per-IP rate limit, delivery-id dedupe, repo → owner mapping via the `github.dashboard_repos` vault field, into `webhook_events` (`pending` rows) with a bounded whitelisted event excerpt (`event_summary`, migration `0007`) — never the raw payload. The `webhooks::drain` supervisor (plan 1797490828000, P1-4) claims those rows and launches the bound task's headless run (`blueprint_runs.source = 'webhook'`) through a `webhook_bindings` match (`(source, repo, event)` → task, migration `0007`), overriding `input.github_pr` repo/number and feeding `input.webhook_event`. `AppState.webhooks` / `AppState.webhook_drain` are `None` (routes unmounted) when `[webhooks].enabled` / `.drain_enabled` is false or blueprints/auth are off. See `docs/webhooks.md`. |
| Outbound webhooks | `webhooks/outbound.rs`, `webhooks/outbound_routes.rs` + `nagent-db/src/outbound_webhooks.rs` | Per-user outbound delivery targets (X13, migration `0012`): the outgoing half of the webhook subsystem. Each user configures targets (`/api/outbound-webhooks*`, auth-protected, CSRF on mutations) — name, URL, subscribed events, optional HMAC signing secret sealed with the vault key (the plaintext never reaches the DB, a log or a response, AGENTS.md §6). When a run finishes, `execute_run` dispatches a `run.finished` event (run id / blueprint / status / source only — never diffs, logs or credentials) through the `OutboundDispatcher` riding the blueprints state: fire-and-forget, bounded retry, every delivery through the shared egress client (SSRF pre-flight + host allowlist + AR1 circuit breaker). Fail-closed twice: `[outbound_webhooks].enabled = false` builds no dispatcher and mounts no routes, and an empty operator `allowlist` delivers nothing even when targets exist. Outcomes are audited (`auth_events`, kind `outbound_webhook_ok` / `_failed`, target NAME only). See `docs/webhooks.md`. |
| Monitors | `monitors/` | Polling monitors over tasks (plan 1797490828000, P1-4, migration `0008`): the change-based sibling of the scheduler — a `monitors` row binds a task to a `(kind, repo)` watch with a persisted `cursor`; the `monitors::supervisor` polls GitHub through the cached `GithubClient` (ETag revalidation, near-free when idle) and launches the task's run (`blueprint_runs.source = 'poll'`) when the cursor advances (first check seeds without triggering). v1 kind `github_prs`. `AppState.monitors` is `None` (routes unmounted) when `[monitors].enabled = false` or blueprints/credentials-key are off. See `docs/monitors.md`. |
| Audit center | `audit/` + `nagent-db/src/events.rs`, `nagent-db/src/webhook_events.rs` | Unified read-only observability (X12): `GET /api/audit*` answers "why did the agent do that" per autonomous action — an aggregated overview plus per-source detail endpoints (`/api/audit/auth-events`, `/api/audit/webhook-events`, `/api/audit/runs`, `/api/audit/approvals`) and `GET /api/audit/export?format=csv|json&source=…&from=&to=` (S6: CSV/JSON download of the caller's rows, whitelisted fields only, capped at 10 000, plan 1798000000001) over `auth_events`, `webhook_events`, `blueprint_runs`, `pending_approvals` and the permanent tool-grant count. Every route is a GET on the auth-protected subtree, every query is per-user scoped (a foreign user's rows are invisible), and responses are whitelisted to names / statuses / timestamps — never credentials, payloads or signatures (AGENTS.md §6). No new config knob: mounted whenever auth is on. The only mutation in the audit story stays the pre-existing `DELETE /api/tool-permissions/:name`. Settings → Audit tab (`static/settings-audit.js`). |
| Specs | `specs/` + `nagent-db/src/specs.rs` | Spec-first loop (plan 1797495944528, HL6 / P1-6, migration `0009`): intake produces a spec document in the chat session's worktree (`.nagent/specs/<id>.md`, versioned with the repo), then plan → tasks, each transition a **human gate**. The `specs` row carries the lifecycle only (stage machine `spec_draft → spec_review → … → tasked`, CAS transitions, approved sections locked); the model writes through the governed `spec_write` chat tool (the `SpecSource` capability, a `PLAN_MODE_TOOLS` member next to `todo_write`); the human decides through `POST /api/specs/:id/decide` (audit + best-effort `SpecStage` push → the chat notification + Plan-mode re-assert). No auto-approval path exists. `AppState.specs` is `None` (routes unmounted, tool source unwired) when `[specs].enabled = false` or sandboxes are off. See `docs/specs.md`. |
| Dev sandboxes | `sandboxes/` + `nagent-db/src/sandboxes.rs` | Per-user filesystem dev sandboxes (plan 1796759253278, the baseline migration: `sandboxes` table, `chat_sessions.sandbox_id`, `tasks.sandbox_id`, `user_preferences.sandbox_{write,exec}`). CRUD routes + ownership-checked resolve; the LLM proxy reads `body.sandbox`, strips it before forwarding, and threads the resolved root + effective capabilities + quota source into the per-round `UserContext` (`sandbox_root` / `sandbox_write` / `sandbox_exec` / `sandbox_quota`), which the `local_*` agents extend their `FsSandbox` with. Task runs resolve `tasks.sandbox_id` in `resolve_task_run` (precedence task > chat session > none) and set the same fields on the per-run `UserContext` in `blueprints/runtime.rs::user_ctx`. `AppState.sandboxes` is `None` when `[sandboxes].enabled = false`. The state also carries the vault `credentials_key` + a shared `GithubClient` used by the UI clone route (`POST /api/sandboxes/:id/clone`, plan 1796827409303): the caller's GitHub token is resolved server-side from the vault and injected into the `git clone` child through a temp `GIT_ASKPASS` — never in argv, env, logs or responses (AGENTS.md §6); the clone lands under `<root>/git/<dest>`, `GET …/repos` lists the clones with their current branch, `GET …/repos/:dest/ci` serves a read-only CI summary (pass-through, phase 4), `GET …/repos/:dest/diff?base=&format=` serves a capped read-only `git diff` (JSON hunks or `application/x-patch` download; read-only verbs only, scrubbed env, plan 1797854580000 phase 1 — also exposed per run as `GET /api/blueprints/:name/runs/:run_id/diff?repo=` via `blueprint_runs.sandbox_id`, the baseline migration), `POST …/repos/:dest/pull` resets a clone to a clean state of its remote branch (fetch → `checkout --force` → `reset --hard` → `clean -fd`, reusing the clone's askpass/env/scrub posture; destructive, UI-confirmed, `sandboxes/pull.rs`), and runs execute in a per-run worktree under `<root>/runs/<run_id>` (the baseline migration, list/clear via `GET …/worktrees` + `DELETE …/worktrees/:run_id`, phases 3), `GET …/project-map` / `GET …/project-maps` serve cached per-clone project maps (the baseline migration, `nagent-db/src/project_maps.rs`, plan 1797854520000 phase 2 H2; compact maps injected into run LLM prompts in `blueprints/runtime.rs::run_llm`, swept on sandbox delete), and `DELETE …/repos/:dest` removes one. Chat sessions may own a worktree under `<root>/worktrees/<session_id>` (the baseline migration, `chat_sessions.worktree`, plan 1797899000000 W1): the `local_git_worktree` tool (create/list/remove, session id resolved server-side) and the Sandboxes tab drive it through `sandboxes/chat_worktree.rs`, the session-delete handler cascade-removes it, and the ephemeral sandbox hint announces it when present. See `docs/integrations/sandboxes.md`. |
| Voice token | `http/voice_token.rs` | `GET /api/voice/token` mints the browser JWT for the external voice service (§1.4). `voice_embedded` is always `false` in `/api/features`; `stt` / `tts` report whether `[voice.external]` is configured. |
| Static frontend | `static/`, `http/static_assets.rs` | Vendored UI served by the static handler. Release builds embed it into the binary (rust-embed); debug builds read `src/static/` from disk per request, so a front-only edit needs no recompile — just reload the page. The Discussion chat is a pure-Vue screen (plan 1796392906641, 6c-2): `chat.js` is a thin coordinator wiring `chatRuntime.deps`, `chat-messages-view.js` mounts `#chat-messages` as a keyed `v-for` over the reactive `store.chat.messages` slice (streaming reply = imperative island in `store.chat.streaming`), and the clusters live under `static/chat/` (`messages.js` store↔in-memory-cache bridge, `render.js` markdown + bubble actions, `stream.js` SSE loop, `tools.js` tool entries / approval cards / widgets + contextual quick actions (N13: copy error, retry, open in GitHub, copy PromQL, copy command), `sessions.js` sidebar, `location.js` settings-tab context UI; server-side sync per plan 1796922474025 lives in `chat/server-sync.js` — sessions list/mint/rename/delete and message history all come from the `/v1/chat/session*` routes). The served frontend carries no `window.__nagent*` bridge: every view/controller is an ES module exporting its API, consumed through static imports (plan 1797412900000). The heavy render vendors (KaTeX, highlight.js) are lazy-loaded by `static/vendor-lazy.js` on the first rendered content that needs them — math delimiters / code blocks — and the render paths degrade gracefully (raw text) until the load settles (P2-5 §4.3); `static/wired.js` provides the WeakSet-based per-element wire-once guard that replaced the `__nagent*Wired` element expandos; `router.js` exposes an `onRoute()` subscription so `mode.js` can drive view state without an import cycle; the URL hash is the single source of truth for navigation state — mode, settings section, and settings sub-tab (`#/settings/memory/projects`) — applied at boot ahead of any stored fallback, with localStorage (`nagent.mode`, `nagent.settings.section`, `nagent.settings.subtab`) used only when the hash is empty, and tabbed settings components (memory, audit) restoring and writing their sub-tab through the `settingssectionchange` event detail; scripts inside the `app-shell-template` run when the template is cloned at mount, and shell re-clones (logout → login) re-wire through each module's `app-shell-mounted` listener. |

### 1.4 Voice service (STT + TTS, external process)

Since the voice split (plan 1791998742957) the main server never
compiles voice code — there is no embedded mode and no cargo feature
to toggle. `crates/nagent-voice-service` is a second binary that
serves the exact routes the server used to serve in-process. Its
whisper-rs STT backend and the Piper TTS engine are always compiled
in as well; on/off is runtime config (`[stt].enabled`, `stt.backend`,
`[tts].enabled`), the TTS engine is runtime-selected
(`[tts].engine` = `"piper"` default or `"kokoro"`), and only the
`whisper-rs-*` GPU variants and the Kokoro engine (`nagent-tts/kokoro`
— ort/ONNX runtime + espeak-ng G2P, plan 1797500000003) are
build-time cargo features:

- `GET /ws?token=<jwt>` — the STT WebSocket (same `stt-proto` wire as
  before: `BackendInfo` first frame, `StartSession` / `AudioFrame` /
  `EndSession` in, `PartialTranscript` / `FinalTranscript` out). The
  whisper backend, worker pool, session map, result router and
  watchdog live in its `src/stt/`.
- `POST /v1/audio/speech`, `GET /v1/audio/voices` — the TTS routes
  (`src/tts_routes.rs` over `nagent-tts`; engine = Piper or Kokoro per
  `[tts].engine`, see `docs/tts.md`).
- `GET /healthz` — liveness probe.
- `GET /metrics` — process-wide run/approval counters (Prometheus text; HL3).

Auth flow: the browser loads the page from `nagent-server` (cookie
session), calls `GET /api/voice/token`, and the server mints an
HS256 JWT (`{ iss, aud, sub=session_id, iat, exp }`, signed with
`[voice.external].shared_secret`, codec in `nagent-support::jwt`
over `jsonwebtoken`). The frontend stores it in
`window.__voiceConfig` and the voice service verifies it on every
request — `?token=` on `/ws`, `Authorization: Bearer` on
`/v1/audio/*` — against `[auth].shared_secret` in its own
`voice.toml`, plus an `Origin` check against `[auth].allowed_origins`
(CORS). The service is stateless (no DB) and listens on `:8081` by
default. The main server refuses to boot without `[voice.external]`
(fail-closed).

## 2. Agents (chat-agent subsystem)

**Crate:** [`crates/nagent-agents`](../../crates/nagent-agents) — no
dependency on `nagent-server`, `sqlx`, or `whisper-rs`.

The agents crate is the entire agent subsystem: the trait, the
error type, the `UserContext`, the `AgentRegistry`, the per-agent
`*Config` structs, the service catalogue, the egress client, and
every agent implementation. The server crate wraps the static factory
table in `AgentRegistryFactory` so it can attach the
`read_document` agent whose `DocumentSource` impl needs the
server-side `DocumentStore`.

### 2.1 The `Agent` trait

File: [`nagent-agents/src/agents.rs`](../../crates/nagent-agents/src/agents.rs).

```rust
#[async_trait]
pub trait Agent: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;
    async fn invoke(&self, ctx: &UserContext, args: Value)
        -> Result<String, AgentError>;
    fn requires_confirmation(&self, ctx: &UserContext, args: &Value)
        -> ConfirmationDecision;
    fn untrusted_output(&self) -> bool;
}
```

Each agent is a single `Arc<dyn Agent>`. The trait methods are the
full contract between an agent and the rest of the system:

- `name` / `description` / `parameters_schema` are projected to the
  LLM as the `tools[].function` block (see §3.1).
- `invoke` returns a JSON-encoded string fed back to the LLM as
  `role: "tool" content`.
- `requires_confirmation` enforces per-call policy without the
  tool loop having to know about any agent by name (see §3.3).
  Descriptor-registered agents declare the baseline on their
  `agent_descriptor!` invocation (`confirm: …`) and read it through
  `baseline_confirmation(Self::DESCRIPTOR.confirm, self.name())`;
  argument-aware agents (`ConfirmPolicy::OnArgs`) keep a custom impl
  (see §2.3).
- `untrusted_output` decides whether the LLM tool loop wraps the
  result in an untrusted-input fence (see §3.5). Descriptor-registered
  agents declare the policy on their `agent_descriptor!` invocation
  and implement the method as `Self::DESCRIPTOR.untrusted_output`
  (see §2.3).

### 2.2 `UserContext`

[`UserContext`](../../crates/nagent-agents/src/agents.rs) is
constructed once per LLM tool round. It owns the `SecretCache`, the
`SecretSource` (credential resolver) `Arc`, the `chat_session_id`
propagated from the browser, and the `invoked_this_turn` vector
consumed by `requires_confirmation`. Its `Drop` impl zeroises the
plaintext cache so no credential outlives the request.

Plan 1796759253278 adds the per-request **dev sandbox** fields:
`sandbox_root: Option<PathBuf>`, `sandbox_write: bool`,
`sandbox_exec: bool` and `sandbox_quota: Option<Arc<dyn
SandboxQuotaSource>>`, attached server-side via `set_sandbox(...)`
after the proxy / task-run path resolved + ownership-checked the
client-sent sandbox id (never a client-sent path). The `local_*`
agents read them through `sandbox_root()` / `sandbox_write_allowed()`
/ `sandbox_exec_allowed()` / `check_sandbox_write_quota()`.

The crate boundary is enforced by the capability traits:

- `SecretSource` — `async fn fetch(user_id, service, field)`. The
  only thing the agents crate sees of the credentials subsystem
  on the **read** path. `nagent-server`'s `ResolverSecretSource`
  adapts the `CredentialResolver` to it.
- `SecretSink` — `async fn update(user_id, service, fields)` (plan
  1790695073418). The write-side mirror; the agents crate can
  refresh a per-user secret back into the vault through this
  trait without ever seeing the encryption key. `nagent-server`'s
  `SecretSinkImpl` (next to the resolver) writes one audit row
  of kind `credential_access` on every successful update so the
  audit log reads uniformly across reads and writes.
  `UserContext::sink` is `None` outside the chat-session
  constructor so test paths stay sink-free.
- `DocumentSource` — `async fn read(user_id, chat_session_id, name)`
  + `read_with_request(user_id, chat_session_id, DocumentReadRequest)`.
  The only thing the agents crate sees of the documents
  subsystem. `nagent-server`'s `StoreDocumentSource` adapts the
  `DocumentStore`. For PDFs the upload route extracts once via
  `documents::pages::extract_pages` and persists an encrypted
  per-page store (`<disk>/pages/page-NNNN.bin` + `meta.bin`,
  same wire format as the credentials vault); the
  `read_with_request` entry point decrypts the requested pages
  on demand and surfaces either an `Overview` payload (page
  count + preview + TOC + hint pointing at `page_range`) or a
  `Range` payload (joined per-page text + applied range), capped
  by `[documents].max_pages_per_call` and
  `[documents].max_page_chars_per_call`. Plain-text rows still
  use the legacy `read` path (full text under the
  `[documents].max_extracted_chars` cap).
- `SkillSource` — `list_enabled(user_id)` / `load(user_id, name)` /
  `save(user_id, SkillWrite)` (plan 1796053196518). The only thing
  the agents crate sees of the per-user skills table; every method
  takes `user_id` first so a cross-user access is impossible by
  construction. `nagent-server`'s `UserDbSkillSource` adapts
  `nagent_db::skills::Skills` via `for_user(user_id)`; it is wired
  onto `LlmState.skill_source` (proxy block injection) and into
  every chat `UserContext` (`ctx.skills()`), and is `None` when the
  subsystem is killed — the `load_skill` / `save_skill` agents then
  fail closed.

### 2.3 `AgentRegistry`

[`AgentRegistry`](../../crates/nagent-agents/src/agents.rs) is a
`Clone`-cheap `Arc<Vec<Arc<dyn Agent>>>` built by
`AgentRegistry::from_config(&AgentConfigs, enabled)`, where
`enabled` is the operator master switch (`AGENTS_ENABLED=true`).
Each per-agent cargo feature gates the corresponding `push_agent`
call so a slim build drops the heavy machinery — "one feature per
agent".

Every registered agent owns an `AgentDescriptor` const
(`Type::DESCRIPTOR`, defined by the `agent_descriptor!` macro next
to its `impl Agent` block); `AGENT_DESCRIPTORS` is the static
`cfg`-gated table `from_config` walks. The descriptor carries the
identity (`id`, `feature`), the `build` closure, the agent's
**declared fencing policy** (`untrusted_output: bool`, stage 1) and its
**declared confirmation baseline** (`confirm: ConfirmPolicy`, stage 2). Both
policies are declared at the registration site —
`agent_descriptor!(Type, id, "feature", untrusted: false, confirm:
never, …)` — and the agent's implementations read the consts instead
of hardcoding literals (`Self::DESCRIPTOR.untrusted_output`;
`baseline_confirmation(Self::DESCRIPTOR.confirm, self.name())`), so
the registration site stays the single reviewable policy surface;
`descriptor_table_tests` asserts the declarations and the enforcement
never drift for any table agent.

`ConfirmPolicy` is the declarative confirmation baseline:
`never` (side-effect-free — the call is allowed), `always` (every
call parks for approval), `on_read` / `on_write` (the call reads
sensitive data / mutates state — every call asks), and `on_args`
(the policy depends on the call arguments — the agent keeps a custom
`requires_confirmation` impl that refines on top; e.g. `web_fetch`
and `link_preview` allow the call when the host is on the egress
allow-list, `local_exec` always asks with a redacted-argv reason,
the GitHub tools name the resolved account). Omitting the `confirm:`
clause defaults to `on_args` — the safest default, since it preserves
the pre-stage-2 custom impls and the trait default-deny unchanged.
Agents pushed outside the table (`push_agent_boxed`: `read_document`,
`todo_write`, `task_spawn`, the MCP tools) keep a hand-written impl —
there is no descriptor to read. `GET /v1/agents` surfaces the
declared policy per agent as `confirm_policy` (`null` for the boxed
agents).

### 2.4 Built-in agents

File: `crates/nagent-agents/src/agents/*.rs`.

| Agent | Cargo feature | Confirm policy | Description |
| --- | --- | --- | --- |
| `web_fetch` | `web-agent` | `on_args` | Server-side HTTP GET → clean text. Hardened egress client (SSRF policy, DNS-rebinding mitigation, allow-list). Sends a Chrome-on-Linux `User-Agent` (override: `WEB_FETCH_USER_AGENT`) — most origins answer `403` to non-browser clients. |
| `link_preview` | `web-agent` | `on_args` | Same egress client/policy as `web_fetch`, but reads only the first 256 KiB and returns Open Graph / Twitter-card meta (`title`, `description`, `image_url`, `site_name`) for a one-line unfurl. Rides on `WebFetchAgentConfig` — no separate knob set. Same allow-list confirmation gate as `web_fetch`. |
| `read_document` | `read-document-agent` | `hand-written` | Fetches a single uploaded document by name, scoped to the current chat session. Danger: Low. |
| `get_datetime` | `datetime-agent` | `never` | Pure local date math (`chrono`, `chrono-tz`). Danger: Low. No confirmation — reading the clock is side-effect-free. |
| `calculate` | `calculate-agent` | `never` | Pure local expression evaluator (`meval`, sandboxed by a deny-list). Danger: Low. No confirmation — pure arithmetic on a sandboxed parser. |
| `unit_convert` | `unit-convert-agent` | `never` | Pure local conversion tables. Danger: Low. No confirmation — pure table-driven math, no I/O. |
| `get_weather` | `weather-agent` | `on_read` | WeatherAPI.com (free API key required). Danger: Low. |
| `wikipedia` | `wikipedia-agent` | `on_read` | `wikipedia.org` REST, no API key, `User-Agent` set. Danger: Low. |
| `dictionary` | `dictionary-agent` | `on_read` | Free Dictionary REST API, no API key. Danger: Low. |
| `get_stock_quote` | `stock-agent` | `on_read` | Twelve Data `/quote` — equities + the 11 major indices (CAC 40 → `^FCHI`, …), free API key required (operator-level: `STOCK_API_KEY` / `[agents.stock].api_key`; without a key the agent refuses to register at boot). 60 s response cache + 8 req/min local token bucket (`RateLimited` + Retry-After hint on burst). Legacy Stooq backend preserved behind the non-default `stock-agent-stooq`. Danger: Low. |
| `caldav_list_events` | `caldav-agent` | `on_read` | Per-user CalDAV calendar: list `VEVENT`s in a time range. Confirm-on-read — calendar contents are sensitive. |
| `caldav_get_event` | `caldav-agent` | `on_read` | Per-user CalDAV calendar: fetch a single `VEVENT` by `UID`. Confirm-on-read. |
| `caldav_create_event` | `caldav-agent` | `on_write` | Per-user CalDAV calendar: append a new `VEVENT` (confirm-on-write). |
| `caldav_update_event` | `caldav-agent` | `on_write` | Per-user CalDAV calendar: patch an existing `VEVENT` by `UID` (PUT over its href with `If-Match: *`, UID preserved; omitted fields keep their current value). Confirm-on-write. |
| `caldav_delete_event` | `caldav-agent` | `on_write` | Per-user CalDAV calendar: `DELETE` a `VEVENT` by `UID`. Confirm-on-write (destructive). |
| `x_timeline` | `x-agent` | `on_read` | Per-user X (Twitter) home timeline via the v2 API (mode "Abonnements" / "Pour Vous"). Read-only. Refreshes the OAuth access token itself on 401. Danger: Medium — the user must confirm before the tool runs. |
| `email_list_inbox` | `email-agent` | `on_read` | Per-user IMAP: list the most recent `limit` summaries in a folder (default `INBOX`). Danger: High. Confirm-on-read. Plan 1791566269874. |
| `email_get_message` | `email-agent` | `on_read` | Per-user IMAP: fetch the full body of one message by `UID`. Danger: High. Confirm-on-read. |
| `email_search` | `email-agent` | `on_read` | Per-user IMAP: run a constrained `SEARCH` against a folder. The query is restricted to a small allow-list of IMAP criteria tokens. Danger: High. Confirm-on-read. |
| `email_send` | `email-agent` | `always` | Per-user SMTP: send a message. Strictest tool in the registry — the inline approval card fires on every invocation and the per-session "Always allow" override is **not** wired for it. The recipient list is gated by the operator-set `recipient_allowlist` before the agent reaches the network. Danger: High. |
| `email_mark_read` | `email-agent` | `on_write` | Per-user IMAP: set or clear the `\Seen` flag on one message. Confirm-on-write (session-override applies — same posture as `caldav_create_event`). Danger: Low. |
| `memory_store` | `memory-agent` | `on_write` | Persist one durable fact for the calling user (AES-256-GCM encrypted at rest, dedup on `(subject, predicate)`). Danger: Medium — the user must confirm before the fact is stored. Idempotent — re-storing the same fact returns the same memory id. |
| `memory_recall` | `memory-agent` | `on_read` | Decrypt + return up to `recalled_top_k` rows matching the supplied `subject` / `predicate` / `tags` LIKE filters. Danger: Medium. |
| `memory_list` | `memory-agent` | `on_read` | List metadata-only rows for the calling user. Danger: Medium — the list shape never includes plaintext. Pairs with `memory_recall` to retrieve the value of a specific id (the list shape never includes plaintext). |
| `memory_forget` | `memory-agent` | `on_write` | Forget one memory by id. `NeedsConfirmation` (even though reversible through `memory_store`) so the chat UI surfaces a "forget this memory?" bubble. Danger: Medium. |
| `project_memory_store` | `project-memory-agent` | `never` | Persist one fact / gotcha / decision learned about the **currently attached project** (the sandbox's repo), keyed by a resolved `project_key` (normalized remote URL, or canonical path fallback) so it survives re-clones and unifies the main clone with its worktrees. AES-256-GCM encrypted at rest. `Allow` (reversible through `project_memory_forget`) but guarded by a redaction scan that rejects any content looking like a secret. Consolidated plan §2.2 PM1. |
| `project_recall` | `project-memory-agent` | `never` | BM25-ranked lookup over the attached project's decrypted learned entries (`query`, optional `kind`, `limit` ≤ 50). Read-only, `Allow`; listed in `PLAN_MODE_TOOLS`. Consolidated plan §2.2 PM1. |
| `project_memory_forget` | `project-memory-agent` | `on_write` | Forget one per-project memory by id. `NeedsConfirmation` so the chat UI surfaces a "forget this note?" bubble. Danger: Medium. Consolidated plan §2.2 PM1. |
| `load_skill` | `skills-agent` | `never` | Return the full body of one of the calling user's enabled skills (`{name, description, body}`). Read-only, `Allow`; an unknown name fails with an error listing the available skill names. Plan 1796053196518. |
| `save_skill` | `skills-agent` | `always` | Persist one skill for the calling user (name slug + description + body + `overwrite`), audited `skill_save_ok` (name only). `NeedsConfirmation` on every call — the approval card renders the full body — and pinned always-ask: `allow_session_override() = false` AND `allow_permanent_override() = false`, so no session or permanent grant can skip the card. The model calls it only when the user explicitly asks in chat. Plan 1796053196518. |
| `reminder_set` | `reminders-agent` | `never` | Persist one one-shot reminder for the calling user (message + RFC 3339 `fire_at` with explicit offset, future only); the boot supervisor claims it at `fire_at` and the browser surfaces a system bubble + optional notification / read-aloud. `Allow` — ephemeral, reversible (`reminder_cancel`), user-originated, capped per user (`[reminders].max_pending_per_user`). Consolidated plan §3.1 L1. |
| `reminder_list` | `reminders-agent` | `never` | List the user's reminders (pending + fired, oldest fire time first; `include_cancelled` for the audit view). Read-only, `Allow`. Consolidated plan §3.1 L1. |
| `reminder_cancel` | `reminders-agent` | `never` | Cancel one pending reminder by id. `Allow` — trivially re-settable; cancelling an unknown / fired / foreign id is an indistinguishable `cancelled: false`. Consolidated plan §3.1 L1. |
| `timer_set` | `reminders-agent` | `never` | Set a short timer (same delivery as `reminder_set`) — in-memory only in v1, dropped on server restart; anything that must survive a restart is a `reminder_set`. `Allow`, capped per user (`[reminders].max_timers_per_user`). Consolidated plan §3.1 L1. |
| `timer_list` | `reminders-agent` | `never` | List the user's live timers. Read-only, `Allow`. Consolidated plan §3.1 L1. |
| `timer_cancel` | `reminders-agent` | `never` | Cancel one timer by id (indistinguishable `false` posture). `Allow`. Consolidated plan §3.1 L1. |
| `todo_write` | `todo-write-agent` | `hand-written` | Create and maintain the per-session task checklist (consolidated plan P1-8, plan 1797333400000): full-replacement semantics, hard caps (20 items × 280 chars, exactly one `in_progress`), echoed in full on every call. State is the in-memory `TodoStore` keyed by the authenticated `(user, session)` pair — a replayed foreign session header cannot reach another user's list; the tool loop re-injects the session's list as a fenced `<todo_list>` block into every compaction summary (and as a head system message after a pre-send shrink) so the model never loses its working plan. `Allow` (session state only); joins `PLAN_MODE_TOOLS`. Pushed via `push_agent_boxed` (needs the shared store, so not descriptor-tabled); round-0 discoverability rides `search_tools` + BM25 from round 1 + `DiscoveredTools`. |
| `task_spawn` | — (server core) | `hand-written` | Scoped subtask delegation (consolidated plan §3.5 X10 / §2.1 H6): runs ONE nested **read-only** tool loop in an isolated message history — the subtask never sees the parent conversation, and its surface is exactly `SUBTASK_READ_ONLY_TOOLS` (a `PLAN_MODE_TOOLS` fork minus `todo_write`; `task_spawn` itself is absent, so the depth cap of 1 is structural). The spawn always parks for per-call approval (no session or permanent override — every spawn burns nested LLM budget); the nested loop is non-streaming against a per-spawn resolved upstream (`llm/subtask.rs`: the per-request parent `SubtaskLlmSource` plus the `SubtaskLlmResolver` ladder — tool `model` argument > per-user Settings preference (`user_preferences.subtask_model`) > `[llm].subtask_model` operator default > parent model — railed by `[llm].subtask_models_allowlist` on the two choice tiers), with hard round (8) + wall-clock (300 s) caps; a read-only agent that gates on its args (e.g. `web_fetch`'s host allowlist) turns the gate into a tool error instead of a park (the parent turn is blocked on the result — parking would deadlock it). The final report folds back as ONE tool result fenced `<untrusted_input source="task_spawn">` (data, not instructions), recording the effective model as a fence attribute. Pushed via `push_agent_boxed` (needs a registry clone for the nested surface, so not descriptor-tabled). e2e: `tests/task_spawn_e2e.rs`. |
| `github_me` | `github-agent` | `on_args` | Per-user GitHub `GET /user` (profile, plan). Read-only. Confirm-on-read. Plan 1795597719368. |
| `github_list_repos` | `github-agent` | `on_args` | Per-user GitHub repos (`GET /user/repos` or `GET /users/{owner}/repos`). Read-only. Confirm-on-read. |
| `github_get_repo` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}`. Read-only. Confirm-on-read. |
| `github_list_issues` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}/issues` (PRs filtered out). Read-only. Confirm-on-read. |
| `github_get_issue` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}/issues/{n}` (body capped). Read-only. Confirm-on-read. |
| `github_list_prs` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}/pulls`. Read-only. Confirm-on-read. |
| `github_get_pr` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}/pulls/{n}` (body capped). Read-only. Confirm-on-read. |
| `github_list_notifications` | `github-agent` | `on_args` | Per-user GitHub `GET /notifications`. Read-only. Confirm-on-read. |
| `github_search_issues` | `github-agent` | `on_args` | Per-user GitHub `GET /search/issues` (query passthrough). Read-only. Confirm-on-read. |
| `github_read_file` | `github-agent` | `on_args` | Per-user GitHub `GET /repos/{owner}/{repo}/contents/{path}` — base64-decoded, capped. Read-only. Confirm-on-read. |
| `github_list_accounts` | `github-agent` | `on_args` | Lists the configured GitHub accounts (name, username, scopes, is_default) — never the tokens. Read-only. Confirm-on-read. Plan 1795793328177. |
| `github_get_pr_files` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/pulls/{n}/files` (paginated, `max_files_pages` pages). Per-file `patch` capped at `max_patch_bytes`. Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_get_pr_diff` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/pulls/{n}` with the diff `Accept` header; whole diff capped at `max_diff_bytes`. Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_review_pr` | `github-agent` | `on_args` | HL12: bundles the PR detail + unified diff + changed-files endpoints into one call and returns a structured dataset plus a `review_prompt` for the LLM to fill in (summary, per-file concerns with severity, suggestions). Same caps / cache / confirm-on-read posture as the three standalone agents. Consumed by the shipped `pr-review` blueprint template (HL12): review round = this bundle → one `llm.prompt` findings round → `github_add_pr_comment` (human-gated, parked approval). |
| `github_list_pr_commits` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/pulls/{n}/commits` (message first line only). Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_list_pr_reviews` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/pulls/{n}/reviews` (body capped). Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_list_pr_comments` | `github-agent` | `on_args` | `GET …/pulls/{n}/comments` + `…/issues/{n}/comments`, merged and sorted (body capped). Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_get_repo_tree` | `github-agent` | `on_args` | `GET /git/trees/{ref}?recursive=1` (default `HEAD`), entries capped at `max_tree_entries`. Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_search_code` | `github-agent` | `on_args` | `GET /search/code` — query must carry a `repo:` qualifier; supports `account: "all"`. Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_list_org_repos` | `github-agent` | `on_args` | `GET /orgs/{org}/repos`; supports `account: "all"`. Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_get_commit` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/commits/{sha}` (files + patch capped like PR files). Read-only. Confirm-on-read. Plan 1795894436141. |
| `github_list_workflow_runs` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/actions/runs` (or `/actions/workflows/{id}/runs`); filters `branch?`/`event?`/`status?` validated before any network call. Needs `actions:read`. Read-only. Confirm-on-read. Plan 1796022909851 gap G2. |
| `github_get_job_log` | `github-agent` | `on_args` | `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs` — 302 to a signed URL, followed by the shared reqwest pool; raw log capped at `max_body_bytes` with a `truncated` flag. Needs `actions:read`. Read-only. Confirm-on-read. Plan 1796022909851 gap G2. |
| `mcp_<server>_<tool>` | `mcp-agent` | `hand-written` | One agent per tool exposed by a registered MCP server (operator-level via `[agents.mcp].servers[]`, or per-user via `mcp_servers` + `/v1/mcp/servers*`). Name is collision-proof against local tools. Streamable-HTTP transport over the hardened egress client (SSRF pre-flight + host allowlist); `tools/call` `isError` maps to `AgentError::AgentFailed`; output byte cap + per-call timeout. Confirmation is derived from the MCP tool annotations (`destructiveHint` / `openWorldHint` → `NeedsConfirmation` with no session override; `readOnlyHint` → `Allow`); output is always fenced as untrusted. Plan 1796030114001. See `docs/integrations/mcp.md`. |
| `query_metrics` | `metrics-agent` | `on_args` | HL13 ask-your-metrics: translates the question to PromQL and issues read-only GETs (`/api/v1/query`, `/api/v1/query_range`, `/api/v1/label/__name__/values` for `list_metrics`) against the CALLER's own Prometheus / VictoriaMetrics endpoint. Endpoints and mTLS material are per-user vault config (service `metrics`, managed `endpoints` blob via the dedicated `…/metrics/endpoints` routes); the operator keeps egress policy only (`[agents.metrics]`), fail-closed like MCP. Response capped (`max_response_bytes`) and reduced to a top-N series summary. See `docs/integrations/metrics.md`. |

All twenty-six `github_*` tools take an optional `account` string argument
(plan 1795793328177): a named account, `"default"` (the
`personal_access_token`), or `"all"` on the account-scoped tools
(`github_me`, `github_list_repos`, `github_list_notifications`,
`github_search_issues`, plus `github_search_code` and
`github_list_org_repos` from plan 1795894436141) to fan out across
every configured account and merge the results (items tagged
`"account"`, deduped by upstream `id`, per-account failures collected
in `account_errors`). Repo-scoped tools resolve the repo to the account
that can read it via the persisted `github.repo_accounts` map (written
by `probe-repo`), else by probing accounts in order. The response cache
key includes the account name. Responses go through a **two-tier
cache** (plan 1795894436141 residual §1): an in-process L1 map
(`cache_ttl_secs`, default 60 s) plus the persistent `github_cache`
table (`cache_persist_ttl_secs`, default 1 h, the baseline migration) behind
the `nagent_github::GithubCacheStore` trait — the server installs its
`nagent-db` impl process-wide at boot (`agents::github_cache_store`),
so the chat tools and the dashboard share it. L2 rows keep the
upstream `ETag` and are revalidated with `If-None-Match` on L1 miss
(a `304` refreshes the entry without consuming quota). Per-account
`X-RateLimit-Remaining` is tracked from every response and
short-circuits with a `RateLimited` hint when it hits 0.
| `shortcut_me` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /members` (member matched by mention name; the v3 API has no `/members/me`). Read-only. Confirm-on-read. Plan 1795597719369. |
| `shortcut_list_workflows` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /workflows` (state id → name/category map). Read-only. Confirm-on-read. |
| `shortcut_list_projects` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /projects`. Read-only. Confirm-on-read. |
| `shortcut_list_epics` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /epics` (`state?` filtered client-side). Read-only. Confirm-on-read. |
| `shortcut_get_epic` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /epics/{id}` (description capped). Read-only. Confirm-on-read. |
| `shortcut_list_iterations` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /iterations` (current + upcoming). Read-only. Confirm-on-read. |
| `shortcut_search_stories` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /search/stories` (query passthrough). Read-only. Confirm-on-read. |
| `shortcut_list_backlog` | `shortcut-agent` | `on_read` | Per-user Shortcut story search with the configured `[agents.shortcut].backlog_query`. Read-only. Confirm-on-read. |
| `shortcut_get_story` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /stories/{id}` + `/comments` (description/comments capped). Read-only. Confirm-on-read. |
| `shortcut_list_labels` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /labels`. Read-only. Confirm-on-read. |
| `shortcut_list_teams` | `shortcut-agent` | `on_read` | Per-user Shortcut `GET /groups` (UUID / name / mention name per group). Read-only. Confirm-on-read. |
| `shortcut_list_templates` | `shortcut-agent` | `never` | Local read of the per-user `story_templates` vault field (the saved story shortcuts). No network call: no confirmation, trusted output (like `get_datetime`). |
| `shortcut_create_story` | `shortcut-agent` | `on_args` | Per-user Shortcut `POST /stories` — the first Shortcut **write** tool. Resolves `template` (per-user `story_templates`), `team` (arg or saved `default_team` → `group_id`), optional `project_id` (arg), `owner_ids` (caller's member from the saved `username`), and auto-classifies the epic with a local BM25 over open epics (`auto_epic`, default true). Optional `tasks[]` / `link_url` become body fields of that same create request — `checklist_items[{description}]` and `external_links[url]`, the fields Shortcut's own create-story schema declares — so the story carries Shortcut's native checklist and link instead of markdown, in one atomic write. Confirm-on-write; session override allowed. `preview: true` (plan 1795894436143 §4.5) resolves everything and returns the exact POST payload + echoed args under `data.preview`/`data.payload`/`data.args` **without writing and without confirmation**, powering the chat publish-preview card. The writing language is the saved `language` vault field, injected by the LLM proxy as a per-user system block (`USER_SHORTCUT_LANGUAGE_MARKER`, kill-switch `LLM_ALLOW_USER_SHORTCUT_LANGUAGE`) so the model drafts `name`/`description` in it before the call; the tool also echoes it as `data.language`. |

The Shortcut plugin also ships **pure-API dashboard endpoints**
that never go through the LLM (the story list / detail is proxied
straight from the caller's vault credential — OAuth bearer when
saved, API token otherwise — via `nagent-shortcut`):
`GET /api/integrations/shortcut/stories?query=&limit=`,
`GET /api/integrations/shortcut/stories/{id}`,
`GET /api/integrations/shortcut/me`, and
`GET /api/integrations/shortcut/teams` (proxies `GET /groups`; it
backs the integrations UI's "Default group" dropdown — the chosen
group UUID is saved into the `default_team` vault field and sent as
`group_id` by `shortcut_create_story`), and
`GET /api/integrations/shortcut/defaults` (resolves the saved
`default_team`, `default_workflow` / `default_workflow_state`,
`username`, `language` and `story_templates` into one document with
the machine id and the display name per field; the PR dashboard
"Stories" button embeds it in its chat prompt so story creation keeps
the user's team / workflow state / owner on the MCP path as well.
Answers `configured: false` when no token is saved and never returns
a credential — plan 1796166350675).
The stories endpoints back the "Stories" top-menu tab, which
appears when the integration's `show_dashboard` checkbox is ticked.
See `docs/integrations/shortcut.md`.

The `local_fs` plugin (plan 1795894436141 residual §2) ships two
**read-only** LLM tools — `local_list_files(root, glob?)` and
`local_read_file(root, path)` — so the model can analyse a local
checkout on the server's disk without uploading files through the
Documents flow. Behind the `local-write-agent` cargo feature (part of
`all-agents`, roadmap P0-4) it also ships
`local_write_file(root, path, content, overwrite?)` and
`local_edit_file(root, path, old_string, new_string, replace_all?)`,
which add atomic `write`+`rename` through the same sandbox — still
no shell; `local_delete_file` (files only, symlinks refused) joins
them. Plan 1796759253278 adds `local_find` (basename glob, mtime
desc, own cap) and `local_grep` (literal substring in contents, glob
filter, line numbers, caps — no regex in v1), and makes `root`
**optional** on every `local_*` tool when a dev sandbox is attached
to the session/task (it defaults to the sandbox root; required
otherwise). The sandbox lives in
`crates/nagent-agents/src/agents/local_fs/sandbox.rs` and is
fail-closed: `allowed_roots` empty = feature disabled **unless**
`[sandboxes].enabled` (the descriptor table then registers the tools
for sandbox-only use, and the per-call enabled check accepts the
active sandbox root via the extended sandbox, so the sandbox path is
never listed in `allowed_roots`); the `root` argument is a RELATIVE path
resolved against the active sandbox root (without a sandbox: against the
operator `allowed_roots`, exactly one match required) — absolute paths are
refused so no server-side layout leaks into tool calls or UI cards; the
`path` argument is validated lexically (no
`..`, no absolute paths, no components starting with `~` or `$`), checked
for symlink components (`follow_symlinks = false` by default), and
finally canonicalised and required to stay inside the canonical root
— so neither traversal nor a symlink planted inside the root can
escape the sandbox. Write targets that do not exist yet anchor the
canonical check on the deepest existing ancestor
(`resolve_new_target`) and never write through a symlink final
component. Caps: `max_file_bytes` per file, `max_total_bytes` per
call, `max_files` per listing, `max_write_bytes` per write/edit, a
depth-16 walk cap, and a binary-extension skip list. Writes inside an
active sandbox additionally require the effective write capability
(global lock ?? user pref ?? true) and pass the per-user total quota
(`[sandboxes].max_total_bytes_per_user`). Every call surfaces the
inline approval card (session override allowed; the card shows
sandbox-relative paths when a sandbox is active); read output is
untrusted (fence-wrapped), write results are metadata-only
envelopes. Config `[agents.local_fs]` + `LOCAL_FS_*` env vars, plus
`[sandboxes]` + `SANDBOXES_*` env vars. See
`docs/integrations/local-fs.md` and `docs/integrations/sandboxes.md`.

The `local_exec` agent (plan 1796022909851 gap G1) complements it
with **one allowlisted command per call**: `local_exec(root, argv,
cwd?)` executes the argv array directly (no shell — metacharacters
are inert), with `argv[0]` matched against
`[agents.local_exec].allowed_commands` (default `cargo`, `make`,
`git`, `rg`, `tail`; `git` restricted to read-only verbs and denied
the `-c` / `--config` / `-C` / `--git-dir` / `--work-tree` / `--exec`
/ `--upload-pack` flags). The cwd is confined to the same
`allowed_roots` sandbox via the shared
`crates/nagent-agents/src/agents/local_fs/sandbox.rs`, the child
environment is scrubbed to a small allowlist (no server secrets), and
per-call timeout + output caps apply. Commands are rendered through
`redact_argv` (sensitive `key=value` / `--flag value` arguments become
`<redacted>`) in the confirmation card, error strings and result
envelope (AGENTS.md §6). The result envelope also carries the
resolved `cwd` and a `diagnostics` array — `file:line:col` entries
extracted from the capped output by
`nagent_support::diagnostics::extract_diagnostics` (rustc / gcc /
tsc / Go / pytest shapes; 200-entry cap; relative paths resolved
against `cwd`), so agent loops and the run view can jump straight to
the failure (plan 1797854520000 phase 1, H1). The feature is
`local-exec-agent` (part of `all-agents`), and empty
`allowed_roots` disables it at runtime (fail-closed).
Config `[agents.local_exec]` + `LOCAL_EXEC_*` env vars. See
`docs/integrations/local-exec.md`.

Plan 1796759253278 (per-user dev sandboxes): when a sandbox is active
on the request/run, `local_exec`'s `root` becomes optional and the
cwd sandbox becomes **only** the active sandbox root
(`FsSandbox::from_single_root`); the allowlist switches to
`[sandboxes].allowed_commands` (dev-large profile) and the git verb
policy gains `[sandboxes].git_write_verbs`, with `clone` / `fetch` /
`pull` restricted to `https://` / `http://` URLs without embedded
credentials (the clone source bypasses the path sandbox —
anti-exfiltration). Exec also requires the effective exec capability.
See `docs/integrations/sandboxes.md`.

The **blueprints** routes (`blueprints/routes.rs`, plan 1796228370881)
are per-user CRUD over the `blueprints` / `tasks` / `blueprint_runs`
tables (the baseline migration; the old `saved_prompts` table and its
`/api/prompts*` routes were removed in the same migration; the
`tasks.params` column storing per-input values was added in migration
`0021`; `tasks.sandbox_id` attaching a dev sandbox to the task was
added in the baseline migration, plan 1796759253278 — resolved at run time
by `resolve_task_run` with an ownership check, precedence **task >
chat session > none**, and threaded into the per-run `UserContext`
(`blueprints/runtime.rs::user_ctx`) exactly like the chat path; the
optional `blueprints.skills` column attaching the caller's skills as
the graph's runbooks — a JSON array of slugs, every entry validated
against the caller's skills at save time (foreign or missing names are
a plain 400, duplicates dropped, max 32 entries), copied on duplicate,
instance-local because skills are not part of the settings export —
was added in migration `0005`, consolidated plan §2.4 / P0-1). The
HL2 **scoped grants** (P0-1, migration `0006`) share the
`tool_permissions` table: rows carrying `task_id` + an optional
`arg_pattern` (partial unique indexes replace the flat `UNIQUE(user_id,
tool_name)`; the permanent surface filters `task_id IS NULL` so a
scoped grant never reaches the chat tool loop). `execute_run` threads
the launching task into `RunCtx` (`task_id` + `task_require_green_ci`);
the blueprint runtime skips the park for a scoped grant's tool in that
task's runs only, withheld while `require_green_ci` is set (the head
branch is not human-pushed yet, so CI cannot be verified — fail closed
to the human); each autonomous approval is audited as a
`pending_approvals` row born `approved` with `decided_by =
'scoped_grant'` (column added by migration `0006`; `NULL` = the human
session decision). Operator decision 2026-12-16: PR creation stays a
blueprint output node (`github_create_pr`, human-gated) — no task
toggle exists, and no product surface creates scoped grants in v1; the
machinery is the foundation the schedule autonomy levels (l3) and the
factory board (HL11) wire into. The absolute invariants never move:
`github_create_pr` hardcodes `draft: true`, and no remote git verb
exists):
`GET/POST /api/blueprints`, `GET/PUT/DELETE /api/blueprints/:name`,
`POST …/duplicate`, `GET …/{name}/export` (portable JSON:
name/description/graph/skills, no internal id/timestamps),
`POST /api/blueprints/import` (create from exported JSON, same
validation as create), `GET /api/blueprints/meta/node-types` (each
`tool.*` descriptor carries the agent's `parameters_schema` as
`schema` so the editor can render an args form, plus a palette `hint`
truncated to 80 chars, and since plan 1797432465368 the typed ports —
`input_port_types` (name → type, derived from `parameters_schema`) and
`output_ports` (derived from `Agent::output_schema`). At run time the
runtime resolves each port's `x-extract` JSON pointer against the
agent's `{ok, data}` result and records the typed values under the
node output's `meta.ports`; a pointer miss drops the port with a
`meta.port_warnings` warning and the node falls back to its text
output),
`POST /api/blueprints/:name/run` (SSE run stream; v2 frames
`run_started` / `node_awaiting_approval` for parked `tool.*` nodes; with
`"async_mode": true` or `?async=1` the same POST returns `202` + a JSON
run handle on a background slot — plan 1797854400000 H6),
`GET/DELETE …/runs[/:run_id]`,
`GET …/runs/:run_id/diff?repo=&base=&format=json|patch` (read-only diff
of the run's sandbox repo via `blueprint_runs.sandbox_id`, migration
`0027`, plan 1797854580000 phase 1 — read **inside the run's worktree**
when `blueprint_runs.worktree` (the baseline migration, phase 3) still
exists),
`GET …/runs/:run_id/ci?repo=&sha=&refresh=` (CI summary of the run's
head sha, pure GitHub pass-through, no server-side CI state, plan
1797854580000 phase 4),
`GET/POST …/runs/:run_id/approvals[/:approval_id]` (list/decide parked
tool approvals, plan 1796658886857 §4.2 P1-2), the run-id-addressed
headless read surface `GET /api/runs/:run_id` + `/events?after=&limit=` +
`/artifacts[/:name]` + `/approvals[/:approval_id]` (plan 1797854400000
H6, the baseline migration `run_events` / `run_artifacts`, dual-written from
the run's event stream and cascaded on run delete/prune), and
`/api/tasks*` CRUD plus
`GET /api/tasks/:name/blueprint` and `POST /api/tasks/:name/run` (SSE
run with the task's stored `params`: `input.text` entries become
run-time overrides, other `input.*` entries are merged into the node
config for that run). Tasks list with `params` and `missing_inputs`
(input node ids of the current blueprint with no stored value);
blueprint updates that drop `input.*` nodes prune those entries from
every referencing task's `params`. The scheduler
(`scheduler/routes.rs` + `scheduler/supervisor.rs`, plan 1796658886857
Axis 3, the baseline migration) adds `GET /api/schedules`,
`GET/PUT/DELETE /api/tasks/:name/schedule` and
`POST /api/tasks/:name/schedule/run-now` on top of the same task
resolution (`resolve_task_run`), with `blueprint_runs.source` /
`schedule_id` recording which runs were headless. Scheduled tasks may
use allowlisted v2 `tool.*` nodes: gated calls park on
`pending_approvals` and are decided via the run's approve/deny
routes, and a finished run with `report = "chat_session"` is posted
as an assistant message into the user's most recently active chat
session (`blueprints/routes.rs::deliver_chat_report`). They back the
**Blueprints** editor tab (`static/blueprints-view.js` +
`static/blueprint-editor.js`), the always-visible **Tasks** tab
(`static/tasks-view.js`: list of named tasks, each referencing one
blueprint and its stored input values) and the `/name` slash commands
in the chat composer
(`chat.js` autocomplete over `/api/tasks`). The graph itself is stored
as JSON and validated (DAG, ports, caps) by the pure
`nagent-blueprints` crate before it reaches the DB. Running a
blueprint happens only through `POST …/run` (blueprint or task) — the
slash command opens the referenced blueprint's editor in run mode
prefilled with the task's params; no prompt is ever
executed server-side implicitly.
| `local_list_files` | `local-fs-agent` | `on_read` | Read-only recursive listing of one allowed root (optional glob, `max_files` cap, binary skip list). `root` optional when a dev sandbox is active (plan 1796759253278). Sandboxed: canonicalised paths must stay inside the canonical root. Confirm-on-read (reads the user's disk). Plan 1795894436141 residual §2. |
| `local_read_file` | `local-fs-agent` | `on_read` | Read-only read of one text file under an allowed root, capped at `min(max_file_bytes, max_total_bytes)`. Same sandbox; `..` traversal and symlink escapes refused. `root` optional with an active sandbox. Confirm-on-read. Plan 1795894436141 residual §2. |
| `local_find` | `local-fs-agent` | `on_read` | Find files by basename glob under an allowed root, mtime-desc, own cap (default 1000); binaries included by name. `root` optional with an active sandbox. Confirm-on-read. Plan 1796759253278 §3.7. |
| `local_grep` | `local-fs-agent` | `on_read` | Literal substring search in file contents under an allowed root, optional path glob, line numbers, match/byte caps (no regex in v1). `root` optional with an active sandbox. Confirm-on-read. Plan 1796759253278 §3.7. |
| `local_write_file` | `local-write-agent` (in `all-agents`) | `on_write` | Create/overwrite one text file under an allowed root (`overwrite: true` required for existing files); atomic temp-file+`rename` write preserving permissions; `max_write_bytes` cap; binary extensions refused; writes never go through a symlink. `root` optional with an active sandbox; inside a sandbox the write capability + per-user quota are enforced. Confirm-per-call with content preview. Roadmap P0-4 + plan 1796759253278. |
| `local_edit_file` | `local-write-agent` (in `all-agents`) | `on_write` | Exact `old_string` → `new_string` replacement in one existing file under an allowed root; unique occurrence required unless `replace_all: true`; aborts before writing if the result exceeds `max_write_bytes`; atomic write. Same sandbox as reads; `root` optional with an active sandbox. Confirm-per-call. Roadmap P0-4 + plan 1796759253278. |
| `local_delete_file` | `local-write-agent` (in `all-agents`) | `always` | Delete one file under an allowed root — directories and symlinks refused; full `resolve_target` confinement. `root` optional with an active sandbox; write capability required inside a sandbox. Confirm-per-call. Plan 1796759253278 §3.7. |
| `local_git_worktree` | `local-write-agent` (in `all-agents`) | `on_write` | Chat-session worktree lifecycle (`create` / `list` / `remove`) over the server-side `ChatWorktreeSource` trait (`sandboxes/chat_worktree.rs`): the session id is resolved from the request context (never client-sent), argv is built server-side from validated inputs only (`dest` confined under `git/`, `base` through the diff validator), local git verbs only, branch never pushed. Fails closed without `[sandboxes]` / auth DB. Confirm-per-call. Plan 1797899000000 W1 phase 2. |
| `local_exec` | `local-exec-agent` (in `all-agents`) | `on_args` | Run one allowlisted command (argv array, no shell) with cwd inside the `allowed_roots` sandbox;  `git` read-only verbs plus `fetch`/`pull`; scrubbed child env; per-call timeout + output caps; redacted command rendering (AGENTS.md §6). With an active dev sandbox: cwd confined to the sandbox root only, allowlist from `[sandboxes].allowed_commands`, git write verbs from `[sandboxes].git_write_verbs`, clone/fetch/pull restricted to credential-free https/http URLs, exec capability required. Confirm-per-call. Plan 1796022909851 gap G1 + plan 1796759253278. |
| `config_doc` | `web-agent` (same as `web_fetch`) | Returns the LLM-facing description of the per-user service catalogue. |

Each agent declares its `untrusted_output` policy at the type level
through its `agent_descriptor!` registration (§2.3): pure-local
agents declare `untrusted: false` on the descriptor, every other
agent keeps the default `true`. The same registration declares the
confirmation baseline through the `confirm:` clause (`ConfirmPolicy`:
`never` / `always` / `on_read` / `on_write` / `on_args` — the table's
**Confirm policy** column); agents whose policy is fully declarative
read it through `baseline_confirmation`, the `on_args` agents keep an
argument-aware impl.

The CalDAV plugin (plan 1790963194218 + the B2 follow-up) ships six
LLM tools: the v1 read/add trio plus `caldav_update_event` and
`caldav_delete_event` (v1.1 write tools — the `CalDavClient` exposes
`update()` (PUT with `If-Match: *`) and `delete()`, and both agents
are registered in `AGENT_DESCRIPTORS` under the same `caldav-agent`
feature and the same confirm-on-write policy as `create_event`),
plus `caldav_suggest_slots` (plan P2-7 — a read-only gap
computation over the existing events that proposes free slots
and never writes; it never calls PUT / DELETE).
`caldav_list_calendars` remains a setup-only HTTP endpoint
(`POST /api/integrations/caldav/probe-calendars`), not an LLM tool.
See `docs/integrations/caldav.md` for the operator-facing guide.

The email plugin (plan 1791566269874) ships **six LLM tools +
two setup-only probe endpoints**: the four read tools
(`email_list_inbox`, `email_get_message`, `email_search`,
`email_mark_read`), `email_send` for outbound mail, and
`email_draft_reply` (plan P2-7) which saves a reply as an IMAP
`APPEND` draft and never sends — a draft is reversible, so it
keeps the session override that `email_send` (always-ask) does
not. The IMAP / SMTP wire layer
(`client_imap` / `client_smtp`) ships end-to-end: the
architecture, capability traits, ServiceDefs, configs,
audit rows, and DB migration ship with it. The two
`ServiceDef`s (`email_imap`, `email_smtp`) stay distinct (the
IMAP and SMTP endpoints for the same mailbox often differ) and
use **independent** operator-set hostname allow-lists
(`[email].imap_allowlist` for the five IMAP-side agents + the
IMAP probe; `[email].smtp_allowlist` for `email_send` + the
SMTP probe). The split keeps a permissive read posture from
accidentally exposing a write path.
See `docs/integrations/email.md` for the operator-facing guide.

### 2.5 Direct HTTP routes

[`nagent-server/src/agents/routes.rs`](../../crates/nagent-server/src/agents/routes.rs)
exposes three direct endpoints that bypass the LLM tool loop:

- `GET /v1/agents` — list every registered agent
  (`{"data": [...]}`). Used by the browser to render the
  "Integrations" tab.
- `GET /v1/agents/:name/schema` — one agent's `parameters` JSON
  schema (`{"name": …, "parameters": {…}}`). An MCP tool's argument
  names come from the remote server, so the PR dashboard's "Create
  Stories" prompt reads them back here instead of hardcoding them.
- There is **no** `POST /v1/agents/:name/invoke` route in any build
  (AGENTS.md §9 — no HTTP endpoint may dispatch to an agent by name;
  the permission ladder lives in the tool loop, which invokes agents
  in-process). Agent behavior is covered by in-process tests and the
  `/v1/chat/completions` tool-call flow.

The chat UI does not call agents — it goes through
`/v1/chat/completions` so the SSE stream stays consistent. The one
exception is link previews: `POST /api/chat/link-preview` (auth +
CSRF) is a dedicated endpoint whose fixed handler invokes the fixed
`link_preview` agent in-process and returns the preview object.

### 2.6 Services are not agents

`ServiceRegistry` (`nagent-agents/src/services.rs`) is the catalogue
of *integrations* the user has configured (e.g. "WeatherAPI key").
Agents consume services through `UserContext::secret(service,
field)`. The catalogue is plain data — no I/O — so it lives in
`nagent-agents` for the same reason the rest of the agents
subsystem does.

When the `caldav-agent` cargo feature is on, the registry
contains the `caldav` `ServiceDef` (id `"caldav"`, fields `url`,
`username`, `password`). The runtime probe endpoint
(`POST /api/integrations/caldav/probe-calendars`) lets the
integrations UI discover the user's calendar collection
before saving it; the chat agents read the saved `url` as
the calendar collection URL.

When the `x-agent` cargo feature is on, the registry also
contains the `x_account` `ServiceDef` (id `"x_account"`, six
fields: `access_token`, `refresh_token`, `token_scope`,
`x_user_id`, `x_screen_name`, `token_expires_at`). The OAuth
flow at `/api/auth/login/x/{start,callback,disconnect}`
populates the row at connect time; the `x_timeline` agent
refreshes the token-shaped fields in place on 401 through
`UserContext::update_secret(...)`. See
`docs/integrations/x.md` for the operator-facing guide.

When the `email-agent` cargo feature is on, the registry
contains two `ServiceDef`s: `email_imap` (five fields: `host`,
`port`, `tls_mode`, `username`, `password`) and `email_smtp`
(six fields: the IMAP set plus `from_address`). The two
`ServiceDef`s stay distinct so the IMAP and SMTP endpoints
for the same mailbox can differ (the common case) and the
credentials are not always symmetric. Two setup-only HTTP
endpoints — `POST /api/integrations/email_imap/probe` and
`POST /api/integrations/email_smtp/probe` — validate the
credentials against the per-protocol operator-set
`[email].imap_allowlist` / `[email].smtp_allowlist`
before the user saves them. The SMTP probe additionally
validates the `from_address` with a `MAIL FROM:<addr>`
round-trip; the verdict is cached in the `email_allowed_from`
table (the baseline migration) so the
`email_send` agent can never hand a misconfigured vault row to
an arbitrary envelope sender. See
`docs/integrations/email.md` for the operator-facing guide.

When the `github-agent` cargo feature is on, the registry also
contains the `github` `ServiceDef` (id `"github"`, eight fields:
`personal_access_token` (Password, the implicit `"default"` account),
`username` (Text, filled by the probe), `show_dashboard` (Checkbox),
`dashboard_repos` (Text, JSON array of `"owner/repo"`, the per-user
confidential repo list of the PRs dashboard), `default_account`
(Text, which named account the tools use when no `account` argument
is given), `default_orgs` (Text, JSON array of org logins the
`"default"` account is responsible for in the repo picker), and the
two out-of-band `managed_fields` `accounts`
(JSON array of extra named tokens `{name, token, username, scopes,
orgs}`, capped by `[agents.github].max_accounts`) and `repo_accounts`
(JSON map `"owner/repo" → account name`) — both `echo_on_edit =
false` and never rendered or submitted by the generic integration
form). Each account's `orgs` list drives the repo picker: the owner
list is the union of the selected orgs across accounts and an
owner's repos are fetched with the token of the account that
selected it. The twenty-two read-only plus four write `github_*` agents resolve
the account
through `resolve_account` (explicit `account` arg → saved
`default_account` → `"default"` PAT) and call `api.github.com`
through the shared egress pool with the
`[agents.github].allowlist` (default `["api.github.com"]`). Two
setup-only HTTP endpoints — `POST /api/integrations/github/probe`
(validates the PAT against `GET /user` before the user saves it)
and `POST /api/integrations/github/probe-repo` (tries **all**
accounts against `GET /repos/{owner}/{repo}` and records the winner
in `github.repo_accounts`) — write `github_probe_<outcome>` /
`github_probe_repo_<outcome>` audit rows (the token never lands
on an audit row). Named accounts are managed exclusively through
`GET/POST /api/integrations/github/accounts` and
`DELETE /api/integrations/github/accounts/:name` (audit kinds
`github_account_{add,update,delete}_<outcome>`), which probe each
token with `GET /user` and capture `login` + `X-OAuth-Scopes`
(plan 1795793328177). Write tools (create issue / PR / comment) are
deliberately not registered in v1.

The GitHub plugin also ships **pure-API dashboard endpoints**
that never go through the LLM — the PR list is proxied straight
from the caller's vault token + `dashboard_repos` via
`nagent-github`: `GET /api/integrations/github/prs?repo=&state=&limit=&include_drafts=&account=`,
`GET /api/integrations/github/prs/{owner}/{repo}/{number}`, plus the
repo-picker reads `GET /api/integrations/github/owners?account=` and
`GET /api/integrations/github/owners/{owner}/repos?account=`
(access-scoped owner/repo listing used to tick dashboard repos).
`?account=` is `"all"` (the default on `/prs` — cross-account
aggregation, rows tagged `"account"`, merged by `updated_at` desc,
per-repo errors isolated in `repo_errors`), a named account, or
`"default"`. Draft PRs are excluded unless `?include_drafts=true`
(the PRs tab's "Drafts" checkbox). They back the
"PRs" top-menu tab, which appears when the integration's
`show_dashboard` checkbox is ticked (plans 1795686864347,
1795793328177). See
`docs/integrations/github.md`.

When the `metrics-agent` cargo feature is on, the registry also
contains the `metrics` `ServiceDef` (id `"metrics"`, three fields:
`base_url` (Url, the default endpoint), `default_endpoint` (Text,
the fallback endpoint name), and the out-of-band `managed_fields`
`endpoints` (JSON array of named Prometheus / VictoriaMetrics
endpoints `{name, base_url, host_allowlist, client_cert, client_key,
ca_cert}`, capped by `[agents.metrics].max_endpoints`) — the blob
holds mTLS key material, so it is `echo_on_edit = false` and
managed exclusively through `GET/POST /api/integrations/metrics/endpoints`
and `DELETE …/endpoints/:name` (audit kinds
`metrics_endpoint_{add,update,delete,list}_<outcome>`, endpoint
names only). Endpoints are PER-USER config (decision §7-13): the
operator `[agents.metrics]` section carries egress policy only (no
URL, no cert field). The `query_metrics` agent resolves the
endpoint from the caller's vault, unions the operator allowlist
with the endpoint's own `host_allowlist` (fail-closed, MCP-style),
builds a per-endpoint egress client with the vault-sourced TLS
material, and issues GETs only. See
`docs/integrations/metrics.md`.

The `shortcut` `ServiceDef` (id `"shortcut"`, eleven fields) is
always in the catalogue when the `shortcut-api` cargo feature is on
(part of `all-agents`) — it backs the pure-API Stories dashboard and
probes, not a chat agent. The `shortcut_*` chat agents register only
when the opt-in `shortcut-agent` feature is on (not part of
`all-agents` since plan 1796030114001 — in chat, Shortcut is served
by `mcp_shortcut_*` MCP agents by default).
Auth is dual-mode: the OAuth rows — `access_token` / `refresh_token`
(Password), `token_expires_at`, `token_scope`, `permission_id`,
`auth_mode` (Text) — written by the OAuth flow at
`/api/auth/login/shortcut/{start,callback,disconnect}` (PKCE +
state, `[shortcut_oauth]` config, `credential_oauth_shortcut_*`
audit rows; the callback **merges** its rows so a saved
`api_token` survives) are preferred when present, and the classic
`api_token` (Password, fallback) is used otherwise. The remaining
fields are `username` (Text, filled by the probe), `show_dashboard`
(Checkbox), `default_team` (Text, JSON `{"id","name"}` — the default
group, picked in a dropdown fed by
`GET /api/integrations/shortcut/teams` (proxies `GET /groups`)), and
`story_templates` (Text, JSON array of story shortcuts). The six OAuth rows are
`managed_fields` on the `ServiceDef` — written by the callback
redirect, hidden from the integrations form (the form shows the
connect button + a read-only status and never submits them, so a
plain form save cannot clobber the tokens). The `shortcut_*` agents
resolve the
credential through `UserContext::secret("shortcut", …)` (OAuth
bearer → `Authorization: Bearer …`, API token → `Shortcut-Token:
…`) and call `api.app.shortcut.com` through the shared egress pool
with the `[agents.shortcut].allowlist` (default
`["api.app.shortcut.com"]`); on expiry (`token_expires_at` within
60 s) or a 401 they refresh the token via the token endpoint
(`SHORTCUT_OAUTH_*` env vars) and write the new set back through
`UserContext::update_secret(...)` — the same locked
refresh-in-the-agent pattern as `x_timeline`. Two setup-only HTTP
endpoints — `POST /api/integrations/shortcut/probe` and
`POST /api/integrations/shortcut/probe-teams` — accept either
`api_token` or `access_token` in the body, validate against
`GET /members` / `GET /groups` before the user saves anything, and
write `shortcut_probe_<outcome>` / `shortcut_probe_teams_<outcome>`
audit rows (the credential never lands on an audit row).
`shortcut_create_story` is the first registered **write** tool
(`POST /stories`, confirm-on-write, session override allowed); the
comment wire (`nagent_shortcut::add_story_comment`) is ready but no
`shortcut_add_comment` agent is registered yet, and move/delete
stay out of scope. See `docs/integrations/shortcut.md` for the
operator-facing guide.

When the `mcp-agent` cargo feature is on, remote MCP servers are
registered at **two levels** (plan 1796030114001):

- **Operator level** — `[agents.mcp].servers[]` in the TOML config
  (or the `MCP_SERVERS` JSON env var) lists trusted servers shared
  by all users. At boot, `mcp::register_operator_servers` probes
  each one concurrently (`initialize` + `tools/list` through the
  `rmcp` streamable-HTTP client over the hardened egress client);
  an unreachable server logs a `warn` and contributes zero agents,
  discovery retries lazily on first invoke. One `McpToolAgent`
  per discovered tool is appended to the registry via
  `push_agent_boxed` and to the BM25 router via `ToolsRouter::add`,
  under the name `mcp_<server>_<tool>`. The bearer token comes from
  an operator env var (`token_env`), is sent only in the
  `Authorization` header, and never appears in an error path.
  The BM25 router indexes each agent's **name** with `_` split into
  spaces (plus description + keywords), so a query naming a server
  (`shortcut`, `sandbox`, …) matches every `mcp_<server>_*` tool
  even when the remote description does not mention the server.
  When the LLM calls an unregistered name (e.g. a stale
  `shortcut_list_stories` from before the MCP switch), the tool
   loop's `unknown agent` reply lists up to 3 similar registered
   names (`mcp_shortcut_list_stories`, …) so the model can
   self-correct on the next round. The remote `inputSchema` is
   projected verbatim as the agent's `parameters_schema()`, so the
   central validator (plan P1-7) enforces it before
   `McpToolAgent::invoke`: against a strict schema
   (`additionalProperties: false`) an undeclared key is REJECTED
   with a recoverable tool error — not silently dropped — and a
   scalar supplied for an object schema is rejected, not converted
   to `{}`. External `$ref`s in a remote schema fail closed
   (offline validation, no remote retrieval). `sanitize_args`
   (`agents/mcp/agent.rs`) is kept as a defense-in-depth fallback
   for remote servers whose implementation is stricter than their
   advertised schema; it only ever receives arguments that passed
   central validation. Name collisions are fail-safe:
  per-user server names whose sanitised slug collides with an
  operator server name or another of the caller's rows are refused
  with 409 at the CRUD layer, and at registration time an agent
  name already owned by another server is skipped with a `warn`
  (first registration wins) instead of being shadowed.
- **Per-user level** — the `mcp_servers` table (the baseline migration)
  holds one row per `(user_id, name)` with `url`, `auth_kind`,
  `enabled`, and a JSON `tool_allowlist`. New rows default to
  `enabled = true` (MCP is active by default); `enabled = false`
  unregisters the server's `mcp_<name>_*` agents (zero agents in the
  registry/router/LLM tool surface), and the
  invoke-time check in `McpToolAgent` refuses calls for rows that are
  disabled (covers the cross-user same-name case). The bearer token lives in
  the credentials vault as service `mcp_<name>` field
  `access_token` (`echo_on_edit = false`). CRUD + probe routes
  (`/v1/mcp/servers*`, §1.1) manage the rows and write
  `mcp_probe_<outcome>` / `mcp_server_<create|update|delete>_ok`
  audit rows — never the token. At boot,
  `mcp::register_user_servers_at_boot` re-registers every **enabled**
  row across all users (concurrently, best-effort: an unreachable
  endpoint or a missing/undecryptable vault token logs a `warn` and
  contributes zero agents), so a restart does not drop the
  `mcp_<name>_*` agents from the registry and the BM25 router —
  without it the LLM would get `unknown agent` on a remembered
  `mcp_*` name after a restart. A server that was unreachable at
  boot contributes zero agents; `mcp::ensure_user_servers_registered`
  re-probes such enabled rows lazily on each `/v1/chat/completions`
  request (before the registry is cloned into the tool loop), with a
  60 s per-`(user, server)` cooldown so an unreachable endpoint is
  not hammered on every message — on success the `mcp_<name>_*`
  agents land in the registry + BM25 router immediately and
  `search_tools` surfaces them on the same turn. Registration is
  OAuth-aware on every path (boot, lazy, CRUD):
  `mcp::register_user_server` refreshes the vault access token
  proactively when `token_expires_at` is within 60 s and reactively
  once on an `AuthRequired` initialize failure — registration opens a
  fresh connection, so an expired token otherwise yields zero agents
  while the cached probe client keeps answering (the "list tools
  works, chat routing fails" split). At request time the
  `McpServerSource` hook (installed by the server from the auth
  DB) resolves the row for `UserContext::user_id`, and the
  `McpToolAgent` reads the token per call through
  `ctx.secret("mcp_<name>", "access_token")`; vault secrets are
  **never** forwarded to the MCP server beyond that header.
  With `auth_kind = "oauth"` the row is populated by the
  `/api/auth/mcp/*` round-trip (`mcp/oauth.rs`: RFC 9728 PRM →
  RFC 8414 AS metadata → RFC 7591 DCR → PKCE authorize/callback);
  the agent refreshes the access token itself (proactive on
  `token_expires_at`, reactive once on a 401-looking error) and
  writes the rotated tokens back through
  `UserContext::update_secret` — the same locked
  refresh-in-the-agent pattern as `x_timeline`.

Every server URL — operator or per-user — passes
`EgressClient::validate` (SSRF pre-flight, DNS-rebinding
mitigation, redirect hops re-validated) **and** the per-server
`host_allowlist` (plus the global `[agents.mcp].allowlist`),
fail-closed like the IMAP/SMTP/GitHub allowlists. See
`docs/integrations/mcp.md` for the operator + per-user guide.

#### 2.7 Setup-only helpers

The CalDAV connector is the first feature that ships a
*setup-only* HTTP helper — an endpoint reachable from the
integrations UI but not from the LLM tool loop. The pattern:

- A `ServiceDef` describes the per-user fields the user
  must supply (`url`, `username`, `password`).
- A `POST` endpoint accepts credentials **in the request
  body**, validates the principal host against the same
  allowlist the chat agents use, and returns a list of
  selectable resources (here: PROPFIND results filtered to
  `<C:calendar/>`).
- The UI lets the user pick one, then PUTs the chosen
  resource's href as the saved `url` field through the
  existing `PUT /api/integrations/:id/credentials` flow.
- A `caldav_probe_<outcome>` audit row records the probe
  attempt (host + outcome); the password never lands on
  the audit row.

Setup-only helpers are intentionally **not** registered in
`AGENT_DESCRIPTORS` — the LLM tool loop returns
`"unknown tool"` if a model tries to call them. The
hardening posture is the same as the chat agents
(operator-set allowlist, fail-closed default), but the
endpoint runs on the **server** with the supplied
credentials (not from the vault — the user is choosing
what to put in the vault).

## 3. Tools (LLM function-calling integration)

**Files:** `crates/nagent-server/src/llm/`,
[`crates/nagent-agents/src/agents.rs`](../../crates/nagent-agents/src/agents.rs)
(the trait side).

The **full tool-loading schema** — boot-time registry + BM25 router build,
runtime per-user MCP registration (boot, CRUD, and lazy at request time),
and the per-round `tools=[]` projection with diagrams — lives in the
sub-document [`docs/architecture/tool-loading.md`](architecture/tool-loading.md).
The sections below summarise the pieces this file owns.

The "tools" subsystem is the bridge between the agent
implementations (§2) and the upstream LLM: how agents are exposed
as OpenAI-style callable tools, how the LLM's tool-call deltas are
parsed, and how the resulting dispatch is woven into the SSE
response stream.

### 3.1 Exposure

Plan 1791317253718: instead of projecting every agent into a
flat `tools=[]` on every round, the LLM sees a small dynamic
surface composed of four sources via
`llm::proxy::build_tools_for_round`:

```
[search_tools] + pinned + router_pre_select(top_k_naming) + already_discovered(session)
```

1. `search_tools` is the user-facing tool-discovery meta-agent
   (the Anthropic-style "tool search" pattern). It is always
   present. Its results carry each hit's **name + description +
   full JSON Schema** (the router stores the schema at index
   time), so the LLM can emit the call on the very next round
   without a second discovery hop. Since plan 1796053196518
   phase 3, the payload also carries the caller's BM25-matching
   enabled **skills** under `data.skills` (`load_with:
   "load_skill"`), so a skill hidden by the injected block's cap
   is still discoverable.
2. The BM25 pre-selection over the latest user message is
   produced by `nagent_agents::tools_router::ToolsRouter` — a
   small hand-rolled BM25 (no stemming, no embeddings; matches
   the crate's "no external services" posture) that scores
   `name + description + keywords` against the query. The name
   is the strongest signal: it is repeated 3× in the indexed
   document (BM25 term-frequency boost) and a query that is a
   substring of the normalised name gets a further ×3 boost, so
   naming a tool ("shortcut create story") beats description
   coincidences (`caldav_create_event` on the token "create").
   Default `top_k` = 5. Remote MCP tools (`mcp_<server>_<tool>`,
   plan 1796030114001) are indexed like any other agent
   (`ToolsRouter::add` on registration, `remove_prefix` on
   unregister), so the router sees them without a special case.
3. The per-session
   `llm::discovered_tools::DiscoveredTools` store tracks the
   tool names the LLM has already invoked in the current
   `chat_session_id` so the round-level rebuild keeps the
   discovered JSON Schemas live (most upstreams forget tools
   that disappear from `tools=[]` between rounds). A successful
   `search_tools` dispatch also records every tool name it
   **returned**, so a discovered-but-not-yet-called tool is
   present in the next round's `tools=[]` and the model can
   actually emit the call (closing the search → cannot-call →
   search loop on constrained-decoding backends).
4. While a dev sandbox is attached to the request, the read-only
   `local_*` tools (`SANDBOX_PINNED_LOCAL_TOOLS` in `llm::prompt.rs`)
   are pinned into every round's `tools=[]`, right after
   `search_tools`. The sandbox hint (`build_sandbox_hint`) names
   `local_*` tools, and the serving layer rejects any tool call
   whose name is absent from the request's `tools=[]` (the rejected
   block comes back as plain text and is counted in the upstream
   metrics) — pinning keeps the hint truthful on every round,
   including round 0 where the router has no query yet. Write/exec
   `local_*` tools are not pinned; they load via `search_tools` on
   demand. Unregistered pinned names are skipped, so a build
   without the `local-fs-agent` feature pins nothing.

`AgentRegistry::tools_schema()` is still available as a static
helper for `/v1/agents` and debugging; the round-level helper
sits next to it and is what `chat_completions` actually calls.

The proxy (`llm/proxy/mod.rs::chat_completions`) merges the dynamic
array with the client-supplied `tools`, server tools take
precedence on collision, and injects the result into the
upstream request body on every round. The tool loop
re-applies the same builder before each round-after-the-first so
the pinned set + router hits + discovered tools stay
authoritative.

### 3.2 The tool loop

[`llm::tool_loop::run_tool_loop`](../../crates/nagent-server/src/llm/tool_loop.rs)
drives the per-chat-completion round trip:

1. Open (or reuse) an upstream `/v1/chat/completions` connection.
   The round-open POST goes through `post_round_with_retry` (AR2):
   retryable failures — connection-level errors (refused / timeout /
   DNS) and 5xx / 429 responses — are retried with exponential
   backoff (`[llm].retry_backoff_ms * 2^(n-1)`, up to
   `[llm].max_retries` attempts) before the turn fails. A 4xx (except
   429) is the upstream rejecting the request and is never retried;
   mid-stream failures are handled by the stream drain in step 2, not
   here.
2. Drain the SSE byte stream (`llm::sse::drain_upstream_round`),
   buffering every `tool_calls` delta and forwarding everything
   else verbatim to the client channel.
3. If the LLM emitted one or more tool calls, dispatch them through
   `AgentRegistry`, append a `role: "tool"` message with
   the result, and loop. Since consolidated plan §1.3 P1-1 the
   round's **independent** calls dispatch concurrently: the loop
   classifies the calls in the model's order (cheap synthetic-error
   paths, the search-loop guard, the permission ladder), spawns each
   ungated dispatch as a `tokio` task, and collects the results in
   the original call order — the upstream still sees the same
   `assistant{tool_calls} + tool{results}` sequence and a panicking
   agent degrades to a tool error instead of aborting the stream.
   The first call that needs confirmation still parks the round
   (N5: the calls after it are dropped, never dispatched); the calls
   before it run as usual. On every successful dispatch, record
   the agent name into the per-session
   `llm::discovered_tools::DiscoveredTools` store so the next
   round's `tools=[]` keeps the schema live (and, for
   `search_tools`, every returned hit name too — see §3.1).
   Anti search-loop guard: after 3 consecutive rounds whose only
   tool calls are `search_tools`, the loop (a) answers each further
   search with a synthetic `[stop]` tool result telling the model to
   call one of the already-returned tools by its exact name or answer
   the user, and (b) **removes `search_tools` from the outgoing
   `tools=[]`** (`build_tools_for_round_opts` with
   `include_search_tools=false`, including from the carried-over
   array) so constrained-decoding backends cannot emit the call at
   all — `max_rounds` (default 64) stays as the last-resort runaway
   guard. Unknown tool names now get an explicit "do not retry this
   name" error when no similar tool is registered.
4. Before each round-after-the-first that opens a fresh upstream
   connection, rebuild the outgoing body's `tools=[]` via
   `build_tools_for_round` with the live router, the per-session
   discovered set, and the `tool_calls` history (the
   round-after-discovery gap fallback).
5. When the LLM emits `finish_reason: "stop"` (no tool calls),
   close the channel with `data: [DONE]\n\n`.

Round 1 reuses the body stream the proxy already opened; round
1+ open their own connection through the shared `reqwest` client.
The function returns when the conversation is complete or when an
unrecoverable error occurs; either way `tx` is dropped before
return so the axum body stream terminates cleanly.

### 3.3 Dispatch and the indirect prompt-injection rule

For every tool call the LLM emits:

1. Look up the agent by name in `AgentRegistry`. Unknown names
   produce a synthetic tool-result error fed to the LLM so the
   model can recover, not a 500 to the browser. Malformed JSON
   arguments are a recoverable tool error too — they are never
   silently converted to `null` and dispatched.
2. **Schema validation (plan P1-7)** — the parsed arguments are
   validated against the agent's `parameters_schema()` by the
   shared read-only validator
   (`nagent_agents::validate_agent_args`,
   `nagent-agents/src/args_validation.rs`) BEFORE any permission
   override, `requires_confirmation`, pending-approval creation or
   `invoke`. Invalid arguments become a bounded, redacted tool
   error (tool name + at most three safe field paths / failed
   keywords + a retry hint — never raw argument values, model-
   supplied key names or schema dumps, AGENTS.md §6) and are
   logged as an `invalid_args` debug event. The validator never
   mutates the arguments: no coercion, no default insertion, no
   unknown-key stripping. A broken server-side schema (invalid
   JSON Schema, unresolved external `$ref`) fails closed with
   `AgentError::AgentFailed` — remote reference retrieval is
   disabled (`jsonschema` offline mode), local `#/$defs/…`
   references only.
3. Build a `UserContext` for the authenticated user and current chat
   session. The current implementation creates a new context for
   each policy check and invocation; credential injection and
   per-turn history are not yet wired (see §4, Phases 0 and 2).
4. If `Agent::requires_confirmation(ctx, args)` returns
   `NeedsConfirmation { reason }`, emit `role: "tool"` with the
   reason verbatim — the LLM is expected to ask the user in plain
   text, and the next round will see `Allow`.
5. Otherwise call `Agent::invoke(ctx, args)`, JSON-encode the
   result, and emit it.
6. If `Agent::untrusted_output()` is `true`, wrap the
   `role: "tool"` content in an untrusted-input fence before
   sending the next round's request body to the upstream.

The cross-agent confirmation policy (e.g. "`web_fetch` after
`read_document` requires user confirmation") lives in the agent's
own `requires_confirmation` impl — the tool loop does not need to
know agent names. The current loop does not preserve invocation
history between calls, so this policy is not reliably enforced yet
(see §4, Phase 0).

### 3.4 SSE framing

The loop pushes output into the client channel as either verbatim
upstream SSE bytes or locally synthesised `event: tool_call` /
`event: tool_result` frames. The forwarder in `llm::sse` keeps
the upstream `[DONE]` sentinel private (it swallows any `[DONE]`
it sees from upstream and emits its own sentinel when the
conversation actually completes) so the browser cannot cut the
response mid-loop and drop subsequent `event: tool_call` /
`event: tool_result` frames. The regression is documented inline
in the file.

Every `tool_result` frame carries the **full** payload to the UI and is
persisted whole in `chat_tool_events.content_full` (the baseline migration,
served back by `GET /v1/chat/session/:sid/tool-events` so a reload
re-renders the complete flow). It also carries `duration_ms`, the
wall-clock time spent inside `Agent::invoke` — `null` when nothing was
dispatched (denied, blocked, unknown tool). The same value is persisted
in `chat_tool_events.duration_ms` (the baseline migration) and served back by
the tool-events route, so the badge survives a reload; the value is
`NULL` for the refused/blocked rows, matching the frame. The chat UI
renders it as a badge on the tool entry, live and after a reload, so the
user can tell a fast lookup from a long `local_exec` run. The `role: "tool"` message pushed into
the next round's prompt is produced by `llm::tool_output`: when
`[llm].tool_prompt_summarize` is on and the payload exceeds
`[llm].tool_prompt_max_chars`, it is replaced by a structured summary
(tool name, size, error lines, tail) recorded in `content_llm`. The
`context_usage` frame also carries `suggest_compact` once `pct` reaches
`[llm].context_warn_pct`; the header pill then offers a one-click
`POST /v1/chat/session/:sid/compact`, which flags the session in
`LlmState::compact_requests` so the next turn compacts its history once
regardless of `auto_compact_threshold_pct`.

### 3.4.1 Permission flow (chat-only)

When an agent's `requires_confirmation` returns
`NeedsConfirmation`, the tool loop now pushes a `PendingApproval`
entry into a per-session [`PermissionStore`](../../crates/nagent-server/src/llm/permission.rs)
keyed on the tool call id, and emits an enriched `tool_result`
SSE frame carrying `needs_approval: true` plus a pre-formatted
`prompt` object (`title`, `body`, `danger` ∈ {`low`,`medium`,
`high`}) so the chat UI can render an inline approval card with
three buttons.

- **`Agent::requires_confirmation`** trait contract is preserved;
  the bypass happens at the tool-loop call site by checking the
  session-wide override set before consulting the trait method.
- **Chat route intercept**: `llm::proxy::chat_completions` runs
  the user's latest message through
  `parse_decision_prefix` BEFORE the upstream round begins. On a
  recognised sentinel (`[APPROVE:tool_call_id]`,
  `[APPROVE_ALWAYS:tool_name]`, `[APPROVE_PERMANENT:tool_name]`,
  `[DENY:tool_call_id]`), the
  route drives the matching action:
  - `Approve`: pop the pending entry, invoke the agent directly
    with `force_allow` semantics (no `requires_confirmation`
    check), emit synthetic `tool_call` / `tool_result` SSE
    frames, and append the matching `tool_calls[]` +
    `role: "tool"` entry to the body so the LLM summarises.
  - `ApproveAlways`: insert `tool_name` into the session's
    override set; if a pending entry exists for that name, drive
    it as `Approve`; otherwise let the LLM ack on the next round.
  - `ApprovePermanent` (plan 1796470390095): like `ApproveAlways`
    for the current session, plus a persistent per-user row in the
    `tool_permissions` table (the baseline migration) when the tool is
    registered, the operator kill-switch
    `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS` is on, and the agent has
    not opted out via `Agent::allow_permanent_override()`
    (`email_send` and destructive MCP tools opt out). Audit row
    `tool_permission_grant` (target = tool name). The tool loop
    loads the caller's grants once per chat request, so revocation
    from Settings → Tools (`DELETE /api/tool-permissions/:tool_name`,
    audit `tool_permission_revoke`) takes effect on the next
    request. A forged or stale sentinel degrades to the session-only
    override — it can never elevate a pinned or unknown tool.
  - `Deny`: drop the pending entry and emit a synthetic
    `tool_result { ok=false, content="Utilisateur refusé" }`; the
    LLM picks the denial up as a normal tool error and writes a
    one-line acknowledgment.
- **Stale or unknown id** (`[APPROVE:abc]` where `abc` was never
  registered): the chat route emits a synthetic tool error
  (`[error] approval expired or unknown; please ask the user
  again`) so the LLM can re-prompt.
- **Persistence**: `PermissionStore` is in-memory only and is
  cleared on session mint. A server restart drops both pending
  entries and session overrides, matching the LLM-mediated path's
  own lack of state. The **permanent** grants (plan 1796470390095)
  are the exception: they live in `nagent_db` (`tool_permissions`)
  and survive restarts. Scoped grants (HL2, migration `0006`) share
  the table but never reach this path: `list()` / `has()` filter
  `task_id IS NULL`, and the task-scoped auto-approvals they would
  enable are checked only by the blueprint runtime against the run's
  own task (no product surface creates them in v1).

#### 3.4.2 Per-call strict, user-only authority (plan 1791834996882)

The user is the sole authority for executing a gated tool. The
LLM must never be able to run a gated tool without an explicit
user click (or a "Toujours pour cette session" opt-in already
recorded for that tool).

- **Default-deny posture.** Every gated call requires one user click.
  The cross-tool rule that used `web_fetch` as a fallback after
  `read_document` is removed — the allowlist is now the only host-
  level bypass, and an unallowed host still refuses the tool.
- **New approval modal.** The chat UI now shows a modal (the `<dialog>` in
  `crates/nagent-server/src/static/index.html`) for every gated call. The user
  clicks "Autoriser" or "Toujours pour cette session" to approve; the button row is set
  to pending before the tool runs, and the LLM waits for the user's response.
- **Strict per-call.** Every gated call requires one user click.
  The previous "first-call refuses, same-turn re-call allows"
  shortcut (`ctx.was_invoked(self.name())`) is closed: every
  `requires_confirmation` override now returns `NeedsConfirmation` unconditionally on the first call, and the LLM does not get a continuation round until the user decides.
  The trait method `UserContext::was_invoked` / `record_invocation` is kept for one release (the cross-tool `web_fetch` after `read_document` check still uses it) and is scheduled for removal in a follow-up cleanup.
- **Round halts on first gated call.** When a gated call is
  refused, the tool loop pushes the `PendingApproval` entry,
  emits `tool_result { needs_approval: true }` plus a
  `round_paused` SSE frame, and returns from `run_tool_loop`
  without scheduling another Ollama round. Other tool calls the
  LLM issued in the same round are not dispatched; per N5
  (consolidated plan §3.3 / backlog P0-1) each gets a
  `chat_tool_events` row with `decision: "dropped"` (migration
  `0038`) and the approval frame carries them in a `dropped`
  list, so the chat UI warns on the card and re-renders the
  entries on reload instead of dropping them silently.
- **Session-override button** ("✓ Toujours pour cette session")
  is the only click-skip path. The tool loop's `force_allow`
  check honours `Agent::allow_session_override()` (default
  `true`) before consulting the session override set, so a tool
  can opt out of the bypass. `email_send` overrides to `false`
  and stays pinned to always-ask — even after a previous
  `[APPROVE_ALWAYS:email_send]` click, every subsequent send
  surfaces the inline approval card.
- **Explicit refusal message.** The synthetic `role: "tool"`
  message the LLM sees on the refused round tells it to wait,
  not to re-call the tool, and not to call any other tool. The
  LLM resumes only when the user clicks Approve.
- **Reload during a paused round.** The persisted `tool`
  history row carries `needs_approval: true` + the `prompt`
  body; on reload, `chat.js::rehydratePausedState` re-applies
  the paused state to the most recent user bubble and disables
  the chat input until the user clicks a decision button.

The detailed wire-level diff lives in plan
`.kilo/plans/1791834996882-user-driven-tool-permission.md`.

### 3.5 Hardening

- **Privacy** — `llm::privacy` is the boundary that strips
  per-user PII from outbound log lines and from any request body
  forwarded to the upstream. The rule is the same for every
  upstream call: tool calls don't add privacy risk, they just
  get the same treatment.
- **Rate limit** — the shared `/v1/*` envelope
  (`http::llm_guards::llm_rate_limit_middleware`) caps per-IP LLM
  traffic. The auth subtree has its own dedicated limiter at
  `auth::login_rate_limit`.
- **Schema validation** — the agent's `parameters_schema()` is the
  only schema the upstream ever gets. There is no client-supplied
  schema for server tools, and the tool loop never builds
  request bodies on the client's behalf. The same schema is also
  the server-side enforcement contract: every production dispatch
  path (chat tool loop, approval replay, nested subtasks, blueprint
  `tool.*` nodes and `input.*` providers, the fixed link-preview
  handler, the post-write verify hook) validates the arguments
  against it first via `nagent_agents::validate_agent_args`
  (plan P1-7), so malformed or hallucinated arguments never reach
  confirmation logic, approval storage, side effects or
  `Agent::invoke`. Parked approvals are revalidated immediately
  before the approved `invoke` — a validation from park time is
  never trusted across the approval boundary.

## Cross-cutting

- **Configuration** — every runtime setting is either a Cargo
  feature, an env var, a Dockerfile build arg, or a TOML file
  passed via `--config <path>`. See `README.md` §"Configuration"
  for the precedence table (`env > TOML > default`).
- **Tests** — agent unit tests live next to each agent
  implementation; integration tests live under
  `crates/nagent-server/tests/`; the boot path is exercised
  through `crates/nagent-server/src/testing.rs`
  (feature-gated behind `test-util`).
- **Boot** — `app::build_app` is the single composition root that
  builds `Arc<AppState>` from a `&Config`. Tests can swap pieces
  in/out through `testing` instead of re-implementing the chain.
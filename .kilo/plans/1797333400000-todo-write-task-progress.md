# Plan — `todo_write`: per-session task-progress tool (Kilo `task_progress` / Claude `TodoWrite` equivalent)

Status: written 2026-12-15 against HEAD `ebc02a8`. Dedicated plan for
the consolidated global plan item **P1-8** (§5 of
`1797281405596-consolidated-global-plan.md`), prioritized 2026-12-15
per operator instruction. Naming is an operator decision: the tool is
`todo_write` (Claude's `TodoWrite` spelling), mimicking Kilo Code's
`task_progress` (visible todo state).

**Phase 4 surfaces implemented 2026-12-15** (strip + inline cards +
hydrate endpoint; the Deno verify script `scripts/verify-todo-widget.ts`
is still outstanding). **Phases 1–3 implemented 2026-12-15** (working tree; phase 4 stays
gated on the tooling-view rework). Deviations from the plan as
written, all recorded here:

1. **Store key is `(user_id, session_id)`, not the bare session id**
   (§3.2). `UserContext::chat_session_id` comes from the client
   `X-Chat-Session-Id` header and the tool loop threads it into the
   context WITHOUT a DB round-trip (message persistence verifies the
   binding separately and only warns on mismatch). An in-memory store
   keyed by the bare sid would let user B replay user A's header and
   read/clobber A's list — and the compaction re-injection would
   surface A's list inside B's request. The composite key makes the
   leak structurally impossible (the DB layer's `for_user` posture);
   the e2e asserts the replay case.
2. **The store lives in `nagent-agents/src/agents/todo_store.rs`
   (always compiled), the agent in the feature-gated `todo_write.rs`**
   (§3.2). `app.rs` builds the store unconditionally and
   `LlmState` / `build_registry` reference the type in every feature
   configuration (the plan's own wiring sketch requires it); the
   `todo-write-agent` feature gates only the agent + its registry
   push.
3. **Round-0 discoverability** (§3.3/§5.2): the plan assumed the
   first round carries the BM25 pre-select. The actual round-0 design
   (plan 1791317253718, `proxy.rs` `build_tools_for_round` with an
   empty query) ships the discovery surface only (`search_tools` +
   pinned) for EVERY non-pinned tool; `todo_write` joins `tools=[]`
   from round 1 on via the three converging paths (BM25 on a
   todo/plan-y message, `DiscoveredTools`, `tool_calls[]` history
   names). The e2e asserts the real behavior; no round-0 change was
   made (pre-selecting schemas on round 0 would pay the token cost on
   every session, the same objection as pinning).
4. **Re-injection sites** (§3.4): applied at the reactive-after-400
   funnel and the in-loop proactive funnel (the manual `/compact`
   path forces the proactive funnel via `force_compact`, so it is
   covered by construction — the `CompactRequests` consumption site
   IS the proactive block). `pre_send_shrink` has no summary message
   to append to, so it injects the block as a standalone system
   message at the head system region (still "system at head": later
   `split_units` counts it as a system message and the L7 rebuild
   preserves it with the other head blocks). `summary_with_todos`
   skips the append when the head already carries the block (no
   duplicate when shrink + compaction land in the same turn).
5. **The e2e turn spans three rounds** (§5.2): the proactive
   compaction fires BETWEEN tool rounds (a round's own tool round is
   appended to the body only after the check), so a two-round turn
   compacts on the final round — after the last request was sent —
   and the compacted body is never observable. The mock emits a
   second harmless tool call so round 2 carries the compacted body.

**Phase 4 (the chat widget) is the last phase and is GATED**: the
operator must first rework the tooling view, which carries notable
inconsistencies to verify (operator note 2026-12-15). Phases 1–3 ship
without any UI work — the tool surfaces through the generic tool trace
in the meantime.

## 1. Problem and goal

The LLM has no way to keep a working task list. Today:

- **No tool exists.** The registry (`AGENT_DESCRIPTORS` in
  `crates/nagent-agents/src/agents.rs`, server glue
  `agents::build_registry` in `crates/nagent-server/src/agents/mod.rs`)
  has no `todo` / `task_progress` / checklist tool.
- **Plan/Apply (H4)** produces a one-shot plan for human review — not
  a living list the model updates across rounds.
- **The Tasks tab** (`/api/tasks`) is observability for scheduled
  tasks / blueprints / cron — not model-driven state. The
  reasoning-controls comparison table claimed "task progress list →
  mostly covered" via that tab; that is optimistic: observability is
  not a todo the LLM holds.
- **Markdown emulation** (`- [ ]` lines in prose) is the only current
  mechanism — `static/github-prs.js` even falls back to it explicitly.
  Nothing is structured, nothing survives compaction, nothing is
  renderable.

Goal: a `todo_write` tool that lets the model create and maintain a
bounded checklist **per chat session** — full-replacement semantics,
echoed in full on every call, re-injected after every compaction so
the model never loses its place, and (phase 4, gated) rendered in the
chat. This is the phasing substrate for pillar A (dev-harness
multi-step runs) and pillar B (everyday multi-step requests).

## 2. Measured state anchors (2026-12-15)

| Anchor | Where | Why it matters |
| --- | --- | --- |
| Descriptor table + `from_config` walk | `nagent-agents/src/agents.rs` `AGENT_DESCRIPTORS` (~1813), `AgentRegistry::from_config` (~1572) | Registration path; one cargo feature per agent |
| Server-side agent construction precedent | `agents::build_registry` (`nagent-server/src/agents/mod.rs:684`) takes `document_store` / `chat_sessions` / `credentials_key`; `read_document` is pushed via `push_agent_boxed` | The `TodoStore` is server-built and shared, same pattern |
| Per-round tools rebuild | `llm/proxy.rs` `build_tools_for_round_opts` (1229): `search_tools` + pinned + BM25 pre-select (top 5) + discovered + history names | Round-1 discoverability of `todo_write` |
| Schema-cache trap already solved | `DiscoveredTools.add(sid, name)` recorded after dispatch (`llm/tool_loop.rs:1709`, store in `llm/discovered_tools.rs`) | After the first `todo_write` call the tool stays in `tools=[]` for the session — no new code needed for round 2+ |
| Session id on the agent side | `UserContext::chat_session_id: Option<Uuid>` (`nagent-agents/src/agents.rs:984`) | The store keys on it; `None` (headless/no session) fails closed, `read_document` precedent |
| In-memory per-session store pattern | `DiscoveredTools` = `Arc<Mutex<HashMap<Uuid, …>>>` on the LLM state | `TodoStore` mirrors the shape and lifetime |
| Compaction funnels | `pre_send_shrink` (`llm/tool_loop.rs:2086`, called from `proxy.rs:665`), in-loop proactive (~`tool_loop.rs:826`), reactive-after-400 (~`tool_loop.rs:610`); all through `summarize_history` + `compacted_messages` (`nagent-llm/src/context_budget.rs`) | The re-injection hook applies to every funnel |
| L7 store rebuild | `chat_messages.tool_calls` persistence (migration `0039`) + `proxy.rs` rebuild from the store | The last `todo_write` call + result replay on reload — self-healing without persistence |
| Plan mode | `PLAN_MODE_TOOLS` (`llm/prompt.rs:90`), `filter_tools_for_plan_mode` (`tool_loop.rs:1886`), per-call enforcement (1231) | `todo_write` joins the allow-list (decision D5) |
| Renderable tools today | only `get_weather` → `chat-weather-card` (`static/chat/tools.js:327,556`) | Phase 4 follows this precedent; everything else is the generic trace |
| Feature plumbing | `nagent-server/Cargo.toml` `[features]` (10) + `all-agents` (80) forwarded to `nagent-agents/all-agents`; Makefile `run*` targets use `--features all-agents` | New `todo-write-agent` feature joins `all-agents` — **no Makefile change** |

## 3. Design

### 3.1 Tool surface — one tool, full replacement

**Name**: `todo_write`. No `todo_read` in v1 (decision D4): every call
returns the full list, and the re-injection (3.4) covers the compaction
gap, so a read tool would only add a round-trip.

**Schema** (full replacement, hard caps — Claude `TodoWrite` shape):

```json
{
  "type": "object",
  "properties": {
    "items": {
      "type": "array",
      "maxItems": 20,
      "items": {
        "type": "object",
        "properties": {
          "content":  { "type": "string", "maxLength": 280 },
          "status":   { "type": "string", "enum": ["pending", "in_progress", "completed"] },
          "priority": { "type": "string", "enum": ["high", "medium", "low"] }
        },
        "required": ["content", "status", "priority"],
        "additionalProperties": false
      }
    }
  },
  "required": ["items"],
  "additionalProperties": false
}
```

**Semantics**:

- Every call **replaces** the entire list (decision D1). No patch /
  merge semantics — simpler and far more reliable for small or
  quantized models. An empty `items` array clears the list (allowed).
- **Exactly one `in_progress`** item (decision D2): more than one is a
  hard validation error with a corrective message fed back as the tool
  result (`todo_write: multiple items are in_progress — keep exactly
  one; mark the finished one completed first`). The loop feeds
  `AgentError` back and the model retries — the existing recovery
  path.
- All three fields required per item — forces explicit phasing.
- Caps: 20 items × 280 chars ≈ 5.6 KB worst case per echo — bounded,
  no truncation surprises.

**Tool result** (JSON string, `untrusted_output() = false` —
deterministic echo, same posture as `calculate` / `get_datetime`):

```json
{"ok": true, "data": {"items": [...], "progress": "2/5 completed"}}
```

The `progress` summary line is the model's cheap "where am I" signal
on every round without re-reading the whole list.

**Description** (the adoption guidance lives here — no extra
system-prompt tokens, Claude precedent; English per AGENTS.md §1):

```
Create and maintain the session task checklist — the working plan for
the current conversation.

Use it proactively when: the request involves 3+ distinct steps or
phases; the work spans multiple tool rounds (research → change →
verify); the user asks to plan, break down, or track work.

Do NOT use it for: single-step or trivial requests; purely
informational answers.

Rules:
- Every call REPLACES the whole list — always send the complete set
  of items, never a partial update.
- Exactly one item may be "in_progress"; mark it "completed"
  immediately after finishing it, then promote the next.
- Keep each item short and self-contained (one line); priority is
  high | medium | low.
- An empty array clears the list.
- The full list is returned on every call — it is your memory of
  where the work stands; re-read it before choosing the next step.
```

**Keywords** (`Agent::keywords()`, BM25 pre-select): `todo`, `task`,
`checklist`, `plan`, `phases`, `steps`, `progress`.

### 3.2 State — `TodoStore` (in-memory, server-built, shared)

New module `crates/nagent-agents/src/agents/todo_write.rs`:

```rust
pub struct TodoItem { content, status, priority }   // serde, enums
pub struct SessionTodos { items: Vec<TodoItem>, updated_at: chrono::DateTime<Utc> }

#[derive(Clone, Default)]
pub struct TodoStore {
    inner: Arc<Mutex<HashMap<Uuid, SessionTodos>>>,
    order: Arc<Mutex<VecDeque<Uuid>>>,   // FIFO eviction order
}
```

- **Shape and lifetime mirror `DiscoveredTools`** (`llm/discovered_tools.rs`):
  in-memory, no DB, no migration, **no encryption** — the content is
  ephemeral model-authored working state, not a user secret (if v2
  adds persistence, the AGENTS.md §6 redaction scan applies on write,
  mirroring PM1).
- **Bounded**: FIFO eviction at 512 sessions (`order` deque + map),
  so a long-lived server cannot grow unbounded. `clear_session(sid)`
  exists for a future session-delete hook (not wired in v1 — optional
  follow-up).
- **Keying**: `UserContext::chat_session_id`. `None` (headless run
  without a bound session) → `AgentError::AgentFailed("todo_write: no
  chat session bound")` — fail-closed, the `read_document` precedent.
- **Wiring** (the `read_document` / `DocumentStore` precedent —
  the descriptor factory cannot reach server state):
  1. `app.rs` builds `let todo_store = Arc::new(TodoStore::new());`
  2. passed into `agents::build_registry(...)` as a new parameter →
     the agent is constructed there via `registry.push_agent_boxed`
     (NOT via `AGENT_DESCRIPTORS`, since it needs the store);
  3. the same `Arc` lands on the LLM state struct that already carries
     `tools_router` / `discovered_tools` (wired in `app.rs:527-556`)
     so the tool loop can read it for re-injection (3.4) and a future
     read API.
- **Registration feature**: new cargo feature `todo-write-agent` on
  both `nagent-agents` and `nagent-server`, included in `all-agents`
  on both. The Makefile `run*` targets already use `--features
  all-agents` — **no Makefile change** (AGENTS.md §5: doc surfaces
  are the `docs/architecture.md` feature column, updated in the same
  commit).

### 3.3 Permissions and tool-loop posture

- `requires_confirmation → ConfirmationDecision::Allow`: session
  state only — no world mutation, no egress, no secrets, reversible
  by the next call. Same posture as `calculate` / `project_recall`.
- `allow_session_override` / `allow_permanent_override`: moot under
  `Allow`; left at defaults.
- **Plan mode**: `todo_write` joins `PLAN_MODE_TOOLS` (decision D5) —
  it is a session-state write, not a world mutation, and phasing a
  plan is exactly what Plan mode is for (Claude Code allows
  TodoWrite in plan mode). `filter_tools_for_plan_mode` and the
  per-call enforcement at `tool_loop.rs:1231` then keep it.
- **Round-1 discoverability** (decision D6): BM25 pre-select via the
  keywords above (a user message containing "plan"/"todo"/"checklist"
  pulls it into `tools=[]` automatically) + the `search_tools`
  fallback. **No pinning** — pinning would pay the schema token cost
  on every round of every session, including the vast majority that
  never phase anything. Round 2+ persistence is free: the existing
  `DiscoveredTools.add` after dispatch keeps the schema in `tools=[]`
  (the schema-cache trap is already solved — verify in e2e, 5.2).

### 3.4 Context engineering — compaction re-injection (phase 2)

The one real failure mode of an in-memory todo is compaction eating
it. Fix: after **every** compaction funnel, re-inject the current
list as a fenced block appended to the compaction summary message
(appended to the summary's content rather than a new system message,
so the "system blocks at the head" ordering invariant of the L7
rebuild is untouched):

```
<todo_list source="todo_write">
- [completed] clone the repo
- [in_progress] run the test suite
- [pending] fix the flaky fixture
Progress: 1/3 completed
</todo_list>
```

- Helper `reinject_todo_block(messages, store, sid)` in
  `llm/tool_loop.rs`; applied at all three funnels: `pre_send_shrink`
  (2086), in-loop proactive (~826), reactive-after-400 (~610), and —
  at implementation time — the manual `/compact` path (locate the
  `CompactRequests` consumption site; same helper).
- Bounded: lists longer than 10 items are truncated to the 10 most
  relevant (in_progress first, then pending, then completed) with a
  `… N more` count line.
- **L7 synergy**: `chat_messages.tool_calls` persistence (migration
  `0039`) already replays the last `todo_write` call + result on
  reload — the state is self-healing across restarts even with the
  in-memory store lost, because full-replacement semantics mean the
  model re-emits the whole list on its next call anyway. The
  re-injection is the bounded, always-current guarantee on top.

### 3.5 Chat surface — the in-progress todo view (phase 4 — GATED, last)

**Blocked on the operator reworking the tooling view** (notable
inconsistencies to verify first — operator note 2026-12-15). Until
then the tool surfaces through the generic tool trace, which is
acceptable for phases 1–3.

The phase-4 deliverable is **two distinct surfaces**, not one card:

**A — the in-progress todo strip (the primary deliverable).** A
persistent, collapsible "current todo" view at the top of the chat
(sticky, above `#chat-messages` content — ordering vs the X1 phase-3
filter bar decided during the view rework), showing the **latest**
list for the session: one row per item, status glyph, priority chip,
strikethrough on completed, the single `in_progress` highlighted,
`n/m` progress header. It updates in place on every `todo_write`
result frame (the SSE tool-result plumbing `chat/tools.js` already
consumes for the weather card, `static/chat/tools.js:327,556`), so
the user always sees where the work stands without scrolling the
bubble stream.

**Session-suitability gate (operator requirement, 2026-12-15 — "si
la session s'y prête"):**

- Shown **only when the session has an active todo list** — at least
  one `todo_write` call with a non-empty items array. Casual /
  one-shot / informational sessions never see it.
- Auto-hidden when the list is cleared (empty-array call) or the
  session has none.
- Per-session manual collapse persisted in
  `nagent.chat.todosOpen.<session_id>` (localStorage, the
  `nagent.sidebar.archivedOpen` precedent); the auto-gate above
  overrides it — a collapsed strip stays hidden on a listless
  session.

**B — per-call history rendering (complementary).** Past
`todo_write` tool entries in the bubble stream may render a compact
snapshot of the list as it stood at that call (the `_weatherCards`
tracking precedent), so scrolling history shows the phasing
evolution. Optional within phase 4 — the strip (A) is the requirement;
B degrades to the generic trace if the view rework makes it noisy.

**Reload survival — `GET /v1/chat/session/:sid/todos` (decision
D8).** The client `HISTORY_CAP = 200` means the last `todo_write`
result can fall out of the loaded history on reload; reconstructing
the strip from the stream alone would then flicker/hide it. A
session-scoped read endpoint (RequireAuth + CSRF + `for_user`,
foreign session = today's indistinguishable 403/404 shape) returns
the store snapshot; the strip hydrates from it on session load.
Graceful degradation: the in-memory store is empty after a server
restart → endpoint returns empty → strip hidden (the model side is
still covered by the L7 replay, 3.4 — the UI simply reappears on the
next `todo_write`). No DB in v1 (decision D3 unchanged).

**Implementation constraints (AGENTS.md §8):** if the strip is an
element toggled via `hidden`, it needs its own `#id[hidden]` entry
next to the author `display` rules (the `[hidden]` specificity trap);
if it lands inside a Vue mount point, the template duplication +
`__nagentWired` wiring applies; zero comments in JS/CSS/HTML (§4).
`docs/ui_features.md` sync in the same commit (§5); Deno verification
script `scripts/verify-todo-widget.ts` alongside
`verify-chat-queue.ts` covering: strip renders from a `todo_write`
result frame, updates in place on the next result, gate (no list →
hidden; cleared → hidden), hydrate-on-reload from the endpoint,
collapse persistence.

## 4. Phases

| Phase | Scope | Effort | Ships |
| --- | --- | --- | --- |
| **1 — core tool** ✅ landed 2026-12-15 | `TodoStore` + `TodoWriteAgent` + validation + `build_registry` wiring + `todo-write-agent` feature (both crates, `all-agents`) + `Allow` + unit tests | S | Tool usable through the generic tool trace; full list echoed every call |
| **2 — context engineering** ✅ landed 2026-12-15 | `reinject_todo_block` at all compaction funnels + manual `/compact` site; `PLAN_MODE_TOOLS` entry; unit tests for the block shape + truncation | S | The model never loses its list across compaction |
| **3 — hardening + docs** ✅ landed 2026-12-15 | e2e through the tool loop (mock upstream); zero-warning build, `clippy`, `audit`; `docs/architecture.md` table row + feature column; `GET /v1/agents` catalog comes for free | S | Pillar-ready, revertable as one commit per phase |
| **4 — chat surface (GATED)** | In-progress todo strip (A) with the session-suitability gate + `GET /v1/chat/session/:sid/todos` hydrate endpoint + optional per-call history snapshots (B), per 3.5, after the operator's tooling-view rework; Deno verify script; `docs/ui_features.md` | M | Visible phasing for the user, current-state view in every suitable session |

Phases 1–3 are independent of the view rework and can land in order;
phase 4 waits for the operator's review explicitly.

## 5. Tests

### 5.1 Unit (agent module + store)

- Validation matrix: over-cap items (21 → error), over-length content
  (281 → error), bad status / priority enum (error), missing required
  field (error), multiple `in_progress` (corrective error), empty
  array (clears, ok), well-formed list (stored + echoed with
  `progress`).
- Store: write → read round-trip per session; session isolation (two
  sids never see each other's list); FIFO eviction at the 512 cap;
  `None` session id → `AgentFailed` with the clear message.
- Re-injection: block shape, truncation past 10 items (in_progress →
  pending → completed order + `… N more`), empty store → no block
  appended.
- Plan-mode: `filter_tools_for_plan_mode` keeps `todo_write`
  (extend the existing `plan_mode_filter_keeps_only_readonly_tools`
  test in `tool_loop.rs`).

### 5.2 E2E (extend `tests/llm_proxy.rs` mock-upstream harness)

- Round 1: user message containing "todo"/"plan" → server-declared
  `tools=[]` contains `todo_write` (BM25 pre-select); model calls it
  → dispatch writes the store → the tool result echoes the full list +
  `progress`.
- Round 2: `todo_write` still present in `tools=[]` (DiscoveredTools
  persistence — the schema-cache trap regression net).
- Forced compaction (oversized history → 400 → reactive path, or the
  proactive threshold): the next upstream request body carries the
  `<todo_list>` block appended to the summary.
- Cross-user: session A's list never appears in session B's context
  (store keyed by sid; assert via two mock sessions).

### 5.3 Phase 4 (Deno)

`scripts/verify-todo-widget.ts` covering the strip (A) and its gate:

- Strip renders from a `todo_write` tool-result frame and updates
  in place on the next result for the same session.
- **Suitability gate**: session without any `todo_write` → strip
  stays hidden; empty-array (cleared) call → strip hides; per-session
  collapse (`nagent.chat.todosOpen.<sid>`) persists across reloads and
  never resurrects the strip on a listless session.
- **Hydrate on reload**: session load fetches
  `GET /v1/chat/session/:sid/todos`; a snapshot renders the strip even
  when the last tool result is beyond `HISTORY_CAP`; empty snapshot
  (server restart) → strip hidden, no error toast.
- History snapshots (B, if landed): past `todo_write` entries render
  their snapshot; generic trace otherwise.
- `[hidden]` entries present in `style.css` for any new toggle (the
  specificity trap); cross-user: session B never hydrates from
  session A's endpoint call (extend
  `tests/chat_sessions_cross_user_e2e.rs` for the new route).

## 6. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Small / quantized models (e.g. `qwen4-35b-a3b-gsq` quants) call the tool too often, or ignore it, or emit malformed lists | The description carries strict when-to-use rules; hard validation feeds corrective errors back through the existing `AgentError` recovery path; `Allow` means a bad call can never block the loop |
| Token cost of echoing the list every call | Bounded at 5.6 KB worst case (20 × 280); no always-on system block — re-injection happens only after compaction; no pinning (3.3) |
| Model loses the list across compaction / restart | Phase 2 re-injection at every funnel + L7 history replay (3.4) — two independent guarantees |
| Memory growth on a long-lived server | FIFO eviction at 512 sessions; `clear_session` available for a future delete hook |
| Prompt-injection residue inside item content | Content is model-authored and echoed only to the same session; the re-injection block is fenced (`<todo_list source="todo_write">`), consistent with the untrusted-fence invariant |
| Widget phase collides with the tooling-view rework | Phase 4 is gated on the operator's review by construction; phases 1–3 ship without it |

## 7. Decisions (defaults — operator may override)

- **D1** Full-replacement semantics (not incremental patch) — Claude
  `TodoWrite` semantics; most reliable for small models.
- **D2** Exactly one `in_progress`, hard-validated with a corrective
  error (not a soft warning).
- **D3** In-memory store for v1 — no migration, no encryption
  surface; L7 replay covers reloads. DB persistence + audit rows
  (mirroring the memory agents) are a v2 decision.
- **D4** No `todo_read` in v1 — the echo + re-injection cover it.
- **D5** Allowed in Plan mode (joins `PLAN_MODE_TOOLS`).
- **D6** BM25 + `search_tools` discovery, no pinning.
- **D7** Name `todo_write` (operator decision, 2026-12-15).
- **D8** Phase 4 ships a **session-scoped read endpoint**
  (`GET /v1/chat/session/:sid/todos`) so the in-progress strip
  survives reloads past `HISTORY_CAP` and hydrates deterministically;
  empty store (server restart) → empty payload → strip hidden, never
  an error. No DB in v1 (D3 unchanged).
- **D9** The in-progress strip is **gated on session suitability**:
  visible only when the session has an active (non-empty) todo list,
  auto-hidden when cleared, with a per-session collapse override. No
  strip on listless / casual sessions (operator requirement,
  2026-12-15).

## 8. Out of scope (v1)

- DB persistence + audit rows (v2, decision D3).
- Cross-session / global todo (a todo belongs to a conversation).
- Reminder-style push when a todo flips state.
- The tooling-view rework itself (separate operator effort — phase 4
  depends on it, it does not include it).
- `todo_write` in blueprint nodes (blueprints are static graphs; the
  tool is a chat-loop surface).

## 9. Doc-sync obligations (AGENTS.md §5)

- `docs/architecture.md`: agent table row (`todo_write` |
  `todo-write-agent` | per-session task checklist, Allow, in-memory)
  — same commit as phase 1.
- `docs/ui_features.md`: phase 4 only.
- No runtime config, no env var, no Makefile change (feature rides
  `all-agents`).
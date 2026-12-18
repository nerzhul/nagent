# Tool loading & discovery — the full schema

This sub-document of [`../architecture.md`](../architecture.md) (§3) describes
**how the LLM's tool surface is built**: what is compiled at boot, what is
added at runtime (per-user MCP servers), and how each chat round projects the
global registry into the `tools=[]` array the upstream actually sees.

Historical context: before plan 1791317253718 the proxy projected the whole
registry into a static `tools=[]` on every round. Since the MCP work
(plan 1796030114001) the registry is **global and dynamic** — MCP servers are
per-user, so the registry is the process-wide set of *compiled and active*
tools, and each request re-verifies / re-projects it.

## 0. Invariants

1. **`AgentRegistry` is the single source of truth.** One global
   `Arc<Vec<Arc<dyn Agent>>>` shared by every handler via `AppState.agents`.
   An agent is callable by the LLM **iff** it is in the registry.
2. **`ToolsRouter` mirrors the registry.** A BM25 index rebuilt on every
   mutation (`add` / `remove_prefix`); it never holds agents the registry
   does not, and never misses one the registry has.
3. **The per-round `tools=[]` is a projection, not a store.** It is rebuilt
   from `[search_tools] + router pre-selection + per-session discovered set +
   tool-call history + client tools` on every round (formula in §4).
4. **`DiscoveredTools` and `PermissionStore` are per-session** (`X-Chat-Session-Id`),
   in-memory, cleared on session mint and on restart.
5. **`search_tools` is excluded from the router index** so the meta-tool never
   recommends itself; it is prepended explicitly by the round builder.

## 1. Boot sequence

All in `app::build_app` (`crates/nagent-server/src/app.rs`):

1. `agents::build_registry` walks the static `AGENT_DESCRIPTORS` table
   (`crates/nagent-agents/src/agents.rs`), one entry per cargo feature —
   a slim build drops the heavy agents. `read_document` is wired separately
   (needs the server-side `DocumentStore`).
2. `ToolsRouter::from_registry(&registry)` builds the BM25 index. Each
   tool's searchable document is `name` (underscores split to spaces,
   repeated 3×) + lowercased `description` + `keywords`; the agent's
   `parameters_schema()` is **stored** so `search_tools` can return callable
   results. `search_tools` itself is filtered out.
3. `registry.wire_router(router.clone())` + `llm.tools_router = Some(router)`
   (`app.rs:567-569`) — the meta-agent gets its router handle.
4. `mcp::register_operator_servers` probes the operator-level
   `[agents.mcp].servers[]` concurrently; each discovered tool becomes one
   `McpToolAgent` named `mcp_<server>_<tool>`, pushed into the registry
   (`push_agent_boxed`) **and** the router (`router.add(name, description,
   keywords, schema)`).
5. `mcp::register_user_servers_at_boot` re-registers every **enabled**
   `mcp_servers` row across all users (concurrently, best-effort). An
   unreachable / policy-refused server logs a `warn` and contributes zero
   agents — it is retried lazily at request time (§3). All registration
   paths go through `mcp::register_user_server`, which is OAuth-aware:
   it refreshes an expired vault access token proactively
   (`token_expires_at` within 60 s) and reactively (one retry after an
   `AuthRequired` initialize failure) — registration opens a fresh
   connection, so a stale token otherwise silently yields zero agents.

```mermaid
flowchart TD
  A["boot: app::build_app"] --> B["agents::build_registry<br/>AGENT_DESCRIPTORS (feature-gated)<br/>+ read_document wiring"]
  B --> C["ToolsRouter::from_registry<br/>BM25 index per tool:<br/>name x3 + description + keywords<br/>+ parameters_schema stored"]
  C --> D["registry.wire_router(router)<br/>LlmState.tools_router = Some(router)"]
  D --> E["mcp::register_operator_servers<br/>[agents.mcp].servers[] → mcp_* agents"]
  D --> F["mcp::register_user_servers_at_boot<br/>all users' enabled mcp_servers rows<br/>best-effort; failure → warn + cooldown"]
  E --> G["registry.push_agent_boxed<br/>+ router.add per tool"]
  F --> G
  G --> H["AppState (process-wide)<br/>agents: AgentRegistry (global)<br/>llm.tools_router · mcp: McpState<br/>discovered_tools · permission_store"]
```

## 2. Runtime mutation (MCP CRUD)

Per-user servers are managed through `/v1/mcp/servers*` (chat: no LLM
involved):

- **Create / update** → `mcp::register_with_endpoint` → remove the old
  `mcp_<slug>_*` prefix, probe `initialize` + `tools/list` (allowlist- and
  SSRF-filtered), push one agent per tool, `router.add` each. Name
  collisions are fail-safe: a slug already owned by another server is
  refused with 409 at the CRUD layer; at registration time an already-owned
  name is skipped with a `warn` (first registration wins).
- **Delete / `enabled = false`** → `mcp::unregister_user_server` →
  `router.remove_prefix("mcp_<slug>_")` + agents dropped from the registry;
  the invoke-time check in `McpToolAgent` also refuses calls for disabled
  rows (covers the cross-user same-name case).
- Bearer tokens live in the vault as service `mcp_<name>` field
  `access_token` and are read per call through `UserContext::secret` — never
  logged, never forwarded beyond the `Authorization` header.

## 3. Request time — one chat completion

```mermaid
sequenceDiagram
  participant B as Browser (chat.js)
  participant P as llm::proxy::chat_completions
  participant M as mcp::ensure_user_servers_registered
  participant R as AgentRegistry (global)
  participant T as ToolsRouter (BM25)
  participant S as search_tools meta-agent
  participant D as DiscoveredTools (per session)
  participant L as llm::tool_loop
  participant U as upstream LLM

  B->>P: POST /v1/chat/completions + X-Chat-Session-Id
  P->>M: lazy re-probe of the caller's enabled per-user MCP rows<br/>missing from the catalog (60 s cooldown per user+server)
  M-->>R: on success: push mcp_<name>_* agents + router.add
  P->>P: round-0 tools = [search_tools] + router.pre_select(latest user msg, 5)<br/>+ client tools (server wins on name collision)
  P->>L: run_tool_loop(body carrying tools=[])
  loop each round
    L->>U: POST body (tools=[] rebuilt before rounds 1+)
    U-->>L: SSE stream; tool_calls?
    alt tool calls present
      L->>R: dispatch each call by name
      alt search_tools
        R->>S: invoke → router.search(query, top_k)
        S-->>L: hits: name + description + full JSON schema
        L->>D: add every returned hit name (callable next round)
      else known agent
        L->>L: validate_agent_args(args, parameters_schema())<br/>(plan P1-7: invalid args → recoverable tool error,<br/>invalid_args debug event, never dispatched)
        R-->>L: JSON result → role: "tool" message
        L->>D: add the agent name
      else unknown name
        L-->>U: "unknown agent" + ≤3 similar registered names,<br/>or a do-not-retry hint if none
      end
      L->>L: rebuild tools=[] for the next round<br/>(after 3 search-only rounds: search_tools removed — hard block)
    else finish_reason = stop
      L-->>B: data: [DONE]
    end
  end
```

Steps in code:

1. **`ensure_user_servers_registered`** (`mcp/mod.rs`, called from
   `chat_completions` *before* the registry is cloned into the loop): for each
   enabled `mcp_servers` row of the caller with no catalog entry, and whose
   `LAZY_RETRY_COOLDOWN` (60 s) has elapsed, probe and register. This is what
   makes a server that was unreachable at boot appear mid-session instead of
   never (the "router isn't surfacing the Shortcut tools" loop).
2. **Round 0** — `build_tools_for_round` ships `search_tools` +
   `router.pre_select(latest_user_msg, 5)` + client tools into the outgoing
   body (`proxy/mod.rs`).
3. **Tool loop** (`tool_loop.rs::run_tool_loop`) — drains the upstream SSE,
   buffers `tool_calls`, dispatches each against the registry, appends
   `role: "tool"` results, and loops. Before each round 1+,
   `rebuild_tools_for_next_round` re-projects `tools=[]` (§4).

## 4. The per-round `tools=[]` projection

```
tools(round n) = [ search_tools ]            (unless hard-blocked, §5)
               + router.pre_select(latest_user_msg, top_k = 5)
               + DiscoveredTools.snapshot(session)
               + names from messages[*].tool_calls[*] history
               + client-supplied tools (appended verbatim)
               — de-duplicated by name, first occurrence wins
```

Order matters: `search_tools` first (some upstreams cache the schema by
position). `build_tools_for_round_opts(..., include_search_tools)` in
`proxy/tools.rs` is the single builder used by both the round-0 injection and the
per-round rebuild.

Why the discovered set exists: most upstreams forget tools that disappear
from `tools=[]` between rounds, so any tool the LLM has touched (dispatched
**or returned by `search_tools`**) stays in the array for the rest of the
session. That last part is what closes the "found but not callable" loop:
a hit returned by `search_tools` is callable on the very next round.

## 5. Guards on the loop

| Guard | Where | Behaviour |
| --- | --- | --- |
| Anti search-loop | `tool_loop.rs`, `MAX_CONSECUTIVE_SEARCH_ROUNDS = 3` | After 3 consecutive rounds whose only calls are `search_tools`: each further search gets a synthetic `[stop]` tool result ("call one of the returned tools by its exact name or answer"), **and** `search_tools` is removed from the outgoing `tools=[]` (including the carried-over array) so constrained-decoding backends cannot emit it |
| Runaway cap | `[llm].llm_max_tool_rounds` (default 64) | Hard SSE error `agent loop exceeded` + `[DONE]` |
| Argument schema validation (plan P1-7) | `args_validation.rs::validate_agent_args`, called by every production dispatch path before confirmation / approval / `invoke` | Malformed JSON, non-object top level and schema mismatches become a bounded, redacted tool error (`invalid_args` debug event); invalid arguments never reach `requires_confirmation`, the pending-approval store or the agent. Read-only: no coercion, no default insertion, no unknown-key stripping; external `$ref`s fail closed (offline mode) |
| Unknown tool name | `tool_loop.rs::suggest_similar_tool_names` | Suffix match (`mcp_<server>_<tool>`), then substring, ≤3 suggestions; with no match the error says do-not-retry / the tool may belong to an unregistered MCP server |
| Gated tools | `permission.rs`, plan 1791834996882 | `NeedsConfirmation` → `PendingApproval` + `round_paused`; the round halts until the user clicks Approve / Always / Deny (`[APPROVE:…]` sentinels on the next message). Parked args are revalidated immediately before the approved `invoke` |

## 6. The `search_tools` meta-agent contract

`crates/nagent-agents/src/agents/tool_search.rs` — always present in
`tools=[]`, never gated, output trusted (server-generated).

- Args: `query` (string, required, ≤ 256 chars), `top_k` (integer, 1..=20,
  default 5).
- Result payload:

```json
{
  "ok": true,
  "summary": "matched 2 tool(s) for `shortcut create story`: mcp_shortcut_create_story, …",
  "data": {
    "results": [
      {
        "name": "mcp_shortcut_create_story",
        "description": "Create a story in a Shortcut project…",
        "parameters": { "type": "object", "properties": { "…": {} } }
      }
    ],
    "query": "shortcut create story",
    "top_k": 5
  },
  "source": "tools_router"
}
```

Each hit carries the **full JSON Schema** (`parameters`), so the model can
emit the call on the next round without a second discovery hop.

Router scoring (`tools_router.rs`): BM25 over `name×3 + description +
keywords`, plus a ×3 boost when the normalised query is a substring of the
normalised tool name — naming a tool beats description coincidences (the
"shortcut create story" → `caldav_create_event` bug).

## 7. Configuration knobs

| Knob | Default | Where |
| --- | --- | --- |
| `[llm].llm_max_tool_rounds` | 64 | `config/llm.rs`; last-resort loop cap |
| Router pre-selection `top_k` per round | 5 (hardcoded) | `proxy/tools.rs::build_tools_for_round` |
| `search_tools` `top_k` | arg 1..=20, default 5; `query` ≤ 256 chars | `tool_search.rs` (`DEFAULT_TOP_K`, `MAX_TOP_K`) |
| `MAX_CONSECUTIVE_SEARCH_ROUNDS` | 3 (hardcoded) | `tool_loop.rs` |
| `LAZY_RETRY_COOLDOWN` | 60 s | `mcp/mod.rs` |
| Router name weight / substring boost | name ×3, substring ×3 | `tools_router.rs` (`NAME_REPEAT`) |
| `[llm].tool_debug_log_path` (`LLM_TOOL_DEBUG_LOG_PATH`) | `None` = off | `config/llm.rs`; JSONL tool-loop trace (§10) |
| `[llm].tool_debug_max_field_bytes` (`LLM_TOOL_DEBUG_MAX_FIELD_BYTES`) | 4096, clamped `256..=1048576` | `config/llm.rs`; per-string truncation cap for the trace |
| `[agents].enabled` (`AGENTS_ENABLED`) | master switch | empty registry when off |

Full LLM-side knobs: [`../llm-configuration.md`](../llm-configuration.md).

## 8. Other reading surfaces

- `GET /v1/agents` — lists the registry (`tools_schema()`); backs the
  Integrations tab in the UI. No LLM involved.
- `GET /v1/agents/:name/schema` — one agent's `parameters` schema. The
  PR dashboard reads it so its "Create Stories" prompt names the
  argument keys the tool actually declares (a remote MCP tool spells
  the Shortcut group `team_id`). No LLM involved.
- The chat UI never calls these for chat; it goes through
  `/v1/chat/completions` so the SSE stream (including `event: tool_call` /
  `event: tool_result` frames) stays consistent.

## 9. File map

| Concern | File |
| --- | --- |
| Agent trait + registry + descriptors | `crates/nagent-agents/src/agents.rs` |
| Central argument schema validation (P1-7) | `crates/nagent-agents/src/args_validation.rs` |
| BM25 router | `crates/nagent-agents/src/tools_router.rs` |
| BM25 ranker (shared) | `crates/nagent-support/src/bm25.rs` |
| `search_tools` meta-agent | `crates/nagent-agents/src/agents/tool_search.rs` |
| Registry factory (server side) | `crates/nagent-server/src/agents/mod.rs` |
| MCP registration (boot / CRUD / lazy) | `crates/nagent-server/src/mcp/mod.rs`, `mcp/routes.rs` |
| Round-0 + per-round `tools=[]` builder | `crates/nagent-server/src/llm/proxy/tools.rs` (`build_tools_for_round_opts`) |
| Tool loop + guards | `crates/nagent-server/src/llm/tool_loop.rs` |
| Per-session discovered store | `crates/nagent-server/src/llm/discovered_tools.rs` |
| Permission store + approval flow | `crates/nagent-server/src/llm/permission.rs` |
| Tool-call debug log (JSONL) | `crates/nagent-server/src/llm/debug_log.rs` |
| System prompt (tool-discovery rules) | `crates/nagent-server/src/llm/prompt.rs` |
| Boot wiring | `crates/nagent-server/src/app.rs` |
| State | `crates/nagent-server/src/state.rs` (`AppState`, `LlmState`) |

## 10. Tool-call debug log (troubleshooting routing problems)

When `[llm].tool_debug_log_path` (env `LLM_TOOL_DEBUG_LOG_PATH`) is
set, the proxy appends one JSON event per line (JSONL, append-only,
mode `0600` on unix) to that file. Enabled **iff** the path is set;
`[llm].tool_debug_max_field_bytes` (env
`LLM_TOOL_DEBUG_MAX_FIELD_BYTES`, default `4096`, clamped
`256..=1048576`) caps every string leaf. Every object key containing
`token` / `password` / `secret` / `api_key` / `authorization` /
`cookie` / `credential` (case-insensitive) is recursively replaced
with `<redacted>` before anything hits the disk (AGENTS.md §6). The
file may still contain user message content — treat it as sensitive,
local-only, never shipped to log aggregators. Write failures degrade
to a `tracing` warn and never break a chat turn.

Envelope of every line: `ts` (RFC 3339, micros), `event`,
`session_id` (UUID or `null`), `user_id` (UUID), `round` (tool rounds
only, `null` for request scope), plus event-specific fields.

| Event | Emitted from | Key fields |
| --- | --- | --- |
| `request_start` | `proxy/mod.rs::chat_completions` | `model`, `upstream_url`, `tools` (names), `tools_full` (schemas), `messages` |
| `round_begin` | `tool_loop.rs`, top of each round | `tools` (names sent this round), `preselect` (BM25 name+score), `search_only_streak`, `search_blocked` |
| `upstream_round_end` | `tool_loop.rs`, after each drain | `finish_reason`, `reasoning_chars`, `assistant_text`, `tool_calls[]` (`id`/`name`/redacted `arguments`) |
| `tool_dispatch` | `tool_loop.rs`, per emitted call | `id`, `name`, redacted `arguments` |
| `tool_result` | `tool_loop.rs`, per dispatch | `id`, `name`, `ok`, `duration_ms`, redacted `result` |
| `search_tools` | `tool_loop.rs` | `query`, `top_k`, `hits` (names), `blocked` (true when the `[stop]` guard answered instead) |
| `unknown_agent` | `tool_loop.rs` | `name`, `suggestions`, `result` |
| `invalid_args` | `tool_loop.rs` (plan P1-7) | `id`, `name`, `summary` — the bounded, redacted validator message only; never raw argument values, model-supplied key names or schema dumps |
| `guard` | `tool_loop.rs` | `kind` (`search_tools_hard_block`), `search_only_streak` |
| `approval_pause` | `tool_loop.rs` | `id`, `name`, `reason` |
| `request_end` | both | `outcome` (`complete` / `max_rounds_exceeded` / `upstream_connect_error` / `upstream_http_error` / `upstream_read_error` / `paused_for_approval`), plus `tool_rounds` / `status` / `error` when relevant |

The discriminating signal for "the router isn't surfacing the
Shortcut tools": check whether `mcp_shortcut_*` names appear in
`round_begin.tools` / `preselect` per round, and whether
`search_tools` hits or `unknown_agent` events repeat — that
distinguishes a registry gap (§1/§3) from a model-behaviour loop
(§5).

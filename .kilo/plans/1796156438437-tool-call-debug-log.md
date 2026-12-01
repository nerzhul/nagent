# Plan — tool-call debug log (LLM tool-loop tracing)

Status: proposed, not started.

## 1. Goal

When the LLM mis-routes tools (the endless `search_tools` loop, stale
`unknown agent` names, wrong BM25 hits), we currently only have the chat
UI bubbles and `tracing` logs. We need a **config-gated debug file** that
records every tool-related event of every chat request — tool calls,
`search_tools` queries and hits, per-round `tools=[]`, dispatch results,
guard trips — in a machine-readable format the operator can hand over for
analysis.

## 2. Config surface (flag in the config file)

Follows the existing `[llm]` knob pattern (`config/llm.rs`,
`resolve_opt_string` / env-over-TOML precedence, `env > TOML > default`):

| TOML key (`[llm]`) | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `tool_debug_log_path` | `LLM_TOOL_DEBUG_LOG_PATH` | `None` (off) | When set, append JSONL tool-call events to this path. Parent dirs are created; file mode `0600`. |
| `tool_debug_max_field_bytes` | `LLM_TOOL_DEBUG_MAX_FIELD_BYTES` | `4096` | Per-string-field truncation cap (arguments, payloads, message text). |

Enabled **iff** `tool_debug_log_path` is set — one flag, no separate
boolean. Documented in `README.md` (env/config tables),
`docs/llm-configuration.md`, and `docs/architecture/tool-loading.md` §7
in the same commit (AGENTS.md §5).

## 3. Format

JSON Lines, one event per line, UTF-8, append mode. Common envelope:

```json
{"ts":"2026-…Z","event":"tool_result","session_id":"…","user_id":"…","model":"…","round":2,"…":…}
```

`user_id` is the internal UUID (not PII); **no credential ever lands in
the file** — every string/object field passes through the redactor (§5).

## 4. Events to record (minimum + what analysis actually needs)

Logged from `proxy.rs::chat_completions` (request scope) and
`tool_loop.rs::run_tool_loop` (round scope):

1. `request_start` — session_id, user_id, model, upstream base_url,
   sha256 + length of the system prompt, the `messages[]` array
   (roles + redacted/truncated content), and the **initial `tools=[]`
   with full schemas** (this is what the model could emit on round 0).
2. `round_begin` (every round) — round number, the exact `tools=[]`
   **names** sent upstream, the router pre-selection **with BM25
   scores**, the discovered set, `search_blocked` flag, whether the
   round reuses the first stream or opens a new connection.
3. `upstream_round_end` — finish_reason, `reasoning_chars`,
   assistant text (truncated), and every `tool_call` with
   `id` / `name` / **redacted arguments**.
4. `tool_dispatch` / `tool_result` — name, ok, duration_ms, result
   payload truncated + redacted. This covers `search_tools` results too.
5. `search_tools` specifics — query, top_k, the returned hits
   (name + score), whether the `[stop]` guard answered instead
   (`blocked: true`), and every hit name added to the discovered store.
6. `unknown_agent` — called name + the suggestions sent back.
7. Guards — `search_only_streak` transitions, the round where
   `search_tools` is hard-removed from `tools=[]`, `max_rounds_exceeded`,
   upstream HTTP errors, approval pause / decision sentinels.
8. `request_end` — total tool rounds, total duration, final outcome.

For (2) and (5) the router currently exposes names only: add
`ToolsRouter::pre_select_scored(query, top_k) -> Vec<(Arc<str>, f64)>`
(`nagent-agents/src/tools_router.rs`, thin pub wrapper over the private
`score`) so the debug log can carry BM25 scores.

## 5. Redaction (AGENTS.md §6 alignment)

`redact_value(&Value) -> Value` in the new module, applied recursively to
arguments, payloads and message contents: any object key matching
(case-insensitive, substring) `password`, `passwd`, `token`,
`access_token`, `refresh_token`, `secret`, `api_key`, `apikey`,
`authorization`, `cookie`, `session` becomes `"<redacted>"`. Arrays and
nested objects recurse. Vault values are never logged because tool
*results* are redacted with the same function (a result can echo args).
Unit tests: nested objects, arrays, non-string leaves, key variants.

The file may still contain **user message content** (redacted only for
credential keys) — document that the log is sensitive, local-only, mode
`0600`, and must not be shipped to log aggregators.

## 6. Implementation map

| Piece | File |
| --- | --- |
| `ToolDebugLog` (writer + `event()` + `redact_value` + truncation) | new `crates/nagent-server/src/llm/debug_log.rs` |
| Config fields + env/TOML resolution + parse tests | `crates/nagent-server/src/config/llm.rs`, `config/mod.rs` |
| Build `Option<Arc<ToolDebugLog>>` at boot, store on `LlmState` | `app.rs`, `state.rs` (`LlmState.tool_debug_log`) |
| `request_start` / `request_end`, pass the logger into the loop | `llm/proxy.rs` |
| All round-scope events, guard trips, search-hit recording | `llm/tool_loop.rs` (new param `tool_debug_log: Option<Arc<ToolDebugLog>>`) |
| Router scores for the log | `nagent-agents/src/tools_router.rs` (`pre_select_scored`) |
| Integration test: flag on → tempdir path → run the existing mock-upstream loop → assert the file exists, every line parses as JSON, and contains `search_tools` / `tool_call` events | `crates/nagent-server/tests/llm_proxy.rs` (or a new `tests/tool_debug_log.rs`) |
| Docs | `README.md`, `docs/llm-configuration.md`, `docs/architecture/tool-loading.md` |

## 7. Verification

`cargo fmt`, `cargo build --all-targets` zero warnings, `cargo clippy
--workspace --all-targets -- -D warnings` (default + `all-agents`),
`cargo test --workspace` (plus the new unit/integration tests),
`cargo audit`. Manual smoke: set the env var, reproduce a
search-heavy turn, confirm the JSONL parses with `jq`.

## 8. What to send for analysis

The JSONL file for the relevant time window, plus: model name, upstream
type (`[llm].provider`), whether the MCP servers were reachable at boot
(the boot `tracing` logs show "lazily registered on chat request"), and
the session id. The log itself will show whether `mcp_shortcut_*` were
present in `tools=[]` per round, which is the discriminating signal for
the current discovery problem.

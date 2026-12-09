# Plan — context-window management: UI indicator, proactive auto-compaction at 95%, 400 handling

Status: **draft for operator review**, written 2026-12-09 against HEAD
`d6b2302`. Not started.

Motivation (operator, 2026-12-09): three things around the context
window, cheapest first:

1. **UI indicator (Mistral-style)**: show the current context size in
   the chat UI ("ctx 12.4k / 32k · 38%"). Feasible with llama.cpp /
   llama-server (its streaming final chunk carries `usage`, and
   `GET /slots` exposes per-slot `n_ctx` for the window size) and with
   Ollama (`prompt_eval_count` in the final chunk, `POST /api/show`
   `model_info.*.context_length` for the window); generic
   OpenAI-compatible servers via `stream_options.include_usage`.
2. **Proactive auto-compaction at 95%**: instead of waiting for the
   400, detect that the next round lands at ≥95% of the window and
   compact the older history into a summary first — without losing
   quality (recent messages verbatim, summarizer preserves exact
   paths/errors/decisions).
3. **400 "context length exceeded" handling**: today it is forwarded
   raw (round 0 → `LlmError::Upstream` plain text at
   `llm/proxy.rs:635-677`; rounds 1+ →
   `sse_error_event("upstream error", "status 400: <raw body>")` at
   `llm/tool_loop.rs:330-360`, rendered as a JSON wall in the bubble at
   `static/chat/stream.js:252`). We want a recognized, structured
   error with actionable hints, plus automatic recovery (compact →
   shrink) on rounds 1+, where the bloat is caused by our own tool
   results.

Related: `crates/nagent-server/src/llm/tool_loop.rs` (tool loop,
non-2xx branch at line 330), `crates/nagent-server/src/llm/proxy.rs`
(round-0 non-2xx at line 635), `crates/nagent-server/src/llm/client.rs`
(`LlmError`, `detect_model_not_found` at line 210 — the pattern to
copy), `crates/nagent-server/src/llm/sse.rs` (`sse_error_event` at
line 365; `drain_upstream_round` at line 95; `RoundOutcome` at line
196), `crates/nagent-server/src/llm/provider.rs`
(`adapt_request_body` at line 36 — where `stream_options` is
injected), `crates/nagent-server/src/static/chat/stream.js` (SSE
`error` handler at line 252; request body built at lines 157-166 —
the client re-sends the FULL history every turn via
`toWireMessages(earlier)`; no usage parsing anywhere today),
`crates/nagent-server/src/static/chat-model-combo.js` (model picker
in the chat header — the indicator pill lives next to it),
`crates/nagent-server/src/config/llm.rs` (`LlmConfig` at line 170,
`LlmProvider` enum, `llm_max_auto_continues` default 32 at line 434 —
the precedent for a new `[llm]` key), `docs/llm-configuration.md`
(num_ctx guidance at line 259, the `ollama show` `*.context_length`
hint at line 288, auto-continue contract around line 411).

## 1. Locked decisions

| Topic | Decision |
| --- | --- |
| UI context indicator | After every drained round, the tool loop emits a synthesized SSE `event: context_usage` with `{"prompt_tokens", "completion_tokens"?, "window"?, "pct"?, "estimated"}`. The chat header (next to the model combo) shows a pill "ctx 12.4k / 32k · 38%" with a thin progress bar; <80% neutral, 80–95% amber, ≥95% red. When `window` is unknown, show tokens only, no pct. Kill switch: `[llm].context_usage_in_ui` (bool, default **true**, env `LLM_CONTEXT_USAGE_IN_UI`) |
| Usage capture | `RoundOutcome` gains `prompt_tokens: Option<u64>` and `completion_tokens: Option<u64>`. `drain_upstream_round` (already parses every chunk at `sse.rs:155`) captures `usage.prompt_tokens` / `usage.completion_tokens` (OpenAI-style final chunk) and `prompt_eval_count` / `eval_count` (Ollama AND llama-server, both emit these in the final stream chunk). For non-Ollama providers `adapt_request_body` (`provider.rs:36`) injects `"stream_options": {"include_usage": true}` so the usage chunk exists |
| Estimate fallback | If a round reports no usage (provider ignores `stream_options`), estimate `chars/4` over `body["messages"]` and mark `estimated: true` in the event — the pill shows "~" |
| Context-window size | `resolve_context_window(model, cfg, http) -> Option<u64>`, cached in-memory per model (TTL 5 min): 1) `[llm].model_context_lengths` map (exact id, then prefix so `internal/qwen3.5:35b` matches `qwen3.5:35b`); 2) Ollama-native → `POST {base}/api/show {"name": model}`, scan `model_info` for `*.context_length` (`docs/llm-configuration.md:288`); 3) llama.cpp / llama-server → `GET {base}/slots`, take max `n_ctx` across slots (404 on non-llama servers → skip); 4) fallback `ollama_num_ctx` when set. `None` → indicator shows tokens only, auto-compaction off, reactive 400 path stays on |
| Detection scope (400) | Only HTTP **400**. `detect_context_exceeded(status, body) -> Option<String>` (pure) in `client.rs` next to `detect_model_not_found`; returns the upstream `message` on match |
| Recognized 400 shapes | OpenAI/LM Studio: `error.code == "context_length_exceeded"` or `type == "invalid_request_error"` + "maximum context length". Ollama/llama-server: `{"error":"..."}` string containing "exceeds context window" / "context length" / "model requires more context length". Anthropic: `invalid_request_error` + "prompt is too long". Generic fallback: 400 + lowercased message contains one of `context_length_exceeded`, `exceeds context window`, `maximum context length`, `context window of`, `prompt is too long`, `too many tokens` |
| Round 0 (proxy) | No auto-rewrite of the client-sent history (the user decides). New structured `LlmError::ContextLengthExceeded { upstream_message }` rendered as **400** JSON `{"error":{"type":"context_length_exceeded","message":…,"hints":[…]}}` + `x-error-type: context_length_exceeded` + `Cache-Control: no-store` — same shape as `ModelNotFound`. Hints: new chat / shorten; raise `num_ctx` (`ollama_num_ctx` / `LLM_OLLAMA_NUM_CTX` / `OLLAMA_CONTEXT_LENGTH`) or pick a bigger model |
| Rounds 1+ on 400 (reactive) | Retry order: **compact once** → **shrink-drop** → typed SSE error. At most `[llm].max_context_retries` (default **2**, env `LLM_MAX_CONTEXT_RETRIES`) recovery attempts per 400; then typed SSE error + `[DONE]` |
| Shrink algorithm | `shrink_history(body, keep_last)`: keep all leading `role:"system"` messages; group the rest into units — an `assistant` with `tool_calls` absorbs its following `role:"tool"` messages (never split → no orphan `tool` upstream); other messages are single units. Drop oldest non-system units until ≤ `keep_last` units (default **8**, `[llm].context_keep_last_messages`, env `LLM_CONTEXT_KEEP_LAST_MESSAGES`) |
| Auto-compaction trigger | After each `drain_upstream_round` in `run_tool_loop`: if `auto_compact` && window known && `prompt_tokens` known && `prompt_tokens * 100 >= threshold_pct * window` (default **95**) && compactions this turn < **3** && older set > keep_last units → compact before the next round. Also fires after round 0 |
| Compaction call | One **non-streaming** upstream POST, same model, `tools` stripped, `max_tokens = compact_summary_max_tokens` (default **2048**, env `LLM_COMPACT_SUMMARY_MAX_TOKENS`), existing idle timeout. Messages = summarizer system prompt + the older units (incl. any previous summary). Parse `choices[0].message.content` |
| Summary replacement | In `body["messages"]`: leading system messages + ONE new `{"role":"system","content":"Auto-compacted summary of the earlier conversation (messages 1..N): …"}` + last `context_keep_last_messages` units **verbatim** (same unit grouping as `shrink_history` — shared helper). Skip when older set ≤ keep_last |
| Quality safeguards | (a) last keep_last units (active tool exchange included) never summarized; (b) summarizer prompt demands VERBATIM preservation of file paths, commands, error texts, decisions, user prefs, open questions, structured bullets; (c) summary token-capped → strictly shrinks; (d) shared unit grouping → no orphan tool; (e) previous summary fed back on re-compaction; (f) 3 compactions/turn cap |
| Failure handling | Compaction request fails or itself 400s → fall back to reactive shrink; post-compaction round still 400 → shrink → typed error |
| Raw upstream body | Never forwarded to the client on these paths — only the extracted `message`, truncated to 300 chars. Debug log gets outcome tags + unit counts, not raw bodies |
| SSE frames | `sse_context_exceeded_event(detail, hints)` → `event: error` `{"error":"context_length_exceeded","type":"context_length_exceeded","detail":…,"hints":[…]}` (UI already shows `detail`; `type` lets it special-case). `sse_context_compacted_event(stats)` → `event: context_compacted` `{before_units, after_units, prompt_tokens, window, threshold_pct}`. `sse_context_usage_event(usage)` → `event: context_usage` (per round) |
| Frontend | `chat/stream.js`: `error` handler with `evt.type === "context_length_exceeded"` → friendly localized bubble + hints; new `context_compacted` → subtle chip on the assistant bubble; new `context_usage` → update the header pill. Round-0 non-2xx: parse `error.type` from the JSON body → same friendly bubble. Pill lives next to the model combo (`chat-model-combo.js` area), hidden when the kill switch is off |
| Config | New `[llm]` keys in `config/llm.rs` + `config_file.rs`, resolved like `llm_max_auto_continues` (TOML → env → default): `context_usage_in_ui` (bool, true, `LLM_CONTEXT_USAGE_IN_UI`), `auto_compact` (bool, true, `LLM_AUTO_COMPACT`), `auto_compact_threshold_pct` (95, `LLM_AUTO_COMPACT_THRESHOLD_PCT`), `compact_summary_max_tokens` (2048, `LLM_COMPACT_SUMMARY_MAX_TOKENS`), `model_context_lengths` (TOML `[llm.model_context_lengths]` map, env `LLM_MODEL_CONTEXT_LENGTHS` as JSON object), `context_keep_last_messages` (8, `LLM_CONTEXT_KEEP_LAST_MESSAGES`), `max_context_retries` (2, `LLM_MAX_CONTEXT_RETRIES`). Shared between reactive and proactive paths — no duplicate knobs. `run_tool_loop` receives the resolved values next to `max_rounds` / `max_auto_continues` |

## 2. Current state (measured)

- **Round 0**: `proxy.rs:635-677` — any non-2xx → `LlmError::Upstream { status, body }`. Only special case: `detect_model_not_found` (`client.rs:210`) → `LlmError::ModelNotFound` with `x-error-type` header.
- **Rounds 1+**: `tool_loop.rs:330-360` — non-2xx → debug-log `upstream_http_error` (raw body), then `sse_error_event("upstream error", "status {status}: {body}")` + `[DONE]`.
- **SSE error shape**: `sse.rs:365` — `{"error","detail"}`; UI renders `evt.detail` (`stream.js:252-260`).
- **Usage parsed but discarded**: `drain_upstream_round` (`sse.rs:95-194`) parses every chunk (`parsed: Value` at line 155); `RoundOutcome` (`sse.rs:196-210`) keeps only `assistant_text`, `reasoning_chars`, `finish_reason`, `tool_calls`. `usage.*` / `prompt_eval_count` are forwarded to the browser verbatim but never captured server-side, and the frontend never parses them (no usage handling in `static/chat/*.js`).
- **No window-size source**: `/v1/models` proxied verbatim (`proxy.rs:990+`); no `/api/show` or `/slots` probe anywhere; `LlmConfig` has no per-model context field.
- **`adapt_request_body`** (`provider.rs:36-54`) never injects `stream_options`; `LlmProvider` enum (`config/llm.rs` ~line 176) distinguishes `Ollama` vs `OpenAiCompatible`/`Mistral`/`Anthropic`.
- **History growth**: client re-sends full history each turn (`stream.js:157-166`); each tool round appends assistant `tool_calls` + one `role:"tool"` per call (`tool_loop.rs` `messages.push`). `max_rounds` bounds rounds, not tokens.
- **Config precedent**: `config/llm.rs:333/434` + `config_file.rs:344` — `llm_max_auto_continues` default 32, merged at `config_file.rs:1448`, resolved via `resolve_primitive` at `config/llm.rs:581`.
- **Docs**: `docs/llm-configuration.md:240-340` (num_ctx levers), `:288` (`ollama show` context_length), `:411-426` (auto-continue contract).

## 3. Proposal

### 3.1 `detect_context_exceeded` (`llm/client.rs`)

Pure `pub(crate) fn detect_context_exceeded(status: StatusCode, body: &str) -> Option<String>`: `status != 400` → `None`; parse JSON (`error` object or string); match per §1; return the `message` truncated to 300 chars. Unit tests with canned bodies (OpenAI, LM Studio, Ollama new + old wording, llama-server, Anthropic) and negatives (model_not_found 400, code 3230, 500, non-JSON, 200).

### 3.2 Round 0 — structured error (`client.rs` + `proxy.rs`)

- New `LlmError::ContextLengthExceeded { upstream_message: Option<String> }`; IntoResponse: 400 JSON `{"error":{"type":"context_length_exceeded","message":…,"hints":[…]}}` + `x-error-type: context_length_exceeded` + `no-store`.
- `proxy.rs:635`: after the model-not-found check, hook the detector.

### 3.3 Usage capture + window resolution (`sse.rs`, `provider.rs`, new `llm/context_window.rs`)

- `RoundOutcome += prompt_tokens, completion_tokens`; captured in `drain_upstream_round` from `usage.prompt_tokens`/`completion_tokens` or `prompt_eval_count`/`eval_count`.
- `adapt_request_body`: inject `"stream_options":{"include_usage":true}` for `OpenAiCompatible | Mistral | Anthropic` when absent (Ollama branch untouched).
- `llm/context_window.rs`: `resolve_context_window(model, cfg, http) -> Option<u64>` with the §1 precedence (config map → Ollama `/api/show` → llama.cpp `GET /slots` max `n_ctx` → `ollama_num_ctx`), in-memory cache TTL 5 min, probe timeout ~3 s, probe failure → `None`.

### 3.4 UI context indicator (`tool_loop.rs` + `sse.rs` + `stream.js` + header pill)

- In `run_tool_loop`, after each `drain_upstream_round`: build the usage event from `outcome.prompt_tokens` (+ `completion_tokens`), window from `resolve_context_window(body["model"])`, `pct = prompt_tokens * 100 / window`; if no usage reported, estimate `chars/4` over `body["messages"]` with `estimated: true`. Emit `sse_context_usage_event` on `tx` (so it interleaves correctly with the stream). Skip when `context_usage_in_ui` is false.
- `stream.js`: handle `event: context_usage` → update the pill (text "ctx 12.4k / 32k · 38%", bar width, amber ≥80%, red ≥95%, "~" prefix when estimated, tokens-only when window unknown). Pill element in the chat header next to the model combo; CSS in `style.css`; hidden when the config kill switch is off (server simply stops emitting — client also hides on first absence? no: client renders whenever events arrive; kill switch is server-side only).
- Rationale for server-side synthesis instead of client-parsing the verbatim usage chunk: the loop appends tool messages between rounds, so only the server knows the true prompt size of the next round; one normalized event covers Ollama, llama.cpp and OpenAI-style providers uniformly.

### 3.5 Proactive auto-compaction in the tool loop (`tool_loop.rs`)

- After each drain, before the next round: if `auto_compact` && window && prompt_tokens && `prompt_tokens * 100 >= threshold_pct * window` && `compactions_this_turn < 3` && older set > keep_last → compact: non-streaming summarization POST (same model, no tools, `max_tokens` = cap), replace older units with one summary system message + keep last `context_keep_last_messages` units verbatim (shared grouping helper with `shrink_history`); `sse_context_compacted_event`; debug-log `compaction`.
- Summarizer prompt (to the LLM, English): structured bullets; preserve VERBATIM file paths, commands, error texts, decisions, user prefs, open questions; omit chit-chat; ≤ max_tokens.

### 3.6 Reactive 400 in rounds 1+ — compact → shrink → typed error (`tool_loop.rs`, `sse.rs`)

- In the `!upstream.status().is_success()` branch (line 330): on matched 400 with recovery attempts left → compact once, else `shrink_history`, then `current_stream = None; continue;`. After the cap → `sse_context_exceeded_event` (typed, hints) instead of the raw frame; other non-2xx keep the raw frame. Then `[DONE]`.
- `shrink_history` unit tests: system preserved; assistant+tool units never split; keep_last; trailing user message retained; empty/missing messages no-op.

### 3.7 Config (`config/llm.rs`, `config_file.rs`, examples, docs)

- Seven new `[llm]` keys per §1 with env vars, merged next to `llm_max_auto_continues` (`config_file.rs:1448`), resolved via `resolve_primitive` (`config/llm.rs:581`); `run_tool_loop` signature gains the resolved values; doc comment updated.
- Docs sync (AGENTS.md §5, same commit): `docs/llm-configuration.md` new "Context-window management" section — all keys + env vars + defaults, the UI indicator (event shape, pill semantics, kill switch), the 95% compaction (what stays verbatim, summarizer contract, 3/turn cap), window resolution precedence (incl. llama.cpp `/slots`), reactive retry order, round-0 split; example TOML gets the keys; commit body names them.

### 3.8 Frontend error/compaction bubbles (`static/chat/stream.js`)

- `error` event with `type === "context_length_exceeded"` → localized friendly bubble + hints; raw detail otherwise. `context_compacted` → chip on the assistant bubble. Round-0 non-2xx → parse `error.type` → friendly message.

### 3.9 Security model (AGENTS.md §6)

- Never forward the raw 400 body — only the extracted, truncated `message`. Compaction request/response stay server-side; the summary contains conversation content already visible to this user in this session. Debug log: outcome tags + counts, not raw bodies.

### 3.10 Out of scope for v1

- Tokenizer-accurate pre-flight estimation (upstream arbitrates; we shrink by units; the UI estimate is flagged `estimated`).
- Auto-rewrite of round-0 client history (user decides; UI hint points at "new chat").
- Per-tool-result truncation of huge tool outputs (separate lever).
- Client-side history trimming before send; live per-token progress during a round (the pill updates per round, not per chunk).

### 3.11 Validation

- Unit: `detect_context_exceeded` matrix; usage capture (Mistral-style `usage` chunk per the `sse.rs:505` test precedent, Ollama `prompt_eval_count`, none → `None`); `resolve_context_window` (config map exact/prefix, `/api/show` parse, `/slots` max-`n_ctx` parse incl. 404 → `None`, `ollama_num_ctx` fallback); compaction rewrite (grouping, system preserved, last-K verbatim, previous summary re-included, skip when ≤ keep_last); threshold math (94% no-op, 95% triggers, unknown window → no-op, estimated flag); `stream_options` injected for non-Ollama only; `LlmError::ContextLengthExceeded` response shape; config resolution tests.
- Tool-loop level: stub upstream with canned 400 → assert compact→shrink→typed-SSE order and no raw body after the cap; stub emitting `prompt_eval_count` at 96% of a configured window → assert a compaction POST (no `tools`, capped `max_tokens`) and next round's messages = summary + last K; assert a `context_usage` event is emitted per round with correct pct.
- Manual smoke: llama-server with a small `-c` → pill shows "ctx x / n_ctx · pct" (window from `/slots`), turns amber then red near the cap, `context_compacted` chip appears at 95% and the chat continues past the old failure point; summary keeps exact paths/errors of earlier turns; round 0 with tiny `num_ctx` → friendly 400 bubble with hints.

## 4. Implementation order

1. `detect_context_exceeded` + tests in `client.rs` (§3.1).
2. `LlmError::ContextLengthExceeded` + IntoResponse + `proxy.rs` hook (§3.2).
3. Usage capture in `sse.rs` + `stream_options` injection in `provider.rs` + `llm/context_window.rs` (incl. llama.cpp `/slots`) (§3.3) + tests.
4. Config keys in `config/llm.rs` / `config_file.rs` + example TOML (§3.7); thread values into `run_tool_loop`.
5. `context_usage` SSE event in `tool_loop.rs` / `sse.rs` + header pill UI in `stream.js` + `style.css` (§3.4).
6. Compaction core: shared unit-grouping helper, summarization request, threshold check, `context_compacted` event (§3.5) + tests.
7. Reactive path: compact → shrink → typed error (§3.6) + tests.
8. Friendly error bubbles (`stream.js`) (§3.8).
9. Docs sync in the same commit: `docs/llm-configuration.md` + example TOML (§3.7); commit body names the new keys per AGENTS.md §5.
10. Tests: `cargo fmt`, `cargo build --all-targets` (zero warnings), `cargo clippy`, `cargo test`, `cargo audit` per AGENTS.md §2-§3.

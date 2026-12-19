# LLM configuration

The chat proxy is upstream-agnostic: it speaks the OpenAI
`/v1/chat/completions` wire format, so any LLM that exposes it
(Ollama, llama-server, vLLM, LM Studio, OpenRouter, …) works out
of the box. This page documents the two knobs the operator
controls server-side (`llm_max_tool_rounds`, `llm_max_auto_continues`)
and the two Ollama-native knobs the operator controls
upstream-side (`ollama_num_predict`, `ollama_num_ctx`) that have
the biggest impact on long reasoning chains.

## Providers

`[llm].enabled` / `LLM_ENABLED` toggles only the instance-wide
`internal` provider: when `false`, requests resolving to `internal`
are rejected, but the `/v1/*` proxy routes stay registered and
per-user providers keep working. The separate `[chat].enabled` /
`CHAT_ENABLED` (default `true`) is the master switch for the chat
UI itself; the frontend also greys the chat out whenever no LLM
provider is available.

`[llm].provider` selects the upstream family and its defaults:

| `provider` | `base_url` default | `default_model` default | outbound `api_key` | env vars for the key |
| --- | --- | --- | --- | --- |
| `ollama` (default) | `http://localhost:11434` | `llama3.1` | optional | `OLLAMA_API_KEY`, then `LLM_UPSTREAM_API_KEY` |
| `mistral` | `https://api.mistral.ai/v1` | `mistral-small-latest` | **required** (startup fails closed without it) | `MISTRAL_API_KEY`, then `LLM_UPSTREAM_API_KEY` |
| `anthropic` | `https://api.anthropic.com` | `claude-sonnet-4-5` | **required** (startup fails closed without it) | `ANTHROPIC_API_KEY`, then `LLM_UPSTREAM_API_KEY` |
| `openai-compatible` | none — **startup error** if unset and `enabled = true` | none — **startup error** if unset | optional | `LLM_UPSTREAM_API_KEY` |

- TOML key: `[llm].provider` (`"ollama"` | `"openai-compatible"` | `"mistral"` | `"anthropic"`)
- Env var: `LLM_PROVIDER` (strict — a typo is a boot error)

`anthropic` is not OpenAI-compatible on the wire: the proxy
translates the request to `/v1/messages` (system split out,
`max_tokens` defaulted, `tools`/`tool_calls`/`tool` results remapped
to content blocks, `x-api-key` + `anthropic-version` auth) and
rewrites the Anthropic SSE events back into OpenAI
`chat.completion.chunk` frames, so the browser and the tool loop see
the same shape as every other provider.

Resolution order for every field stays **env > TOML > provider
default > built-in default**. The generic env names `LLM_BASE_URL`,
`LLM_MODEL` and `LLM_UPSTREAM_API_KEY` apply to every provider; the
legacy `OLLAMA_BASE_URL` / `OLLAMA_MODEL` / `OLLAMA_API_KEY` names
are honoured only when `provider = "ollama"` (the default), so
existing deployments keep working untouched. `MISTRAL_API_KEY` is
only read when `provider = "mistral"`.

`base_url` may already end in `/v1` (Mistral's default does): the
proxy appends the endpoint path (`chat/completions`, `models`)
without doubling the version segment, so
`https://api.mistral.ai/v1` + `chat/completions` becomes
`https://api.mistral.ai/v1/chat/completions`, not
`…/v1/v1/chat/completions` (which the hosted API rejects with
404 "no Route matched with those values"). A base without the
suffix (Ollama's `http://localhost:11434`) gets `/v1` added as
before.

### User-added providers (runtime, per user)

Besides the instance-wide `internal` provider above, each
authenticated user can register their own providers at runtime —
`GET/POST /api/llm/providers`, `PATCH/DELETE /api/llm/providers/:name`
(plan 1796220971384). The API key is accepted write-only and stored
AES-256-GCM-encrypted in the credentials vault (service
`llm_provider_<name>`, field `api_key`); it is never returned, logged
or put in an audit row.

- `kind`: `openai` | `anthropic` | `mistral` | `ollama` (the last
  covers any local OpenAI-compatible server) | `openai_compatible`
  (free-form `base_url` speaking the OpenAI wire protocol — OpenRouter,
  Groq, vLLM, LiteLLM, …; `api_key` is optional for
  self-hosted endpoints).
- `GET /api/llm/providers/catalog` serves the featured-provider
  catalog (labels, fixed base_urls, key hints) rendered by the
  Settings → LLM featured cards.
- `visible_models`: `"all"` or a JSON array of model ids — a **display
  filter only** for the chat model picker; hidden models stay callable
  via `/v1/chat/completions` with an explicit `provider/model` id.
- Request routing: header `x-llm-provider: <name>` or a
  `provider/model` full id in the request body's `model` field;
  absent both, the `internal` provider is used. The chat session
  remembers its provider (`chat_sessions.llm_provider`).
- `/api/features` returns `llm_model_groups`: models grouped by
  provider (`internal` first, then the caller's), each entry carrying
  its `provider/model` full id.

For the `internal` provider the same display filter exists as
`[llm].visible_models` / `LLM_VISIBLE_MODELS` (`"all"` by default),
and both knobs are also editable at runtime per user from Settings →
LLM: `PATCH /api/llm/providers/internal` accepts `visible_models` and
`enabled` only (boot-config fields are rejected), persisted per user
in the `llm_internal_override` table (the baseline migration). Setting
`enabled = false` soft-disables the instance provider for that user —
it disappears from their `/api/features` `llm_model_groups` and
`/v1/chat/completions` rejects it. `GET
/api/llm/providers/internal/models` lists the internal upstream
models for the settings edit dialog; `GET
/api/llm/providers/:name/models` does the same for a saved user
provider, decrypting its vault key server-side (the browser never
sees the key).

### Request-body adaptation per provider

The proxy speaks the same OpenAI-compatible wire protocol to every
provider, but the generation-cap knob differs. The rules are owned
per provider module in `nagent-llm` (`openai.rs` for the generic
OpenAI-compatible wire, `ollama.rs` for the Ollama-native `options.*`
knobs, `mistral.rs` for the Mistral strictness below, `anthropic.rs`
for the `/v1/messages` translation); `provider.rs::adapt_request_body`
is the single entry point and dispatches on `provider` with an
exhaustive `match`, so every send path — chat rounds, tool loop,
subtasks, compaction, blueprint `llm.prompt` nodes, consolidation
adjudication — applies the chosen provider's rules.

- `provider = "ollama"` → `ollama_num_predict` / `ollama_num_ctx`
  are merged into the Ollama-native `options` object of the
  forwarded body (see the two dedicated sections below).
- any other provider → the `options` object is **stripped** from
  the forwarded body (strict hosted APIs may 422 on it), and the
  generic `[llm].max_tokens` (env `LLM_MAX_TOKENS`) is injected as
  the top-level `max_tokens` field. `ollama_num_predict` is honoured
  *as* `max_tokens` on non-Ollama providers when `max_tokens` itself
  is unset, so one knob covers both families — the generic
  `max_tokens` wins when both are set.
- `provider = "mistral"` → the client-supplied `temperature` is
  **dropped** from the forwarded body for temperature-locked models:
  reasoning models control sampling through `reasoning_effort` and
  answer any other value with 400 code 3051 ("temperature is
  controlled by reasoning_effort for this model; omit it or use
  1.0"). Resolved **discovered-first** (plan `1797532119304` §4.5):
  a fresh model card's `capabilities.reasoning` declares the lock
  (and a card declaring `reasoning: false` un-locks even a
  family-matching id — the upstream's own card is authoritative);
  without a fresh card the built-in `mistral-5*` / `mistral5*`
  families decide, which covers gateways that return bare ids. The
  rule is owned by the Mistral provider module
  (`nagent-llm/src/mistral.rs`): a Mistral-compatible gateway serving
  the same ids must declare `provider = "mistral"` to get the drop.
- `provider = "mistral"` reasoning support is likewise
  **discovered-first**: a fresh card's `capabilities.reasoning`
  maps a client-supplied `reasoning.level` onto `reasoning_effort`;
  without a card the built-in `mistral-5*` / `mistral5*` family
  applies (ratified behavior change, plan §4.2).

When a request still reaches the upstream with an explicit
`temperature` on a locked model (e.g. a caller that injects it after
the adapter ran), the upstream's 400 code 3051 is detected
(`client::detect_temperature_locked`) and surfaced as a typed
`temperature_controlled_by_reasoning` error — HTTP 400 with
`error.type`, the upstream's own message and actionable hints —
which the chat UI renders as a dedicated card instead of raw JSON
(plan `1797532119304` §4.4).

Every upstream request (chat completions, `/v1/models`, tool-loop
rounds) also carries a `User-Agent: nagent/<version>` header, which
some hosted APIs require.

### Startup validation (fail closed)

- `provider = "mistral"` without an API key → startup error naming
  `MISTRAL_API_KEY` / `[llm].api_key`.
- `provider = "mistral"` with a `base_url` host other than
  `api.mistral.ai` → allowed (Mistral-compatible gateways, Azure
  AI), logged at `WARN` with the resolved host.
- any provider with a non-loopback `base_url` over plain `http://`
  and an `api_key` set → `WARN` (the bearer token would cross the
  wire in cleartext).
- `provider = "openai-compatible"` without `base_url` /
  `default_model` → startup error.

### `max_tokens`

Generic per-response generation cap (in tokens) for non-Ollama
providers, forwarded as the top-level `max_tokens` field of
`/v1/chat/completions`. `None` (the default) leaves the upstream's
own cap untouched. On `provider = "ollama"` this knob is ignored —
use `ollama_num_predict` there.

- TOML key: `[llm].max_tokens`
- Env var: `LLM_MAX_TOKENS`

## Server-side knobs

Both knobs live on the `[llm]` section of `config.toml` (or the
matching env vars). They are designed to be set-and-forget;
the defaults are tuned for the long-thinking reasoning models
this proxy is meant to drive (DeepSeek-R1, Qwen3.5 with
thinking on, o1/o3).

### `llm_max_tool_rounds`

Hard cap on the number of tool-call rounds a single user turn
may trigger before the proxy surfaces an error bubble. Defends
against models that loop on a tool call. Default `64` covers
deep agent compositions where the model chains many tool calls
in a single turn; lower the cap for upstreams that show runaway
behaviour.

- TOML key: `[llm].llm_max_tool_rounds`
- Env var: `LLM_MAX_TOOL_ROUNDS`
- Clamp: `1..=256`

### `llm_max_auto_continues`

Maximum number of **auto-continue rounds** the loop appends
when the upstream emits `finish_reason: "length"` while
producing only reasoning (no visible `delta.content` yet). Each
auto-continue is a fresh upstream request asking the model to
"continue from where you left off and produce the visible
answer now". Default `32` is generous — a long reasoning chain
that needs 30+ truncations is rare; the cap exists to bound
upstream spend, not to constrain the model. Set to `0` to
disable the heuristic (the loop then closes the stream on
truncation, surfacing the reasoning text to the user and
leaving continuation to an explicit "continue" prompt).

- TOML key: `[llm].llm_max_auto_continues`
- Env var: `LLM_MAX_AUTO_CONTINUES`
- Clamp: `0..=64`

### `tool_debug_log_path` / `tool_debug_max_field_bytes`

Optional **tool-call debug log**: when a path is set, the proxy
appends one JSON event per line (JSONL) to that file for every
tool-loop event of every chat request — `request_start`, per-round
`round_begin` (the exact `tools=[]` names sent upstream plus the BM25
pre-selection with scores), `upstream_round_end` (finish reason,
tool calls with redacted arguments), `tool_dispatch` / `tool_result`,
`search_tools` queries and hits, `unknown_agent` suggestions, guard
trips and `request_end`. See
[`architecture/tool-loading.md`](architecture/tool-loading.md) §10
for the event catalogue. This is the artefact to hand over when a
tool-routing problem needs analysis.

The log is enabled **iff** the path is set (no separate boolean).
Parent directories are created; the file is opened append-only with
mode `0600` (unix). Every object key containing `token`, `password`,
`secret`, `api_key`, `authorization`, `cookie` or `credential`
(case-insensitive) is recursively replaced with `<redacted>`, and
every string leaf is truncated to `tool_debug_max_field_bytes` — but
the file may still contain user message content, so treat it as
sensitive and local-only; do not ship it to log aggregators. Write
failures never break a chat turn (they degrade to a `tracing` warn).

- TOML keys: `[llm].tool_debug_log_path`, `[llm].tool_debug_max_field_bytes`
- Env vars: `LLM_TOOL_DEBUG_LOG_PATH`, `LLM_TOOL_DEBUG_MAX_FIELD_BYTES`
- Defaults: `None` (off) / `4096`; the cap is clamped to `256..=1048576`

### `allow_permanent_tool_permissions`

Operator kill-switch for the per-user **permanent** tool grants
(plan 1796470390095): the "Toujours autoriser" button on the chat
approval card, the `[APPROVE_PERMANENT:tool_name]` sentinel, the
`tool_permissions` DB table, and the `/api/tool-permissions*` routes
(Settings → Tools tab). When `false`, the button is hidden, the
sentinel degrades to a session-only override, the tool-loop bypass
ignores the persisted rows, and the management routes mount empty
(404). Pinned always-ask tools (`email_send`, destructive MCP tools)
are unaffected — they never accept a permanent grant anyway.
Default `true`.

- TOML key: `[llm].allow_permanent_tool_permissions`
- Env var: `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS`

### `allow_user_skills`

Operator kill-switch for the per-user **skills** subsystem's prompt
side (plan 1796053196518 phase 2). When `false`, the proxy does not
inject the per-user skills block (`USER_SKILLS_MARKER`) into the
forwarded request, `build_skill_source` returns `None` so the
`load_skill` / `save_skill` agents fail closed, and a defensive
strip in `llm/privacy.rs` removes any skills block that slipped
through. Independent of `[skills].enabled` (`SKILLS_ENABLED`), which
kills the whole subsystem (routes + agents + block). Default `true`.

- TOML key: `[llm].allow_user_skills`
- Env var: `LLM_ALLOW_USER_SKILLS`

### `prompt_presets_dir`

Optional directory of **system-prompt presets** (plan P2-1 A3). The
chat composer's "Preset" dropdown lists the three embedded presets
(`concise-translator`, `sre-copilot`, `code-reviewer`, shipped under
`src/static/prompts/` and served from the binary) merged with every
`*.md` file found in this directory — plain Markdown fragments, the
file stem is the preset name. An operator can drop a new preset in
without a rebuild: the directory is rescanned on every listing, no
restart needed. On a name collision the operator file wins and the
embedded preset is hidden.

The catalogue is exposed over HTTP on the protected subtree:
`GET /api/prompt-presets` (list) and `GET /api/prompt-presets/{name}`
(body, `text/markdown`). The selected preset is prepended to the
system message of the next chat send (client-side; the server default
`[llm].system_prompt` stays authoritative and is injected by the
proxy ahead of it). Names are restricted to `[A-Za-z0-9_-]`, at most
64 characters — a path-injected value can never escape the directory.
Unset (the default): the embedded presets only.

- TOML key: `[llm].prompt_presets_dir`
- Env var: `LLM_PROMPT_PRESETS_DIR`

## Upstream-side knob: `ollama_num_ctx` (the actual lever for long thinking)

`ollama_num_ctx` (forwarded to the upstream as `options.num_ctx`)
controls how much conversation history + system prompt the model
can see at once. `ollama_num_predict` (next section) controls how
many tokens it can emit per response. Both matter; bumping only
one often hides the other.

`llm_max_auto_continues` is a fallback. The real fix for
"the model ran out of context mid-reasoning" is to give the
upstream more context. Each `num_ctx` bump roughly doubles
the amount of reasoning the model can produce in a single
round, and removes the auto-continue round-trips that cost
network latency and token budget.

The log line that means the upstream truncated:

```
slot release: id 0 | task 0 | stop processing: n_tokens = 4095, truncated = 1
```

`n_tokens = 4095` is the per-request token cap (here 4096 —
llama.cpp's default `n_ctx`). `truncated = 1` means the model
wanted to emit more but was cut off. Bumping `n_ctx` is the
fix.

### Ollama

`num_ctx` is the context-window size. Default 2048; bump to
**32768 or 65536** for reasoning models.

Three ways to set it, in increasing order of permanence:

1. **Per-request** via the OpenAI-compatible `/v1/chat/completions` API:
   ```json
   {
     "model": "deepseek-r1:32b",
     "messages": [...],
     "options": { "num_ctx": 32768 }
   }
   ```
2. **Per-model** in the Modelfile (recommended for a dedicated reasoning model):
   ```dockerfile
   # Modelfile
   FROM deepseek-r1:32b
   PARAMETER num_ctx 32768
   ```
   Then `ollama create reasoning-model -f Modelfile`.
3. **Server-wide** via the `OLLAMA_CONTEXT_LENGTH` env var on the Ollama process:
   ```bash
   OLLAMA_CONTEXT_LENGTH=32768 ollama serve
   ```

Verify with:

```bash
curl -s http://localhost:11434/api/show -d '{"name": "deepseek-r1:32b"}' | jq .model_info
# Look for "deepseek_r1.context_length": 32768
```

### Setting `num_ctx` through the proxy

The proxy exposes two equivalent paths for operators that prefer
not to touch the Modelfile:

- Env var: `LLM_OLLAMA_NUM_CTX=32768`
- TOML key: `[llm] ollama_num_ctx = 32768`

When set, the proxy forwards `options.num_ctx` on every
`/v1/chat/completions` request, including every tool-loop round
and every auto-continue round. The proxy wins on conflict: any
`options.num_ctx` the browser sets on a request body is
overridden by the server knob, so a misbehaving client cannot
shrink the context window. A `None` / unset value leaves the
upstream's `num_ctx` untouched — deployments that already pin
it via the Modelfile or `OLLAMA_CONTEXT_LENGTH` keep working
unchanged. The proxy only injects the field when the operator
opts in.

Recommended values mirror §5: `32768` for 9B–14B reasoners,
`65536` for 32B+ reasoners.

#### The one-time nudge when a thinking model runs on the default

When `ollama_num_ctx` is left unset **and** the selected model is a
known reasoning family (a built-in family or an entry of
`[llm].reasoning_models`), the proxy logs a one-time `warn` per model
naming the three ways to raise the window (P1-1, consolidated plan
§1.1). Ollama's 2048-token default truncates reasoning mid-thought, so
this is the signal to set the knob. The warning fires once per model per
process (the request path runs every tool-loop round); it never changes
the request — an unset knob still leaves the upstream `num_ctx`
untouched, so deployments that pin it via the Modelfile or
`OLLAMA_CONTEXT_LENGTH` are unaffected.

### llama-server (`llama.cpp`)

`llama-server` accepts the `-c` / `--ctx-size` flag at startup:

```bash
llama-server \
  -m /path/to/model.gguf \
  -c 32768 \
  --host 0.0.0.0 \
  --port 8080
```

For batch / one-shot modes, the equivalent flag is
`--ctx-size`. The OpenAI-compatible endpoint on llama-server
honours whatever `-c` is set to.

### Other OpenAI-compatible servers

- **vLLM**: `max_model_len` in the engine config or
  `--max-model-len 32768` on the CLI.
- **LM Studio**: set in the server UI under "Context Length".
- **OpenRouter / cloud providers**: the per-model context
  window is fixed by the provider; cannot be bumped from the
  client. This is exactly the case where `llm_max_auto_continues`
  matters — it lets the model keep producing across the
  provider's hard cap.

## Upstream-side knob: `ollama_num_predict` (the actual lever for per-response length)

`ollama_num_predict` (forwarded to the upstream as
`options.num_predict`) is **how many tokens the model may emit
in a single response**, distinct from `ollama_num_ctx` (how much
history the model can see). It is the most common cause of "the
model keeps reasoning but never produces an answer" symptoms on
reasoning models.

### The Ollama default that bites

Ollama's default `num_predict` is **128 tokens**. Reasoning
models stream a long thinking phase before any tool call or
visible text:

```
1203 chars of reasoning  → ~250 tokens wanted
128-token cap           -> cut off mid-thought
finish_reason: "length" -> triggers llm_max_auto_continues
"please continue" prompt -> model re-derives from scratch
                            (~50 chars of reasoning before
                            the next truncation)
```

…which produces a 30+ round auto-continue loop on a question
that should take one or two rounds. The model is not stupid;
it's being denied the budget to finish a thought.

### Fix

Set `ollama_num_predict` to `2048` (safe for 9B-class reasoners
like `qwen3.5:9b`) or `4096` (for 32B+ reasoners like
`deepseek-r1:32b`). One line:

```bash
LLM_OLLAMA_NUM_PREDICT=2048
```

…or in `config.toml`:

```toml
[llm]
ollama_num_predict = 2048
```

The proxy forwards this to the upstream as
`options.num_predict` on every `/v1/chat/completions` request,
including the tool-loop rounds. Setting it is purely additive —
operators who do not opt in keep the upstream's choice (e.g.
Ollama's 128-token default for non-reasoning models is fine).
The proxy wins on conflict: any `options.num_predict` the
browser sets on the request body is overridden by the server
knob, so a misbehaving client cannot force a tiny
`num_predict` on a reasoning model.

- Env var: `LLM_OLLAMA_NUM_PREDICT`
- TOML key: `[llm].ollama_num_predict`
- Recommended: `2048` for 9B reasoners, `4096` for 32B+ reasoners
- A `None` / unset value leaves the upstream's default alone —
  the proxy only injects the field when the operator opts in.

This is the single most effective knob for stopping the
auto-continue loop. Bumping `llm_max_auto_continues` is a
safety net for cloud-hosted providers with fixed small caps;
bumping `ollama_num_predict` is the actual fix for local Ollama.

## How auto-continue interacts with the upstream cap

When the proxy sees `finish_reason: "length"` and the round
emitted no visible content, it appends a "please continue"
user message to the conversation and re-requests from the
upstream. The new round starts with a **fresh** context
window on the upstream — the model does not get the prior
truncation as input (that would double-count tokens). What
the user does see, in real time on the chat UI, is the
reasoning text from each prior round (streamed verbatim via
SSE), so the `<details>` block accumulates the model's
thinking as the loop progresses.

The loop closes when:

- The upstream emits `finish_reason: "stop"` (clean completion)
  or `finish_reason: "tool_calls"` (the model wants to call
  an agent — the tool loop dispatches it).
- The upstream emits `finish_reason: "length"` with visible
  content (e.g. the model produced half a sentence and ran out
  of context — the user gets what they got).
- `llm_max_auto_continues` is hit — the proxy surfaces a
  clear SSE `error` event naming the cap so the chat UI can
  render a friendly bubble ("the model kept reasoning after
  32 auto-continues without producing an answer; try a shorter
  question or a different model").

## Context-window management

Three features share one set of knobs: the header indicator, the
proactive compaction at 95%, and the recovery path for a
`context_length_exceeded` 400. All are off when the window size cannot
be determined.

### Where the window size comes from

`resolve_context_window` resolves in this order and caches the answer
for 5 minutes per model. Every probe has a 3 s timeout and degrades to
"unknown" on failure.

1. **Discovered capabilities** (plan `1797532119304` §6/§8) — a fresh
   model card from the upstream's `GET /v1/models` listing, held in the
   in-memory registry (`nagent-llm::capabilities`, 24 h TTL, keyed by
   normalized `base_url`). Mistral cards publish `max_context_length`
   exactly; every successful listing fetch (page load, `/v1/models`,
   settings test) refreshes the registry. A fresh card wins over the
   config map below — the upstream's own card is authoritative.
2. `[llm.model_context_lengths]` — exact model id, then prefix match
   (so `"qwen3.5:35b" = 32768` also covers `internal/qwen3.5:35b`).
3. **The provider's own probe**, owned by its module
   (`nagent-llm/src/{ollama,openai,mistral,anthropic}.rs`, dispatched
   exhaustively): Ollama → `POST {base_url}/api/show` reading the
   `*.context_length` entry of `model_info`, falling back to llama.cpp
   `GET {base_url}/slots` (largest `n_ctx`); OpenAiCompatible → the
   `/slots` probe; Mistral → the `/v1/models` cards (which also record
   the listing into the registry); Anthropic → none (its listing
   publishes no window).
4. `[llm].ollama_num_ctx`, when the operator pinned it — **Ollama
   providers only** (consolidated plan §1.3 P0-1): the knob is only
   forwarded as `options.num_ctx` on the Ollama dialect, so it never
   backs the window of another provider. On a non-Ollama provider the
   window stays "unknown" unless the config map, a discovered card or
   a probe resolved it, and the compaction gate stays silent rather
   than compacting against a limit the upstream does not have.

The registry is in-memory only (plan §4.6 v1, operator-chosen): after
a restart the first listing fetch re-populates it, and until then the
resolution falls back to the tiers below exactly as before.

### The header indicator

After every drained round the tool loop emits an SSE
`event: context_usage` frame:

```json
{"prompt_tokens": 12400, "completion_tokens": 512, "window": 32768, "pct": 38, "estimated": false, "suggest_compact": false}
```

The chat header renders it next to the model picker as
`ctx 12.4k / 32k · 38%` with a thin bar: neutral below 80%, amber at
80–95%, red at or above 95%. When `pct` reaches `context_warn_pct`
(default 80) the frame carries `suggest_compact: true` and the pill
becomes clickable: one click calls `POST /v1/chat/session/:sid/compact`,
which flags the session so its next turn compacts the history once
regardless of `auto_compact_threshold_pct`. When `window` is unknown the
percentage and the bar are omitted; when `estimated` is true (the
upstream reported no usage and the value is a `chars / 4` estimate) the
number is prefixed with `~`. `context_usage_in_ui = false`, env
`LLM_CONTEXT_USAGE_IN_UI`, stops the event entirely.

Non-Ollama providers get `"stream_options": {"include_usage": true}`
injected into their request so the upstream emits the `usage` object at
all; an explicit value from the caller wins. The injection only happens
when the request has `"stream": true` — `stream_options` is invalid on a
non-streaming request and strict hosted APIs answer 400 on it, so on
`stream: false` bodies (blueprint `llm.prompt` nodes, subtasks, compaction
summaries) the key is removed instead. Ollama and llama-server
always report `prompt_eval_count` / `eval_count` on their final chunk,
so they need nothing extra.

### Proactive compaction at the threshold

After each round, if `auto_compact` is on, the window is known and the
round was **not** estimated, and `prompt_tokens * 100 >=
auto_compact_threshold_pct * window`, the loop summarizes the older
history before opening the next round — instead of waiting for the
upstream to reject it. A session flagged via `POST …/compact` is
compacted once even below the threshold or on an estimated round. At
most `max_compactions_per_turn` compactions happen per user turn.

### Tool results: full payload to the UI, summary to the model

Every tool result is streamed whole to the browser over the
`tool_result` SSE frame and persisted whole in `chat_tool_events`
(`content_full`, the baseline migration), so a reload re-renders the full
flow. Only the model-facing copy is reduced: when
`tool_prompt_summarize` is on (default) and the payload exceeds
`tool_prompt_max_chars`, the `role: "tool"` message pushed into the
history carries a structured summary instead — tool name, size, the
lines containing `error` / `failed` / `panicked` (capped), and the
tail of the output — while the raw payload stays available to the human
(`content_llm` records exactly what the model received).

The same cap is applied **server-side to the client-sent history**:
the browser re-sends the full `messages` array on every turn, so
`llm/proxy/mod.rs` rewrites any incoming `role: "tool"` string `content`
over `tool_prompt_max_chars` through the same summarizer before
forwarding (`summarize_client_tool_history` in `llm/tool_output.rs`).
Without this, a dev session with a few large `local_exec` outputs
exceeds the model's context window on the next turn.

The summarizer is a non-streaming request to the same model with
`tools` stripped and `max_tokens = compact_summary_max_tokens`. Its
system prompt requires verbatim preservation of file paths, commands,
identifiers, error texts, decisions and user preferences; small talk is
dropped. The rewritten history is: every leading `system` message, one
new `system` message carrying the summary, then the last
`context_keep_last_messages` units **verbatim**. An
`event: context_compacted` frame reports `before_units` / `after_units`.

### A unit is not a message

History is rewritten in units, never in bare messages. An `assistant`
message carrying `tool_calls` is glued to the `role: "tool"` messages
that answer it; dropping one without the other makes the upstream reject
the next request with "tool message without a preceding tool_call".
Every other message is a unit of its own, and leading `system` messages
are never dropped or summarized.

### Recovering from a 400

Round 0 sends the history the client built, so the proxy does not
rewrite it: a `context_length_exceeded` 400 there becomes a structured
error (`error.type = "context_length_exceeded"` plus `hints`, HTTP 400,
`x-error-type` header) and the user decides.

From round 1 onward the bloat is our own tool output, so the loop
recovers on its own, up to `max_context_retries` times per 400:
compact once (when `auto_compact` is on), then shrink-drop down to
`context_keep_last_messages` units, then give up with the typed SSE
error (`event: error`, `type: context_length_exceeded`, `hints`). The
raw upstream body is never forwarded — only the extracted message,
truncated to 300 characters.

### Recovering from a retryable round-open failure

When the upstream refuses the round before any token is streamed —
connection-level failure (refused / timeout / DNS) or a 5xx / 429
response — the tool loop retries with exponential backoff instead of
failing the turn: attempt *n* waits `retry_backoff_ms * 2^(n-1)`
milliseconds (500, 1000, 2000, … with the defaults), up to
`max_retries` attempts. A 4xx (except 429) is the upstream rejecting
the request itself, so it is never retried; mid-stream failures are
handled by the round's stream drain, not here. When the attempts run
out, the last outcome surfaces through the existing error path (the
SSE `error` event with the upstream's status and body).

### Knobs

| TOML key | Env var | Default | Range |
| --- | --- | --- | --- |
| `[llm].context_usage_in_ui` | `LLM_CONTEXT_USAGE_IN_UI` | `true` | bool |
| `[llm].auto_compact` | `LLM_AUTO_COMPACT` | `true` | bool |
| `[llm].auto_compact_threshold_pct` | `LLM_AUTO_COMPACT_THRESHOLD_PCT` | `70` | 1–100 |
| `[llm].compact_summary_max_tokens` | `LLM_COMPACT_SUMMARY_MAX_TOKENS` | `2048` | 128–32768 |
| `[llm].context_keep_last_messages` | `LLM_CONTEXT_KEEP_LAST_MESSAGES` | `8` | 2–64 |
| `[llm].max_context_retries` | `LLM_MAX_CONTEXT_RETRIES` | `2` | 0–5 |
| `[llm].max_compactions_per_turn` | `LLM_MAX_COMPACTIONS_PER_TURN` | `3` | 1–10 |
| `[llm].max_retries` | `LLM_MAX_RETRIES` | `2` | 0–5 |
| `[llm].retry_backoff_ms` | `LLM_RETRY_BACKOFF_MS` | `500` | 100–10000 |
| `[llm].tool_prompt_summarize` | `LLM_TOOL_PROMPT_SUMMARIZE` | `true` | bool |
| `[llm].tool_prompt_max_chars` | `LLM_TOOL_PROMPT_MAX_CHARS` | `8000` | 256–1048576 |
| `[llm].context_warn_pct` | `LLM_CONTEXT_WARN_PCT` | `80` | 1–100 |
| `[llm].subtask_model` | `LLM_SUBTASK_MODEL` | _(unset)_ | `provider/model` full id or bare model id (internal) |
| `[llm].subtask_models_allowlist` | `LLM_SUBTASK_MODELS_ALLOWLIST` (comma-separated) | empty | glob patterns on the full id |
| `[llm.model_context_lengths]` | `LLM_MODEL_CONTEXT_LENGTHS` (JSON object) | empty | — |
| `[llm].reasoning_models` | `LLM_REASONING_MODELS` (JSON array) | empty | — |
| `[llm].reasoning_default` | `LLM_REASONING_DEFAULT` | `auto` | auto/off/low/medium/high |

### Subtask model selection (`task_spawn`)

A `task_spawn` delegation resolves its model per spawn through a
four-tier ladder: the tool call's optional `model` argument (a
`provider/model` full id from the caller's catalog) → the user's
**Subtask model** preference (Settings → LLM, stored in
`user_preferences.subtask_model`) → this operator default
(`[llm].subtask_model`) → the parent turn's model. The tool argument
is validated against the caller's model catalog (an unknown id is
rejected with the list of valid ids; an unreachable upstream skips
the check rather than rejecting a valid model), and both choice
tiers are railed by `[llm].subtask_models_allowlist` — glob patterns
matched against the `provider/model` full id (case-insensitive, `*`
wildcard, prefix match without `*`). The operator default itself is
exempt from the allowlist. The approval card names the requested
model and the fenced report records the effective one. Resolution
goes through the same per-request provider resolution as chat, so a
user can only ever pick models from their own catalog, with their
own vault keys.

For local models served by an external harness, fill
`[llm.model_context_lengths]` with their exact window (e.g.
`"qwen3.5:35b" = 131072`) so the window is known without an upstream
probe — the threshold and the pill then work from the first round.

`[llm].reasoning_models` is the reasoning-capability map (plan
`1797985400000` R1): each entry pairs case-insensitive model-id
patterns (`*` is the only wildcard; a pattern without `*` matches by
prefix) with the reasoning levels they honour (`low`, `medium`,
`high`; omit the key for all three). It is additive on top of the
built-in families — qwen3/qwen4, deepseek-r1, o1/o3/o4 and gpt-5 on
the OpenAI-compatible path (Ollama included), mistral-5/mistral5 on
the Mistral path, and the Claude 3-7 / 4.x / fable families on
Anthropic — so local builds and vLLM-served models work without a
code change. Both tiers sit **below** the discovered tier (plan
`1797532119304` §6): a fresh upstream model card's
`capabilities.reasoning` overrides them in both directions, and the
families/operator map are the fallback for upstreams that publish
bare ids:

```toml
[[llm.reasoning_models]]
patterns = ["local-thinker*"]
levels = ["low", "medium"]
```

The env var carries the same array as JSON
(`LLM_REASONING_MODELS='[{"patterns":["qwen4*"]}]'`) and wins
wholesale when set. Models outside both the built-ins and the map
fail open: the requested level is dropped and the provider default
stands.

### Strata (OpenAI-compatible gateway)

Strata has no dedicated provider variant — wire it as
`provider = "openai-compatible"` (P1-1, consolidated plan §1.1):

- **Capability map.** List the model ids your Strata deployment serves
  under `[llm].reasoning_models` so the model picker's reasoning
  submenu filters levels per model and the `num_ctx` nudge (§ *Upstream-side knob:
  `ollama_num_ctx`*) recognises them as thinking models:

  ```toml
  [[llm.reasoning_models]]
  patterns = ["<strata-model-id>*"]
  levels = ["low", "medium", "high"]
  ```

- **No-code Anthropic alternative.** Strata also exposes an
  Anthropic-compatible endpoint. Point `[llm].base_url` at its
  `/anthropic` path and set `provider = "anthropic"`; the existing
  Anthropic translation (`reasoning.level` → `thinking` block, SSE
  rewritten back to OpenAI chunks) then applies with no code change.

#### Live-wire verification (operator runbook)

Response-side dialect normalisation (`reasoning_content` / `thinking`
deltas rewritten onto `reasoning`) is unit- and e2e-tested, but two
facts can only be confirmed against a real Strata deployment and are
therefore **not** in the automated suite:

1. **Which delta field Strata streams** the trace on. Both candidates
   are already normalised, so either works; note which one your
   deployment emits.
2. **Whether `reasoning_effort` is honoured.** The proxy sends it
   top-level for mapped models and fails open otherwise (dropped,
   logged at `debug`, never a 400). Verify Strata applies it; if it
   ignores the field, the provider default stands.

To verify: send a chat request with `reasoning: {"level": "high"}` for a
mapped Strata model, then inspect the streamed deltas and the upstream
request log.

`[llm].reasoning_default` (plan `1797985400000` R1-b) is the
server-side default for chat requests that carry no `reasoning`
field: `auto` sends no knob at all (provider default), the other
levels are injected as `reasoning: {"level": …}` and then gated by
the capability map exactly like a client-supplied choice. The
proactive compaction also gates **before round 0** (plan
`1797985400000` H1): when the client-sent history already sits at or
above `auto_compact_threshold_pct` of the window, the oldest non-tool
units are shrunk before the first upstream call instead of letting
the provider 400.

Env wins over TOML, which wins over the default, like every other
`[llm]` key.

# nagent

Local web app written in Rust that streams microphone audio from the browser,
runs it through Silero VAD on the client, and transcribes it server-side using
`whisper.cpp` (GPU-accelerated) over a binary WebSocket protocol.

Multiple WebSocket clients are isolated from each other: a session ID is
generated server-side at upgrade time and never accepted from the client, so
no audio or transcript can ever leak across sessions.

![nagent web UI: STT transcript and Discussion chat views side by side](docs/screenshots/example_app.png)

## Workspace layout

- `crates/stt-proto` — wire types and `postcard` codec for the WS protocol.
- `crates/stt-core` — `WhisperBackend` trait, `whisper-rs` implementation,
  inference worker and queue.
- `crates/nagent-tts` — TTS engines (`TtsSettings` projection + mock):
  Piper (default) and Kokoro-82M (opt-in `kokoro` feature).
- `crates/nagent-server` — `axum` HTTP server (web UI, LLM proxy, agents,
  auth, documents), embedded static frontend. Voice-less by construction.
- `crates/nagent-voice-service` — the standalone STT (Whisper WebSocket
  `/ws`) + TTS (`/v1/audio/*`) binary (plan 1791998742957).

## Prerequisites

- Rust 1.100+ (the workspace uses edition 2024; the Docker builders use the
  pinned `rust:1.100-trixie` image).
- For GPU voice builds: a working Vulkan, CUDA, or ROCm/HIP toolchain on the
  host. Without one, whisper.cpp falls back to CPU.
- A ggml-format Whisper model, e.g. `ggml-base.bin` from
  <https://huggingface.co/ggerganov/whisper.cpp> (consumed by the **voice
  service**, not by `nagent-server`).

## Quick start (local CPU)

The deployment is split into two processes (plan 1791998742957): the main
server on `:8080` and the voice service on `:8081`. They share one HMAC
secret (`VOICE_EXTERNAL_SHARED_SECRET` on the server, `VOICE_AUTH_SHARED_SECRET`
on the voice service):

```
make build
openssl rand -hex 32 > /tmp/voice-secret
export VOICE_EXTERNAL_URL=http://127.0.0.1:8081 \
       VOICE_EXTERNAL_SHARED_SECRET=$(cat /tmp/voice-secret)
make voice-run-mock &        # mock STT at runtime — no model needed
make run                     # main server on :8080
```

Then open <http://localhost:8080> in a recent Chrome / Edge / Firefox.
For real speech recognition, run `make voice-run` instead of
`voice-run-mock` with `VOICE_STT_WHISPER_MODEL_PATH=/path/to/ggml-base.bin`.
Note: the voice service always compiles the real whisper + Piper backends,
so building it needs the system dev packages (`libclang-dev`, `cmake`,
`espeak-ng`, `libsonic-dev`, `libpcaudio-dev`, `libssl-dev`) even for a
mock smoke run.

## Docker (GPU)

```
make docker-build                 # nagent/nagent-server (voice-less)
make docker-build-voice-vulkan    # nagent/nagent-voice-service (Vulkan + TTS)
VOICE_AUTH_SHARED_SECRET=$(cat /tmp/voice-secret) make docker-run-voice
```
See `deploy/docker-compose.yml` for a full split stack.

## Kubernetes

```
make kustomize-build-prod | kubectl apply -f -
```

The model is downloaded into a PVC by an init Job before the deployment
starts. See `deploy/k8s/` for details.

## Configuration

Every runtime setting is either a Cargo feature, a Dockerfile build argument,
an environment variable, or a TOML file passed via `--config <path>` — no
source changes are required. A `.env` file in the working directory is loaded
automatically by `dotenvy` at startup, and a TOML overlay is loaded when
`--config` is supplied. Precedence is **env > TOML > default**, so containers
and `.env` files still override any TOML values.

### Cargo features

`nagent-server` exposes the agent features. `nagent-voice-service` has **no
on/off voice features**: the whisper-rs STT backend and the Piper TTS engine
are always compiled in, and enable/disable is pure runtime config
(`[stt].enabled` / `stt.backend`, `[tts].enabled` / `[tts].engine` in
`voice.toml`, or the `VOICE_STT_*` / `VOICE_TTS_*` env vars). The cargo
features left on the voice service are the `whisper-rs-*` GPU backend
variants (forwarded to `stt-core`) and `nagent-tts/kokoro` — the opt-in
Kokoro-82M TTS engine (plan 1797500000003; runtime-selected via
`[tts].engine = "kokoro"`). The features are combined through the `make`
targets and the Dockerfile build args (`Dockerfile` for the server,
`Dockerfile.voice` for the voice service).

| Feature                         | Crate | Effect                                                                          |
| ------------------------------- | ----- | ------------------------------------------------------------------------------- |
| `web-agent`                     | `nagent-server` | Register the server-side `web_fetch` chat agent.                                         |
| `datetime-agent`                | Register the `get_datetime` chat agent (pulls `chrono` + `chrono-tz`).                   |
| `weather-agent`                 | Register the `get_weather` chat agent (WeatherAPI.com, free API key required).            |
| `stock-agent`                   | Register the `get_stock_quote` chat agent (Stooq CSV, no API key).                       |
| `calculate-agent`               | Register the `calculate` chat agent (local `meval`-backed expression evaluator).         |
| `unit-convert-agent`            | Register the `unit_convert` chat agent (pure-local conversion tables).                  |
| `wikipedia-agent`               | Register the `wikipedia` chat agent (REST `wikipedia.org`, no API key, `User-Agent` set).|
| `dictionary-agent`              | Register the `dictionary` chat agent (Free Dictionary REST API, no API key).             |
| `x-agent`                       | Register the `x_timeline` chat agent (per-user X / Twitter home timeline via the v2 API; PKCE OAuth flow + self-managed refresh). Operator opt-in via `X_OAUTH_CLIENT_ID`. See `docs/integrations/x.md`. |
| `email-agent`                   | Register the six IMAP/SMTP chat agents (`email_list_inbox`, `email_get_message`, `email_search`, `email_send`, `email_mark_read`, `email_draft_reply`) + the two setup-only probe endpoints. Operator opt-in via `EMAIL_ALLOWLIST`. Ships the architecture, capability traits, ServiceDefs, configs, audit rows, DB migration, and the TCP+TLS+IMAP/SMTP wire layer (plan 1791566269874). `email_draft_reply` saves a reply as an IMAP draft and never sends. See `docs/integrations/email.md`. |
| `github-agent`                  | Register the twenty-two read-only `github_*` chat agents (`github_me`, `github_list_repos`, `github_get_repo`, `github_list_issues`, `github_get_issue`, `github_list_prs`, `github_get_pr`, `github_list_notifications`, `github_search_issues`, `github_read_file`, `github_list_accounts`, plus the project-analysis tools `github_get_pr_files`, `github_get_pr_diff`, `github_list_pr_commits`, `github_list_pr_reviews`, `github_list_pr_comments`, `github_get_repo_tree`, `github_search_code`, `github_list_org_repos`, `github_get_commit`, and the CI tools `github_list_workflow_runs`, `github_get_job_log` — the latter two need the `actions:read` scope) + the setup-only `POST /api/integrations/github/probe` endpoint + the multi-account CRUD (`/api/integrations/github/accounts`). Per-user personal access token in the credentials vault, plus optional extra named accounts (`github.accounts`) with cross-account `account:"all"` aggregation. See `docs/integrations/github.md`. |
| `shortcut-api`                  | **Part of `all-agents`.** The pure-API side of the Shortcut integration, no LLM involved: the `shortcut` vault service catalogue entry, the setup probes (`POST /api/integrations/shortcut/probe{,-teams,-workflows}`), the OAuth connect flow (`/api/auth/login/shortcut/*` when `[shortcut_oauth]` is enabled), and the Stories dashboard endpoints (`/api/integrations/shortcut/stories*`). See `docs/integrations/shortcut.md`. |
| `shortcut-agent`                | **Default OFF** (not part of `all-agents`; opt-in only). Register the thirteen `shortcut_*` chat agents (twelve read-only + the `shortcut_create_story` write) — the MCP server (`mcp-agent`) is the default Shortcut surface in chat. Implies `shortcut-api`. Per-user OAuth token (preferred) or API token in the credentials vault. See `docs/integrations/shortcut.md`. |
| `local-fs-agent`                | **Part of `all-agents`.** Register the read-only local-filesystem agents (`local_list_files`, `local_read_file`, `local_find`, `local_grep`), sandboxed to `[agents.local_fs].allowed_roots` (empty = feature disabled at runtime). See `docs/integrations/local-fs.md`. |
| `local-write-agent`             | **Part of `all-agents`.** Register the sandboxed write agents (`local_write_file`, `local_edit_file`, `local_delete_file`) — per-call confirmation with content preview. See `docs/integrations/local-fs.md`. |
| `local-exec-agent`              | **Part of `all-agents`.** Register the `local_exec` agent: run one allowlisted command (argv array, no shell; `git` read-only verbs only) with cwd inside `[agents.local_fs].allowed_roots`, scrubbed child environment, per-call timeout and output caps. See `docs/integrations/local-exec.md`. |
| `mcp-agent`                     | `nagent-server` | Register the `mcp_<server>_<tool>` agents: remote MCP servers (streamable HTTP, via the official `rmcp` SDK) projected into the agent registry. Operator-level servers from `[agents.mcp].servers[]` at boot, plus per-user registration via `/v1/mcp/servers*` (row in `mcp_servers`, bearer token in the credentials vault). See `docs/integrations/mcp.md`. |
| `whisper-rs-vulkan`             | `nagent-voice-service` | Enable the Vulkan GPU backend (needs `libvulkan-dev` at build time). The CPU whisper-rs backend is always compiled. |
| `whisper-rs-cuda`               | `nagent-voice-service` | Enable the CUDA GPU backend (needs CUDA toolkit at build time).            |
| `whisper-rs-hipblas`            | `nagent-voice-service` | Enable the ROCm/HIP GPU backend (needs ROCm toolchain at build time).       |

> **Important:** the `nagent-server/...` prefix you may see in older
> docs, release notes, or local branches is a **silent no-op** when the
> server itself is the build target (`-p nagent-server`). Cargo
> ignores it without a warning, so the binary ships with `default`
> features only and the runtime logs e.g.
> `agent registry empty (no agents compiled in)` — even though the
> Makefile/Dockerfile *appears* to enable everything. Address each
> crate's own features with `-p <crate> --features …` and bare names
> (`web-agent`, …); the voice GPU features are named `whisper-rs-*` on
> `nagent-voice-service` and forward to `stt-core/whisper-rs-*`.

The three GPU features are mutually exclusive — enabling more than one
wastes build time and can fight over system libraries. The
`*-agent` features are independent: each adds one tool to the agent
registry. The LLM-facing `tools=[]` is now a dynamic surface
(plan 1791317253718) — the proxy always ships `search_tools`
plus a per-round BM25 pre-selection plus the per-session
discovered-tools set, so adding an agent no longer grows the
`tools[]` payload on every round. `search_tools` results carry the
full JSON Schemas and are added to the next round's `tools[]`
automatically, and the tool loop blocks a third consecutive
search-only round with a `[stop]` tool result, so the model calls
the right tool directly instead of looping on discovery. All `make run*` targets enable
`web-agent` plus the daily agents so a fresh build has the full
set available; disable any of them by editing the target's
`--features` list.

### Dockerfile build arguments

`Dockerfile` (main server) takes no build args — the server binary is
voice-less by construction. `Dockerfile.voice` (voice service) takes:

| Arg        | Default   | Values                  | Notes                                                                |
| ---------- | --------- | ----------------------- | -------------------------------------------------------------------- |
| `BACKEND`  | `cpu`     | `cpu`, `vulkan`, `cuda`, `hipblas` | Selects the GPU cargo feature (`whisper-rs-*`) at build time. The whisper-rs CPU backend and the Piper TTS engine are **always** compiled — there is no mock build variant; use `VOICE_STT_BACKEND=mock` / `VOICE_TTS_ENABLED=false` at runtime for a no-model smoke run. |

The voice builder and runtime stages use Debian **trixie** (`rust:1.100-trixie`
/ `debian:trixie-slim`), not bookworm: the prebuilt onnxruntime binary that
`ort-sys` downloads is compiled against glibc ≥ 2.38, and linking it on
bookworm (glibc 2.36) fails with undefined `__isoc23_strtol`/`__isoc23_strtoll`/
`__isoc23_strtoull` symbols. The CUDA and HIP toolchains are **not** installed
in the `rust:1.100-trixie` base image; supply them via an extended base image
if you pick those backends. The Vulkan loader (`libvulkan1`) is installed automatically in the
runtime stage when `BACKEND=vulkan`. The builder stage always installs
`cmake` + `make` (whisper.cpp is compiled through cmake), `libclang-dev`
(bindgen — the base image no longer ships libclang), `espeak-ng` +
`libsonic-dev` + `libpcaudio-dev` (Piper TTS), and adds the `rustfmt`
rustup component, which bindgen uses to format the generated bindings.

### Environment variables

Server variables are read by `Config::from_env()` in
`crates/nagent-server/src/config.rs`; voice-service variables
(`VOICE_*`) are read by `crates/nagent-voice-service/src/config.rs` —
see [`docs/examples/voice-service.toml.example`](docs/examples/voice-service.toml.example)
for the full `VOICE_*` list. Since the voice split (plan 1791998742957)
the old voice env names (`WHISPER_MODEL_PATH`, `STT_ENABLED`, `TTS_*`,
`MAX_AUDIO_FRAME_*`, `WS_MAX_*`, `STT_RATE_PER_MIN`, …) no longer exist on
`nagent-server` — the server requires the `VOICE_EXTERNAL_*` group instead
(fail-closed at boot), and everything voice-related lives on the voice
service under `VOICE_*`.

| Variable                     | Default                                       | Section        | Meaning                                                                                                       |
| ---------------------------- | --------------------------------------------- | -------------- | ------------------------------------------------------------------------------------------------------------- |
| `BIND_ADDR`                  | `0.0.0.0:8080`                                | Core           | Socket address the HTTP server binds to.                                                                      |
| `VOICE_EXTERNAL_URL`         | _(required)_                                  | Voice split    | Base URL of `nagent-voice-service`. Mirrors `[voice.external].url`. Boot fails without the section.         |
| `VOICE_EXTERNAL_SHARED_SECRET` | _(required, ≥ 32 chars)_                    | Voice split    | HMAC secret signing the browser JWTs; MUST equal the voice service's `VOICE_AUTH_SHARED_SECRET`. Generate with `openssl rand -hex 32`. Never logged. Mirrors `[voice.external].shared_secret`. |
| `VOICE_EXTERNAL_WS_URL`      | derived from `VOICE_EXTERNAL_URL`             | Voice split    | WS URL handed to the browser (`http→ws`, `https→wss`, `+/ws`). Mirrors `[voice.external].ws_url`.             |
| `VOICE_EXTERNAL_HTTP_URL`    | derived from `VOICE_EXTERNAL_URL`             | Voice split    | HTTP base URL handed to the browser. Mirrors `[voice.external].http_url`.                                     |
| `VOICE_EXTERNAL_TOKEN_AUDIENCE` | `nagent-voice`                            | Voice split    | JWT `aud` claim.                                                                                              |
| `VOICE_EXTERNAL_TOKEN_TTL_SECONDS` | `86400`                                | Voice split    | JWT lifetime in seconds.                                                                                      |
| `VOICE_EXTERNAL_ISSUER`      | `nagent-server`                               | Voice split    | JWT `iss` claim.                                                                                              |
| `REQUEST_TIMEOUT_MS`         | `30000`                                       | HTTP guardrails| Per-request timeout (`tower_http::timeout::TimeoutLayer`) applied to every non-streaming `/v1/*` and `/api/*` route. SSE (`/v1/chat/completions`) stays exempt. Floored at 1 s. |
| `BODY_LIMIT_BYTES`           | `2097152` (2 MiB)                             | HTTP guardrails| Maximum size of a single HTTP request body, applied via `axum::extract::DefaultBodyLimit` to the whole `/v1/*` and `/api/*` subtree. Oversized uploads are rejected with `413 Payload Too Large` (or a transport-level abort) before they reach a handler. Floored at 1 KiB. |
| `EGRESS_CIRCUIT_BREAKER_ENABLED` | `true`                                    | Egress (AR1)   | Master switch for the per-host outbound circuit breaker. When a host accumulates `EGRESS_CIRCUIT_BREAKER_FAILURE_THRESHOLD` consecutive service failures (transport / DNS errors, 5xx — a 4xx means the service answered and does not count), requests to that host are rejected locally with `circuit breaker open` until the cooldown elapses, then one probe request is admitted (half-open). Mirrors `[egress].circuit_breaker_enabled`. |
| `EGRESS_CIRCUIT_BREAKER_FAILURE_THRESHOLD` | `5`                            | Egress (AR1)   | Consecutive service failures that trip the breaker open for one host. Floored at 1. Mirrors `[egress].circuit_breaker_failure_threshold`. |
| `EGRESS_CIRCUIT_BREAKER_COOLDOWN_SECS` | `30`                                  | Egress (AR1)   | Cooldown before an open circuit admits a half-open probe, in seconds. Mirrors `[egress].circuit_breaker_cooldown_secs`. |
| `NAGENT_ALLOWED_ORIGINS`     | _(empty → derived from `BIND_ADDR`)_          | Origin/Host guard| Comma-separated list of `Origin` allow-list entries (`scheme://host[:port]`). Empty by default — the allow-list is derived from `[server].bind_addr` (loopback names plus the bind host; a wildcard bind `0.0.0.0`/`::` also derives `127.0.0.1`/`[::1]`/`localhost` with `http`). Mirrors `[server].allowed_origins].origins` in TOML. |
| `LLM_RATE_PER_MIN`           | `30`                                          | Rate limits    | Inbound LLM HTTP requests allowed per source IP per minute (`/v1/chat/completions`, `/v1/models`).           |
| `WEBHOOKS_ENABLED`           | `true`                                        | Webhooks       | Master switch for `POST /api/webhooks/:source`. Mirrors `[webhooks].enabled`. See `docs/webhooks.md`.        |
| `WEBHOOKS_MAX_BODY_BYTES`    | `1048576` (1 MiB)                             | Webhooks       | Raw-body cap on webhook deliveries (413 above it). Mirrors `[webhooks].max_body_bytes`.                   |
| `WEBHOOKS_GITHUB_SECRET`     | _(empty)_                                     | Webhooks       | HMAC secret of the GitHub webhook (`X-Hub-Signature-256`). Empty = the GitHub source answers 503. Never logged. Mirrors `[webhooks].github_secret`. |
| `WEBHOOKS_RATE_PER_MIN`      | `60`                                          | Rate limits    | Inbound webhook deliveries allowed per source IP per minute (`POST /api/webhooks/:source`). Mirrors `[server.rate_limits].webhooks_per_min`. |
| `WEBHOOKS_DRAIN_*`, `WEBHOOKS_MAX_BINDINGS_PER_USER` | see example file | Webhooks | webhook→runs drain knobs (plan 1797490828000, P1-4): `WEBHOOKS_DRAIN_ENABLED`, `WEBHOOKS_DRAIN_TICK_SECS`, `WEBHOOKS_DRAIN_BATCH`, `WEBHOOKS_DRAIN_RUN_SLOTS`, `WEBHOOKS_DRAIN_STALE_SECS`, `WEBHOOKS_DRAIN_MAX_AGE_HOURS`, `WEBHOOKS_MAX_BINDINGS_PER_USER`. Mirrors `[webhooks].drain_*`. See `docs/webhooks.md`. |
| `OUTBOUND_WEBHOOKS_*`        | see example file                              | Webhooks (out) | Per-user outbound delivery targets (X13): `OUTBOUND_WEBHOOKS_ENABLED`, `OUTBOUND_WEBHOOKS_MAX_TARGETS_PER_USER`, `OUTBOUND_WEBHOOKS_TIMEOUT_SECS`, `OUTBOUND_WEBHOOKS_MAX_RESPONSE_BYTES`, `OUTBOUND_WEBHOOKS_MAX_RETRIES`, `OUTBOUND_WEBHOOKS_RETRY_BACKOFF_MS`, `OUTBOUND_WEBHOOKS_ALLOWLIST` (comma-separated). Mirrors `[outbound_webhooks].*`. Empty allowlist = no delivery (fail-closed). See `docs/webhooks.md`. |
| `MONITORS_*`                 | see example file                              | Monitors       | polling-monitor knobs (plan 1797490828000, P1-4): `MONITORS_ENABLED`, `MONITORS_TICK_SECS`, `MONITORS_MIN_INTERVAL_SECS`, `MONITORS_MAX_PER_USER`, `MONITORS_MAX_DUE_PER_TICK`, `MONITORS_RUN_SLOTS`. Mirrors `[monitors].*`. See `docs/monitors.md`. |
| `SPECS_*`                    | see example file                              | Specs          | spec-first-loop knobs (plan 1797495944528, HL6): `SPECS_ENABLED`, `SPECS_MAX_BODY_BYTES`, `SPECS_MAX_SPECS_PER_USER`. Mirrors `[specs].*`. See `docs/specs.md`. |
| `LLM_ENABLED`                | `false`                                       | LLM proxy      | Master switch for the `internal` provider only. When `false` requests resolving to `internal` are rejected, but the `/v1/*` routes stay registered and per-user providers keep working. Use `CHAT_ENABLED` to disable the chat UI entirely. |
| `CHAT_ENABLED`               | `true`                                        | Chat UI        | Master switch for the Discussion-mode chat. When `false` the frontend hides the chat tab and shows the disabled notice. The chat is also greyed out whenever no LLM provider is available. Mirrors `[chat].enabled` in TOML. |
| `VOICE_*` (voice service)    | see example file                              | Voice service  | `VOICE_BIND_ADDR`, `VOICE_AUTH_*`, `VOICE_STT_*`, `VOICE_TTS_*`, `VOICE_SERVER_*` — consumed by `nagent-voice-service`, NOT by `nagent-server`. Migration mapping for the old server-side names: `WHISPER_MODEL_PATH` → `VOICE_STT_WHISPER_MODEL_PATH`, `STT_ENABLED` → `VOICE_STT_ENABLED`, `TTS_*` → `VOICE_TTS_*`, `MAX_AUDIO_FRAME_*`/`WS_MAX_*` → `VOICE_SERVER_LIMITS_*`, `STT_RATE_PER_MIN` → `VOICE_SERVER_RATE_LIMITS_STT_PER_MIN`. |
| `LLM_ENABLED`                | `false`                                       | LLM proxy      | Master switch for the `internal` provider only. When `false` requests resolving to `internal` are rejected, but the `/v1/*` routes stay registered and per-user providers keep working. Use `CHAT_ENABLED` to disable the chat UI entirely. |
| `CHAT_ENABLED`               | `true`                                        | Chat UI        | Master switch for the Discussion-mode chat. When `false` the frontend hides the chat tab and shows the disabled notice. The chat is also greyed out whenever no LLM provider is available. Mirrors `[chat].enabled` in TOML. |
| `LLM_PROVIDER`               | `ollama`                                      | LLM proxy      | Upstream provider family of the `internal` provider: `ollama` (default), `mistral`, `anthropic`, or `openai-compatible`. Strict parse — a typo is a boot error. Selects the `base_url` / `default_model` / `api_key` defaults and the request-body adaptation. Users can add their own providers at runtime via `POST /api/llm/providers` (see below). See `docs/llm-configuration.md` §Providers. |
| `LLM_VISIBLE_MODELS`         | `"all"`                                       | LLM proxy      | Display filter for the models the chat UI offers on the `internal` provider: `"all"` or a JSON array of model ids (`["mistral-large-latest"]`). Display only — hidden models stay callable via an explicit `internal/<model>` id. Mirrors `[llm].visible_models`. |
| `LLM_BASE_URL`               | per provider                                  | LLM proxy      | Base URL of the upstream, any provider (`http://localhost:11434` for ollama, `https://api.mistral.ai/v1` for mistral).                                                            |
| `LLM_MODEL`                  | per provider                                  | LLM proxy      | Default model for `/v1/chat/completions` when the client omits it (`llama3.1` for ollama, `mistral-small-latest` for mistral).                                                   |
| `LLM_UPSTREAM_API_KEY`       | _(unset)_                                     | LLM proxy      | Generic outbound bearer token forwarded as `Authorization: Bearer …`, any provider.                                                                                          |
| `MISTRAL_API_KEY`            | _(unset)_                                     | LLM proxy      | Mistral API key; required when `LLM_PROVIDER=mistral` (startup fails closed without it). Falls back to `LLM_UPSTREAM_API_KEY`.                                                |
| `ANTHROPIC_API_KEY`          | _(unset)_                                     | LLM proxy      | Anthropic API key; required when `LLM_PROVIDER=anthropic` (startup fails closed without it). Falls back to `LLM_UPSTREAM_API_KEY`. The proxy translates the OpenAI wire protocol to `/v1/messages`. |
| `LLM_MAX_TOKENS`             | _(unset)_                                     | LLM proxy      | Generic per-response generation cap (tokens) forwarded as top-level `max_tokens` on non-Ollama providers. `ollama_num_predict` is honoured as `max_tokens` when this is unset. |
| `LLM_SUBTASK_MODEL`          | _(unset)_                                     | LLM proxy      | Default model for `task_spawn` subtasks when neither the tool argument nor the user's Settings preference picks one (`provider/model` full id, or bare id = internal provider). |
| `LLM_SUBTASK_MODELS_ALLOWLIST` | _(unset)_                                   | LLM proxy      | Comma-separated glob rail on the models a subtask may run on (matched against the `provider/model` full id); gates the tool argument and the user preference, not the operator default. |
| `OLLAMA_BASE_URL`            | `http://localhost:11434`                      | LLM proxy      | Legacy alias for `LLM_BASE_URL`, honoured only when `provider = "ollama"` (the default).                       |
| `OLLAMA_MODEL`               | `llama3.1`                                    | LLM proxy      | Legacy alias for `LLM_MODEL`, honoured only when `provider = "ollama"`.                                        |
| `OLLAMA_API_KEY`             | _(unset)_                                     | LLM proxy      | Legacy alias for the outbound bearer, honoured only when `provider = "ollama"`.                                |
| `LLM_REQUEST_TIMEOUT_SECS`   | `120`                                         | LLM proxy      | Per-chunk idle timeout on the upstream stream.                                                                |
| `LLM_CORS_ALLOW_ORIGINS`     | _(empty)_                                     | LLM proxy      | Comma-separated list of origins allowed to call `/v1/*` cross-origin. Empty = same-origin only (preflight blocked for others). |
| `LLM_SYSTEM_PROMPT`          | _(unset)_                                     | LLM proxy      | Optional default system prompt prepended to every `/v1/chat/completions` request as `messages[0]`. The browser's "Additional instructions" textarea is appended after it. Empty / whitespace-only values are treated as unset (no injection). Sent on every round of the tool loop — very long custom prompts may exhaust the model's context window. |
| `LLM_ALLOW_USER_LOCATION`    | `true`                                        | LLM proxy      | Defence-in-depth kill-switch for the browser-injected geolocation block. When `false`, the server strips any `{role:"system"}` message whose content starts with `User's approximate location:` before forwarding to the upstream model, regardless of what the browser sends. The browser still requires explicit user consent for the geolocation prompt; this flag is for operators handling sensitive deployments. |
| `LLM_ALLOW_USER_TIMEZONE`    | `true`                                        | LLM proxy      | Defence-in-depth kill-switch for the browser-injected timezone block. When `false`, the server strips any `{role:"system"}` message whose content starts with `The user's local timezone is` before forwarding to the upstream model. Independent of `LLM_ALLOW_USER_LOCATION` — an operator may forbid one without touching the other. The browser still requires explicit consent in the Advanced drawer. |
| `LLM_ALLOW_USER_REPLY_LANGUAGE` | `true`                                     | LLM proxy      | Defence-in-depth kill-switch for the server-injected reply-language block. When `false`, the server strips any `{role:"system"}` message whose content starts with `The user's preferred reply language is` before forwarding to the upstream model. The block is emitted only when the authenticated user has set a non-default reply language on the Advanced drawer picker. Independent of the two flags above. |
| `LLM_ALLOW_USER_MEMORY`       | `true`                                        | LLM proxy      | Defence-in-depth kill-switch for the per-user long-term memory subsystem. When `false`, the server strips any `{role:"system"}` message whose content starts with `The user's long-term memories include:` before forwarding to the upstream model. The block is emitted only when the authenticated user has set `memory_enabled = true` on the preferences row. Independent of the three flags above — see `docs/integrations/memory.md`. |
| `LLM_ALLOW_USER_SHORTCUT_LANGUAGE` | `true`                                   | LLM proxy      | Defence-in-depth kill-switch for the server-injected Shortcut story-language block. When `false`, the server strips any `{role:"system"}` message whose content starts with `The user's Shortcut story-writing language is` before forwarding to the upstream model. The block is emitted only when the authenticated user has saved a non-`auto` `language` field on the `shortcut` integration (Settings → Integrations → Shortcut) — it tells the LLM to write `shortcut_create_story`'s `name`/`description` in that language even when the chat is in another language. Independent of the four flags above; TOML key `[llm].allow_user_shortcut_language`. See `docs/integrations/shortcut.md`. |
| `MEMORY_TOP_K`                | `10`                                          | Long-term memory | Maximum number of decrypted memory rows injected at the start of every chat turn. Clamped `[1, 64]`. TOML key `[memory].recalled_top_k`. |
| `AGENTS_ENABLED`             | `true`                                        | Chat agents    | Master switch for server-side chat agents. With the `tool-search-agent` feature on, the LLM-facing `tools=[]` is now a dynamic surface — the proxy always ships `search_tools` plus a per-round BM25 pre-selection plus the per-session discovered-tools set, so adding an agent no longer grows the payload on every round. When `false` the registry is empty and the proxy sends no `tools` field. |
| `LLM_MAX_TOOL_ROUNDS`        | `4`                                           | LLM proxy      | Maximum tool-call rounds per user turn before the proxy aborts.                                                 |
| `LLM_MAX_AUTO_CONTINUES`      | `1`                                           | LLM proxy      | Max number of auto-continue rounds when the upstream reasoning model hits `finish_reason: "length"` mid-reasoning (qwen3.5 with reasoning on, DeepSeek-R1). Set to `0` to disable. |
| `LLM_MAX_RETRIES`             | `2`                                           | LLM proxy (AR2) | Maximum retry attempts at round open on retryable upstream errors (5xx, 429, connection-level failures) before any token is streamed. Exponential backoff from `LLM_RETRY_BACKOFF_MS`. Mid-stream failures still fail the round. Clamped to `0..=5`. Mirrors `[llm].max_retries`. |
| `LLM_RETRY_BACKOFF_MS`        | `500`                                         | LLM proxy (AR2) | Base backoff between round-open retries in milliseconds; doubles each attempt (500, 1000, 2000, …). Clamped to `100..=10000`. Mirrors `[llm].retry_backoff_ms`. |
| `LLM_TOOL_DEBUG_LOG_PATH`     | _(unset)_                                     | LLM proxy      | When set, appends one JSON event per line (JSONL, mode `0600`) recording every tool-loop event — per-round `tools=[]`, `search_tools` queries/hits, dispatches, results, guard trips — to this path. Credential-looking keys are redacted, strings truncated to `LLM_TOOL_DEBUG_MAX_FIELD_BYTES`. Sensitive: may contain user message content. TOML key `[llm].tool_debug_log_path`. See `docs/architecture/tool-loading.md` §10. |
| `LLM_TOOL_DEBUG_MAX_FIELD_BYTES` | `4096`                                    | LLM proxy      | Per-string truncation cap (bytes) applied to logged arguments/payloads/message text. Clamped `256..=1048576`. TOML key `[llm].tool_debug_max_field_bytes`. |
| `WEB_FETCH_ALLOW_PUBLIC`     | `false`                                       | `web_fetch`    | When `true`, the agent may reach public IP ranges (SSRF defence still blocks loopback/RFC1918).               |
| `WEB_FETCH_ALLOWLIST`        | _(empty)_                                     | `web_fetch`    | Comma-separated hostname allow-list (suffix match; `*.foo` wildcards). Takes precedence over `WEB_FETCH_ALLOW_PUBLIC`. |
| `WEB_FETCH_MAX_BYTES`        | `2097152`                                     | `web_fetch`    | Maximum response size the agent will read (server cap). The LLM-callable `max_bytes` parameter starts the first fetch; if the page is larger the agent transparently doubles the budget and retries until the page fits or this cap is hit. |
| `WEB_FETCH_TIMEOUT_MS`       | `30000`                                       | `web_fetch`    | Per-request timeout in milliseconds.                                                                          |
| `WEB_FETCH_USER_AGENT`       | `Mozilla/5.0 (X11; Linux x86_64) … Chrome/139.0.0.0 Safari/537.36` | `web_fetch` / `link_preview` | `User-Agent` sent on every fetch. Defaults to a Chrome-on-Linux string because many origins (Cloudflare-fronted docs, CDNs) answer `403` to non-browser clients. TOML key `[agents.web_fetch].user_agent`. |
| `WEATHER_API_KEY`            | _(required for `get_weather`)_                | `get_weather`  | WeatherAPI.com key. Register for a free key at <https://www.weatherapi.com/>. Without it the agent refuses to run with a clear error. |
| `WEATHER_TIMEOUT_MS`         | `8000`                                        | `get_weather`  | Per-request timeout in milliseconds.                                                                          |
| `WEATHER_BASE_URL`           | `https://api.weatherapi.com`                  | `get_weather`  | Override the upstream base URL — useful for tests against a loopback fixture.                                  |
| `UNIT_CONVERT_TIMEOUT_MS`    | `5000`                                        | `unit_convert` | Per-call timeout in milliseconds. The agent is local (no I/O); the knob exists for future-proofing and tests. |
| `WIKIPEDIA_TIMEOUT_MS`       | `5000`                                        | `wikipedia`    | Per-request timeout in milliseconds.                                                                          |
| `WIKIPEDIA_BASE_URL`         | `https://en.wikipedia.org/api/rest_v1`        | `wikipedia`    | Override the upstream base URL — useful for tests against a loopback fixture.                                  |
| `WIKIPEDIA_USER_AGENT`       | `nagent-wikipedia-agent/<version>`            | `wikipedia`    | Override the `User-Agent` header. Wikimedia rejects unidentified clients — keep this descriptive and add a contact URL. |
| `DICTIONARY_TIMEOUT_MS`      | `5000`                                        | `dictionary`   | Per-request timeout in milliseconds.                                                                          |
| `DICTIONARY_BASE_URL`        | `https://api.dictionaryapi.dev/api/v2`        | `dictionary`   | Override the upstream base URL — useful for tests against a loopback fixture.                                  |
| `X_OAUTH_ENABLED`            | `false`                                       | `x_timeline`   | Master switch for the X OAuth flow + the `x_timeline` agent. When `false`, neither the routes nor the agent are registered. |
| `X_OAUTH_CLIENT_ID`          | _(empty)_                                     | `x_timeline`   | X Developer app client id. Required for the OAuth flow to mount.                                                |
| `X_OAUTH_CLIENT_SECRET`      | _(empty)_                                     | `x_timeline`   | Optional `client_secret` (confidential-client mode). Leave empty for PKCE-only public clients.                |
| `X_OAUTH_REDIRECT_PATH`      | `/api/auth/login/x/callback`                 | `x_timeline`   | Path component of the OAuth callback URL; combined with `NAGENT_AUTH_PUBLIC_URL`.                              |
| `X_OAUTH_SCOPES`             | `tweet.read,users.read,follows.read`          | `x_timeline`   | Comma-separated OAuth scopes. The v1 surface is read-only.                                                     |
| `X_OAUTH_TIMEOUT_MS`         | `8000`                                        | `x_timeline`   | Per-request timeout in milliseconds for `/oauth2/token` + `/users/me` + timeline.                              |
| `X_TIMELINE_TIMEOUT_MS`      | `8000`                                        | `x_timeline`   | Per-request connect+read timeout in milliseconds for the timeline GET.                                         |
| `X_TIMELINE_MAX_POSTS`       | `20`                                          | `x_timeline`   | LLM-callable upper bound on returned posts.                                                                   |
| `X_TIMELINE_ALLOWLIST`       | `api.x.com,x.com`                             | `x_timeline`   | Hostname allow-list applied to the timeline URL.                                                               |
| `X_TIMELINE_CACHE_TTL_SECS`  | `60`                                          | `x_timeline`   | In-process cache TTL per `(user_id, mode)` pair. `0` disables.                                                 |
| `X_TIMELINE_BASE_URL`        | `https://api.x.com`                           | `x_timeline`   | Override the upstream base URL — useful for tests against a loopback fixture.                                  |
| `EMAIL_IMAP_ALLOWLIST`       | _(empty → fail-closed)_                       | `email_*_read` | Comma-separated hostname allow-list for **IMAP** servers (read side: list / get / search / mark-read). Empty = every read call is refused. Independent from the SMTP list. |
| `EMAIL_SMTP_ALLOWLIST`       | _(empty → fail-closed)_                       | `email_send`   | Comma-separated hostname allow-list for **SMTP** servers (write side: `email_send`). Empty = every send is refused. Independent from the IMAP list. |
| `EMAIL_TIMEOUT_MS`           | `15000`                                       | `email_*`      | Per-request connect+read timeout in milliseconds (shared by IMAP and SMTP).                                     |
| `EMAIL_MAX_MESSAGES`         | `100`                                         | `email_*`      | Hard cap on the number of summaries `email_list_inbox` / `email_search` return per call.                       |
| `EMAIL_MAX_BODY_BYTES`       | `2097152` (2 MiB)                             | `email_*`      | Cap on RFC 5322 body bytes the LLM ever sees via `email_get_message`.                                          |
| `EMAIL_MAX_ATTACHMENT_BYTES` | `0` (deny in v1)                              | `email_*`      | Cap on attachment bytes. v1 ships metadata-only envelopes; `0` means the agent refuses any attachment fetch.    |
| `EMAIL_RECIPIENT_ALLOWLIST`  | _(empty → user's own `from_address` only)_    | `email_send`   | Comma-separated outbound recipient allow-list. Empty = the user's own `from_address` only.                       |
| `EMAIL_DEFAULT_PROBE_HELO`   | `nagent.local`                                | `email_smtp`   | `EHLO` identity the SMTP probe uses.                                                                            |
| `EMAIL_ALLOW_CLEARTEXT_IMAP` | `false`                                       | `email_imap`   | Permit `tls_mode = "none"` for IMAP. Off by default (RFC 3501 §3.4).                                            |
| `EMAIL_ALLOW_CLEARTEXT_SMTP` | `false`                                       | `email_smtp`   | Permit `tls_mode = "none"` for SMTP. Off by default.                                                            |
| `EMAIL_STRICT_TLS`           | `true`                                        | `email_*`      | Refuse self-signed certificates regardless of the user-supplied form. `false` relaxes the check for tests against a loopback fixture. |
| `GITHUB_AGENT_TIMEOUT_MS`    | `10000`                                       | `github_*`     | Per-request connect+read timeout in milliseconds for every GitHub API call.                                    |
| `GITHUB_AGENT_MAX_ITEMS`     | `100`                                         | `github_*`     | Hard cap on the `limit` argument of every `github_*` list tool.                                                |
| `GITHUB_AGENT_MAX_BODY_BYTES`| `65536` (64 KiB)                              | `github_*`     | Cap on issue/PR/file bodies the LLM ever sees (truncated with a marker).                                       |
| `GITHUB_AGENT_CACHE_TTL_SECS`| `60`                                          | `github_*`     | In-process (L1) response cache TTL per `(user_id, account, tool, args)`. `0` disables.                           |
| `GITHUB_AGENT_CACHE_PERSIST_TTL_SECS` | `3600`                              | `github_*`     | Persistent (L2, `github_cache` table) cache TTL; ETag revalidation on L1 miss. `0` disables L2.                 |
| `GITHUB_AGENT_MAX_ACCOUNTS`  | `8`                                           | `github_*`     | Cap on the `github.accounts` extra-token blob (multi-account support).                                             |
| `GITHUB_AGENT_AGGREGATE_CONCURRENCY` | `4`                                  | `github_*`     | Max parallel accounts for `account: "all"`, and max parallel repos / PR CI enrichments in the PRs dashboard fan-out. |
| `GITHUB_AGENT_ALLOWLIST`     | `api.github.com`                              | `github_*`     | Comma-separated hostname allow-list for the GitHub API (probe + agents). Set with `GITHUB_AGENT_BASE_URL` for GHES. |
| `GITHUB_AGENT_BASE_URL`      | `https://api.github.com`                      | `github_*`     | Override the upstream base URL — useful for tests against a loopback fixture and for GHES (`…/api/v3`).        |
| `GITHUB_AGENT_MAX_PATCH_BYTES` | `8192` (8 KiB)                              | `github_get_pr_files`, `github_get_commit` | Per-file `patch` cap (truncated with a marker, `patch_truncated` flag).                          |
| `GITHUB_AGENT_MAX_DIFF_BYTES` | `262144` (256 KiB)                           | `github_get_pr_diff` | Cap on the whole PR diff text the LLM ever sees (`truncated` flag).                                            |
| `GITHUB_AGENT_MAX_TREE_ENTRIES` | `2000`                                     | `github_get_repo_tree` | Cap on the repo tree entries returned (`truncated` flag, also surfaces upstream truncation).                  |
| `GITHUB_AGENT_MAX_FILES_PAGES` | `3`                                         | `github_get_pr_files` | Max pages fetched per call (`more_pages_available` flag when the cap stops the walk).                        |
| `SHORTCUT_AGENT_TIMEOUT_MS`    | `10000`                                     | `shortcut_*`   | Per-request connect+read timeout in milliseconds for every Shortcut API call.                                  |
| `SHORTCUT_AGENT_MAX_ITEMS`     | `200`                                       | `shortcut_*`   | Hard cap on the `limit` argument of every `shortcut_*` list tool.                                              |
| `SHORTCUT_AGENT_MAX_BODY_BYTES`| `65536` (64 KiB)                            | `shortcut_*`   | Cap on story/epic descriptions and comment bodies the LLM ever sees (truncated with a marker).                  |
| `SHORTCUT_AGENT_CACHE_TTL_SECS`| `60`                                        | `shortcut_*`   | In-process response cache TTL per `(user_id, tool, args)`. `0` disables.                                       |
| `SHORTCUT_AGENT_ALLOWLIST`     | `api.app.shortcut.com`                      | `shortcut_*`   | Comma-separated hostname allow-list for the Shortcut API (probe + agents).                                     |
| `SHORTCUT_AGENT_BASE_URL`      | `https://api.app.shortcut.com/api/v3`       | `shortcut_*`   | Override the upstream base URL — useful for tests against a loopback fixture.                                   |
| `SHORTCUT_AGENT_BACKLOG_QUERY` | `is:story is:backlog !is:archived`          | `shortcut_list_backlog` | Default Shortcut search query run by `shortcut_list_backlog`.                                   |
| `SHORTCUT_OAUTH_ENABLED`       | `false`                                       | `shortcut_*`   | Master switch for the Shortcut OAuth flow ("Connect with Shortcut" button + `/api/auth/login/shortcut/*` routes). |
| `SHORTCUT_OAUTH_CLIENT_ID`     | _(empty)_                                     | `shortcut_*`   | Shortcut agent-app client id. Required for the OAuth flow to mount; also read by the chat agents for token refresh. |
| `SHORTCUT_OAUTH_CLIENT_SECRET` | _(empty)_                                     | `shortcut_*`   | Optional `client_secret` (confidential-client mode).                                              |
| `SHORTCUT_OAUTH_REDIRECT_PATH` | `/api/auth/login/shortcut/callback`           | `shortcut_*`   | Path component of the OAuth callback URL; combined with `NAGENT_AUTH_PUBLIC_URL`.                 |
| `SHORTCUT_OAUTH_SCOPES`        | _(empty)_                                     | `shortcut_*`   | Comma-separated OAuth scopes (empty by default — the agent-app flow grants workspace API access). |
| `SHORTCUT_OAUTH_AUTHORIZE_URL` | `https://app.shortcut.com/oauth/authorize`    | `shortcut_*`   | OAuth authorize endpoint (override for tests).                                                     |
| `SHORTCUT_OAUTH_TOKEN_URL`     | `https://app.shortcut.com/oauth/token`        | `shortcut_*`   | OAuth token endpoint (code exchange + refresh; read by the chat agents too).                      |
| `SHORTCUT_OAUTH_API_BASE_URL`  | `https://api.app.shortcut.com/api/v3`         | `shortcut_*`   | REST API base used to validate the fresh token at callback time.                                   |
| `SHORTCUT_OAUTH_TIMEOUT_MS`    | `8000`                                        | `shortcut_*`   | Per-request timeout in milliseconds for the token exchange + validation calls.                     |
| `LOCAL_FS_ALLOWED_ROOTS`     | _(empty → feature disabled)_                  | `local_*`      | Comma-separated absolute paths the `local_*` tools may access under. Empty disables the tools.        |
| `LOCAL_FS_MAX_FILE_BYTES`    | `262144` (256 KiB)                            | `local_read_file` | Cap on one file's returned content (bytes).                                                                 |
| `LOCAL_FS_MAX_TOTAL_BYTES`   | `2097152` (2 MiB)                             | `local_*`      | Cap on the total content bytes one call may return.                                                     |
| `LOCAL_FS_MAX_FILES`         | `500`                                         | `local_list_files` | Cap on the entries one listing returns (`truncated` flag when hit).                                   |
| `LOCAL_FS_FOLLOW_SYMLINKS`   | `false`                                       | `local_*`      | Follow symlinks whose target stays inside the allowed root. `false` refuses any symlinked path component. |
| `LOCAL_FS_MAX_WRITE_BYTES`   | `262144` (256 KiB)                            | `local_write_file`, `local_edit_file` | Cap on the content bytes one write call may write / one edit may rewrite. Only with the `local-write-agent` cargo feature. |
| `LOCAL_EXEC_ALLOWED_COMMANDS` | dev-loop profile (`cargo`, `rustc`, `go`, `make`, `git`, `rg`, `grep`, `tail`, `head`, `find`, `ls`, `cat`, `wc`, `diff`, `node`, `python3`, …) | `local_exec`   | Comma-separated bare program names the `local_exec` tool may run (no paths, no shell; `git` restricted to read-only verbs). Only with the `local-exec-agent` cargo feature. |
| `LOCAL_FS_SKIP_DIRS`         | _(empty)_                                    | `local_*` walkers | Comma-separated extra dir names/globs the recursive listings always skip, on top of the auto-detected project build dirs. |
| `LOCAL_FS_DETECT_PROJECT_DIRS` | `true`                                     | `local_*` walkers | Auto-skip project build dirs while walking (`Cargo.toml` → `target/`, `package.json` → `node_modules/`, slash-less `.gitignore` patterns). |
| `LOCAL_EXEC_OUTPUT_TAIL_BYTES` | `16384` (16 KiB)                          | `local_exec`   | Bytes kept from the END of each over-cap output stream (head+tail rendering with a truncation marker). |
| `LOCAL_EXEC_TIMEOUT_MS`      | `60000`                                       | `local_exec`   | Per-call timeout in milliseconds; the child process is killed on expiry. |
| `LOCAL_EXEC_MAX_OUTPUT_BYTES` | `65536` (64 KiB)                             | `local_exec`   | Cap on captured stdout bytes AND on stderr bytes per call (each capped separately; over-cap streams returned head+tail). |
| `MCP_SERVERS`                | _(empty)_                                     | `mcp_*`        | JSON array of operator-level MCP servers, e.g. `[{"name":"sandbox","url":"https://mcp.example.internal/","token_env":"MCP_SANDBOX_TOKEN","tool_allowlist":["run"],"host_allowlist":["mcp.example.internal"]}]`. Overridden by TOML `[agents.mcp].servers[]`. Only with the `mcp-agent` cargo feature. |
| `MCP_ALLOWLIST`              | _(empty)_                                     | `mcp_*`        | Comma-separated global **host** allowlist applied to every MCP URL (exact hosts, `*.suffix` wildcards, `*`; never IPs) on top of each operator server's own `host_allowlist`. A matching host skips the resolved-IP public check — e.g. `MCP_ALLOWLIST=mcp.shortcut.com` unblocks `https://mcp.shortcut.com/mcp`. Empty + `MCP_ALLOW_PUBLIC=false` = everything refused (fail-closed). |
| `MCP_ALLOW_PUBLIC`           | `false`                                       | `mcp_*`        | When `true`, MCP URLs may resolve to public IPs; when `false` only private/loopback-adjacent ranges per the egress policy. TOML `[agents.mcp].allow_public`. |
| `MCP_CONNECT_TIMEOUT_MS`     | `10000`                                       | `mcp_*`        | Per-request connect+handshake timeout for `initialize` / `tools/list` / `tools/call`. |
| `MCP_CALL_TIMEOUT_MS`        | `60000`                                       | `mcp_*`        | Per-call timeout for `tools/call` (remote sandbox `run` included). |
| `MCP_SCHEMA_CACHE_SECS`      | `300`                                         | `mcp_*`        | TTL of the cached `tools/list` schema per server (moka-backed); refreshed lazily, never a blocking call at boot. |
| `MCP_MAX_OUTPUT_BYTES`       | `65536` (64 KiB)                              | `mcp_*`        | Cap on the text returned by one `tools/call`. |
| `MCP_MAX_SCHEMA_BYTES`       | `262144` (256 KiB)                            | `mcp_*`        | Cap on the raw `tools/list` payload accepted from a remote server. |
| `MCP_MAX_SERVERS_PER_USER`   | `16`                                          | `/v1/mcp/servers` | Per-user cap on registered MCP servers. |
| `NAGENT_AUTH_ENABLED`        | `false`                                       | Auth           | Master switch. When `false`, the server keeps the single-user trust boundary (no `/api/me`, no `RequireAuth`, no login routes). |
| `NAGENT_AUTH_BACKENDS`       | _(empty)_                                     | Auth           | Comma-separated subset of `local`, `oidc`, `passkey`. Each enabled backend exposes its own login route.       |
| `NAGENT_AUTH_DB_BACKEND`     | _(empty)_                                     | Auth           | `"sqlite"` or `"postgres"`. Required when `auth.enabled = true`. The choice is runtime — both engines compile into the same binary. |
| `NAGENT_AUTH_DB_URL`         | _(empty)_                                     | Auth           | Connection URL — e.g. `sqlite://./data/auth.db?mode=rwc` or `postgres://user:pwd@host/nagent`. Required when `auth.enabled = true` unless the `PG_*` variables below are set. Wins over `PG_*` when both are set. |
| `PG_HOST`                    | _(empty)_                                     | Auth / postgres | Postgres host. When set (with `PG_USERNAME` + `PG_PASSWORD`) and no explicit `NAGENT_AUTH_DB_URL`, the server composes `postgres://user:pass@host:port/db` itself. Only used when `NAGENT_AUTH_DB_BACKEND=postgres`. In k8s, set in the ConfigMap (non-secret), not the Secret. |
| `PG_PORT`                    | `5432`                                        | Auth / postgres | Postgres TCP port used in the composed URL. Must be numeric. In k8s, ConfigMap. |
| `PG_DATABASE`                | `nagent`                                      | Auth / postgres | Database name used in the composed URL. In k8s, ConfigMap. |
| `PG_USERNAME`                | _(required with `PG_HOST`)_                   | Auth / postgres | Postgres user; percent-encoded into the URL userinfo. In k8s, `nagent-secrets` Secret. |
| `PG_PASSWORD`                | _(required with `PG_HOST`)_                   | Auth / postgres | Postgres password; percent-encoded into the URL userinfo (never logged). In k8s, `nagent-secrets` Secret. |
| `NAGENT_AUTH_DB_MAX_CONNECTIONS` | `16`                                      | Auth           | Maximum simultaneous DB connections. Clamped to ≥ 1.                                                          |
| `NAGENT_AUTH_PUBLIC_URL`     | _(empty)_                                     | Auth           | Public origin used for OIDC/Passkey callback URLs + cookie `Secure` flag. E.g. `https://nagent.example.com`.   |
| `NAGENT_AUTH_SESSION_TTL_DAYS` | `7`                                         | Auth           | Absolute session TTL (NIST SP 800-63B). Range `1..=90`. The session is created with `expires_at = now() + ttl` and is **never** extended by activity. |
| `NAGENT_AUTH_CSRF_HEADER`    | `x-csrf-token`                               | Auth           | CSRF token header name. State-changing requests (POST/PUT/PATCH/DELETE) must echo the per-session token.     |
| `NAGENT_AUTH_PASSWORD_ALLOW_REGISTRATION` | `true`                          | Auth / local   | When `true`, any logged-in user can POST to `/api/auth/password/register` to create a new local account.       |
| `NAGENT_AUTH_PASSWORD_ARGON2_MEMORY_KIB` | `19456`                          | Auth / local   | Argon2id memory cost in KiB. Clamped to ≥ 19456 (OWASP 2025 minimum) so a careless operator cannot weaken the hash. |
| `NAGENT_AUTH_PASSWORD_ARGON2_ITERATIONS` | `2`                             | Auth / local   | Argon2id time cost. Clamped to ≥ 1.                                                                          |
| `NAGENT_AUTH_PASSWORD_ARGON2_PARALLELISM` | `1`                            | Auth / local   | Argon2id parallelism (lanes). Clamped to ≥ 1.                                                                |
| `NAGENT_AUTH_PASSWORD_MIN_LENGTH` | `8`                                     | Auth / local   | Minimum password length accepted by `/api/auth/password/register`.                                            |
| `NAGENT_AUTH_OIDC_AUTO_PROVISION` | `true`                                  | Auth / OIDC    | When `true`, an OIDC user logging in for the first time has a `users` row created automatically.               |
| `NAGENT_AUTH_OIDC_ISSUER`     | _(empty)_                                     | Auth / OIDC    | OIDC issuer URL (e.g. `https://keycloak.example.com/realms/nagent`). Required when `oidc` is in `backends`.   |
| `NAGENT_AUTH_OIDC_CLIENT_ID` | _(empty)_                                     | Auth / OIDC    | OIDC client id registered with the IdP.                                                                       |
| `NAGENT_AUTH_OIDC_CLIENT_SECRET` | _(empty)_                                 | Auth / OIDC    | OIDC client secret. Prefer env-var injection over TOML to avoid leaking the secret in version control.       |
| `NAGENT_AUTH_OIDC_SCOPES`    | `openid,email,profile`                       | Auth / OIDC    | Comma-separated OIDC scopes.                                                                                 |
| `NAGENT_AUTH_OIDC_REQUIRED_GROUPS` | _(empty)_                              | Auth / OIDC    | Comma-separated IdP group allow-list; empty = no restriction.                                                 |
| `NAGENT_AUTH_OIDC_ROLE_CLAIM` | `groups`                                    | Auth / OIDC    | IdP claim name to map onto the local `roles` list. Reserved for a future RBAC layer; ignored at the HTTP layer today. |
| `NAGENT_AUTH_PASSKEY_SELF_REGISTRATION` | `true`                             | Auth / passkey | When `true`, any logged-in user can enrol a new passkey without an admin.                                      |
| `NAGENT_AUTH_PASSKEY_RP_ID`  | _(empty)_                                     | Auth / passkey | WebAuthn relying party id (no scheme, no port — e.g. `nagent.example.com`). MUST match the browser's effective domain. |
| `NAGENT_AUTH_PASSKEY_RP_NAME` | `nagent`                                    | Auth / passkey | Human-readable RP name shown by the authenticator.                                                              |
| `NAGENT_AUTH_PASSKEY_ORIGINS` | _(empty)_                                   | Auth / passkey | Comma-separated allowed origins — each entry MUST include scheme + port (e.g. `https://nagent.example.com`). |
| `RUST_LOG`                   | `info,nagent_server=debug,stt_core=debug` (local); `info,nagent_server=info,stt_core=info` (Docker) | Logging | Standard `tracing-subscriber` `EnvFilter` directive. |

Per-source-IP rate limiting applies at both layers: HTTP for the LLM proxy
(`/v1/chat/completions`, `/v1/models`) and at the WebSocket upgrade +
per-frame level for the STT pipeline. Loopback IPs always bypass.

### TOML configuration file

Pass `--config <path>` on the command line to load a TOML file. The
file provides per-deployment defaults; environment variables
(including values from `.env`) always override it. Unknown fields are
rejected at load time (`deny_unknown_fields`) so a typo never silently
reverts to a default.

When `--config` is **omitted**, the server still tries to load two
default files and merges them — the later one wins, missing files are
silently skipped, and env vars still trump both:

1. `/etc/nagent/config.toml` (system-wide defaults — FHS convention).
2. `$XDG_CONFIG_HOME/nagent/config.toml` (or
   `~/.config/nagent/config.toml` when `XDG_CONFIG_HOME` is unset/empty,
   per the XDG Base Directory spec). This is the per-user override.

A commented-out starter file lives at
[`docs/examples/config.toml.example`](docs/examples/config.toml.example). Copy it,
edit the values you want, and point the binary at it:

```
nagent-server --config /etc/nagent/config.toml
```

Server knobs live under `[server]`; the two grouped sub-tables are
`[server.limits]` for HTTP transport guardrails and
`[server.rate_limits]` for the per-source-IP LLM bucket. All voice
knobs (WS frame limits, WS concurrency, STT bucket, `[stt]`, `[tts]`)
live only in the voice service's own `voice.toml` — they no longer exist
on `nagent-server` at all (unknown TOML keys are rejected at boot):

| TOML key                          | Equivalent env var          | Notes                                          |
| --------------------------------- | --------------------------- | ---------------------------------------------- |
| `[server].bind_addr`              | `BIND_ADDR`                 |                                                |
| `[server.limits].request_timeout_ms`, `[server.limits].body_limit_bytes` | `REQUEST_TIMEOUT_MS`, `BODY_LIMIT_BYTES` | HTTP transport guardrails (S-1) on this server. |
| `[server.allowed_origins].*`      | `NAGENT_ALLOWED_ORIGINS`    | `Origin` / `Host` allow-list (plan S-2). Empty = derived from `bind_addr` (wildcard binds also derive the loopback names with `http`). |
| `[server.rate_limits].llm_per_min` | `LLM_RATE_PER_MIN`          | Per-IP LLM bucket on this server. |
| `[egress].*`                   | `EGRESS_CIRCUIT_BREAKER_*`  | Per-host outbound circuit breaker (AR1): `circuit_breaker_enabled`, `circuit_breaker_failure_threshold`, `circuit_breaker_cooldown_secs`. See "Environment variables" above. |
| `[server.rate_limits].webhooks_per_min` | `WEBHOOKS_RATE_PER_MIN` | Per-IP bucket for `POST /api/webhooks/:source`. |
| `[webhooks].*`                | `WEBHOOKS_*`                | Inbound webhook receiver + drain (plan 1796658886857 Axis 3 §3.4; drain plan 1797490828000 P1-4). See `docs/webhooks.md`. |
| `[outbound_webhooks].*`       | `OUTBOUND_WEBHOOKS_*`       | Per-user outbound delivery targets (X13): run events fanned out to operator-allowlisted URLs. Empty `allowlist` = no delivery (fail-closed). See `docs/webhooks.md`. |
| `[monitors].*`                | `MONITORS_*`                | Polling monitors over tasks (plan 1797490828000, P1-4). See `docs/monitors.md`. |
| `[specs].*`                   | `SPECS_*`                   | Spec-first loop: spec → plan → tasks with human gates (plan 1797495944528, HL6). See `docs/specs.md`. |
| `[server.trusted_proxies].*`      | `NAGENT_TRUSTED_PROXIES*`   | Reverse-proxy CIDR list (see "Trusted proxies" below). |
| `[llm].*`                         | `LLM_*`, `OLLAMA_*`         | OpenAI-compatible proxy.                       |
| `[voice.external].*`              | `VOICE_EXTERNAL_*`          | **REQUIRED** — where the external voice service lives and the HMAC secret that signs the browser JWTs (plan 1791998742957). Boot fails without it. See `docs/examples/config.toml.example`. |
| `[auth].*`                        | `NAGENT_AUTH_*`             | Multi-user authentication (see "Authentication" below). `[auth.db]` selects sqlite vs postgres at runtime. |
| `[auth.credentials].key`          | _(none)_                    | AES-256-GCM encryption key for the per-user credentials vault, in plaintext inside the TOML file (64 hex chars / 32 bytes). REQUIRED when `auth.enabled = true` AND at least one agent is registered; the server refuses to boot otherwise. See "Per-user credentials" below for the key-generation recipe and the secret-handling caveat. |

The `[agents]` section is a general block for chat-agent settings: it
carries the master switch (`enabled`) plus one sub-table per tool,
keyed by the agent's name. The tool-loop knobs
(`llm_max_tool_rounds`, `llm_max_auto_continues`) live on the
`[llm]` section because they gate the proxy's tool loop, not the
agent registry.

```toml
[server]
bind_addr = "0.0.0.0:8080"

[voice.external]                 # REQUIRED (plan 1791998742957)
url = "http://127.0.0.1:8081"
shared_secret = "…64 hex chars from `openssl rand -hex 32`…"

[server.limits]
request_timeout_ms = 30_000
body_limit_bytes = 2_097_152

[server.rate_limits]
llm_per_min = 30
webhooks_per_min = 60

[server.trusted_proxies]
cidr = "10.0.0.0/8,192.168.0.0/16"
loopback_bypass = true

[llm]
llm_max_tool_rounds = 4
llm_max_auto_continues = 1

[agents]
enabled = true

[agents.web_fetch]
allow_public = false
allowlist = ["*.wikipedia.org", "example.com"]
max_bytes = 2_097_152
timeout_ms = 30_000

[agents.get_weather]
api_key = "your-weatherapi-key"
timeout_ms = 8_000
base_url = "https://api.weatherapi.com"
```

The voice service's own config (`voice.toml`, see
[`docs/examples/voice-service.toml.example`](docs/examples/voice-service.toml.example))
carries the model paths and engine knobs:

```toml
bind_addr = "0.0.0.0:8081"

[auth]
shared_secret = "…SAME value as [voice.external].shared_secret…"
allowed_origins = ["http://localhost:8080"]

[stt]
enabled = true
backend = "whisper"                  # "whisper" (default) | "mock"
whisper_model_path = "/models/ggml-base.bin"

[tts]
enabled = false
model_dir = "/models/piper"
```

Unknown sub-tables under `[agents]` (e.g. `[agents.web_fetxh]`) are
rejected at load time. The five daily tools take small overrides
(`unit_convert`, `wikipedia`, `dictionary`); `get_datetime`,
`get_stock_quote`, and `calculate` need no configuration today.

### Trusted proxies (security plan #5)

When the server sits behind a reverse proxy (Traefik, Caddy,
an AWS ALB, a Cloudflare tunnel, …) every TCP connection peers
from the proxy's IP — putting every client in the same
`[server.rate_limits]` bucket. Configure
`[server.trusted_proxies].cidr` (or `NAGENT_TRUSTED_PROXIES`) with
the proxy's IP range so the rate-limit resolver honours
`X-Forwarded-For` for those peers, while leaving the header
ignored (and unspoofable) for direct connections:

```toml
[server.trusted_proxies]
# Comma-separated CIDR list. Examples:
#   k8s pod CIDR:        cidr = "10.0.0.0/8"
#   Docker bridge:        cidr = "172.16.0.0/12"
#   local sidecar:        cidr = "127.0.0.1/32"
#   multiple ranges:      cidr = "10.0.0.0/8,192.168.0.0/16"
cidr = "10.0.0.0/8,192.168.0.0/16"
# Loopback IPs bypass the rate-limit bucket by default so local
# dev / tests do not need to fight the limiter. Set to `false`
# in production to remove the carve-out.
loopback_bypass = true
```

Boot emits a `WARN` when the bind address is non-loopback and
`trusted_proxies.cidr` is empty — that combination is almost
always a misconfiguration behind a reverse proxy.

### Origin / Host allow-list (security plan S-2)

Browsers do not apply CORS to WebSocket upgrades, so a public
deployment of `nagent-server` is wide-open to cross-site WebSocket
hijacking (CSWSH) and DNS-rebinding when the bind address is
reachable. With `auth.enabled = false` (the default) the
[`RequireAuth`] middleware is not installed — any web page the user
visits can open `ws://localhost:8080/ws` and start streaming audio
through the inference pipeline.

The server validates `Origin` on every state-changing route
(`POST` / `PUT` / `PATCH` / `DELETE`) and on the WebSocket upgrade,
and validates `Host` against an allow-list derived from
`[server].bind_addr` plus any operator-supplied entries. Cross-
origin POSTs return `403 Forbidden`; cross-site WS upgrades are
rejected at the HTTP layer (no WS handshake is started). A request
with a forged `Host` (DNS rebinding attempt) is rejected with
`421 Misdirected Request`.

The default allow-list (no operator override) is derived from
`[server].bind_addr` (loopback names plus the bind host) so the
historical dev workflow keeps working on a single-user loopback
deployment. A wildcard bind (`0.0.0.0` / `::` — the `BIND_ADDR`
default) also covers loopback, so the derivation adds `127.0.0.1`,
`[::1]` and `localhost` with the `http` scheme; a browser on
`http://127.0.0.1:8080` is accepted, not answered with `421`.
Operators exposing the server on a non-loopback
address MUST populate the allow-list with the publicly-
reachable scheme + host:

```toml
[server.allowed_origins]
# Empty by default — derived from `bind_addr` so a single-user
# loopback (or wildcard `0.0.0.0`) bind keeps working, loopback
# names included. Required when the bind address is a specific
# non-loopback address, otherwise every state-changing request fails.
origins = ["https://nagent.example.com"]
```

The matching env var is `NAGENT_ALLOWED_ORIGINS` (comma-
separated). Env wins over the TOML file when both are set.

[`RequireAuth`]: #routing-contract

## Authentication

The server ships a multi-user identity subsystem. When the runtime
config sets `auth.enabled = false` (the default), the server
keeps the single-user trust boundary: no login routes, no
`/api/me`, no `RequireAuth` layer. Operators opt in by setting
`[auth].enabled = true` (or `NAGENT_AUTH_ENABLED=true`) and
configuring at least one backend in `[auth].backends`.

### Routing contract

When `auth.enabled = true`, the `RequireAuth` middleware is
installed on every functional endpoint. The set of routes that
stay reachable without a session cookie is intentionally small,
so the browser can fetch the login page and submit credentials,
and ops tooling keeps working:

| Route                                                | Why it is public                                  |
| ---------------------------------------------------- | ------------------------------------------------- |
| `GET /`                                              | Serves the login page (index.html).               |
| `GET /static/*`                                      | Frontend assets; embedded into the binary in release builds, served from `src/static/` on disk in debug builds (reload picks up front-only edits). |
| `GET /healthz`                                       | Health probe for orchestrators / load balancers.  |
| `GET /api/version`                                   | Version probe used by the frontend update banner. |
| `POST /api/auth/login/password`                      | Password login.                                   |
| `POST /api/auth/login/passkey/start` / `/finish`     | Passkey login ceremony.                           |
| `GET /api/auth/login/oidc/start` / `/callback`       | OIDC redirect + callback.                         |
| `POST /api/auth/password/register`                   | First-time account creation.                      |

Everything else — the STT WebSocket upgrade (`/ws`),
`/v1/chat/completions`, `/v1/models`, `/v1/agents*`,
`/v1/mcp/servers*` (per-user MCP server registry: `GET/POST /v1/mcp/servers`,
`PUT/DELETE /v1/mcp/servers/:name`, `POST /v1/mcp/servers/:name/probe`;
new servers are enabled by default — `PUT` with `enabled: false`
unregisters their `mcp_<name>_<tool>` agents)
plus the OAuth connect flow `GET /api/auth/mcp/:name/start`,
`GET /api/auth/mcp/callback` (RFC 9728 + RFC 7591 DCR + PKCE, see
`docs/integrations/mcp.md`),
`/v1/audio/*`, `/api/me`, `/api/integrations*`, `POST /api/auth/logout`,
the passkey register start/finish routes — requires a valid session
cookie (or `Authorization: Bearer <session-id>`). Anonymous
requests get `401 authentication required` with a
`WWW-Authenticate: Cookie realm="nagent"` header.

### Backends

Three independent backends can coexist on the same server. Each one
exposes its own login route; the operator enables a subset via
`[auth].backends`:

| Backend   | Login route(s)                                      | Storage                  | Notes |
| --------- | --------------------------------------------------- | ------------------------ | ----- |
| `local`   | `POST /api/auth/login/password`                     | argon2id in `users.password_hash` | Argon2id with OWASP 2025 default parameters (m = 19 MiB, t = 2, p = 1). Passwords are never logged, never echoed back to the client. |
| `oidc`    | `GET /api/auth/login/oidc/start` + `/callback`       | none (IdP is the source of truth) | Authorization-code + PKCE flow (S256). The in-flight PKCE verifier / nonce / CSRF token live in a short-lived in-memory store keyed by the `state` parameter (10-minute TTL, single-use — a callback cannot be replayed). ID tokens are verified against the IdP's JWKS (`iss` / `aud` / `exp` / `nonce` + signature). Auto-provisioning is on by default — first login creates a `users` row keyed on the IdP's email claim, labelled `oidc:<issuer>`. Set `auth.oidc.auto_provision = false` to reject unknown emails with `403`. |
| `passkey` | `POST /api/auth/login/passkey/{start,finish}`       | WebAuthn credentials in `passkeys` | Discoverable credentials (no `userHandle` round-trip). `webauthn-rs` 0.6.2 with `conditional-ui` + `resident-key-support` features. The registration ceremony is gated by `RequireAuth` and `auth.passkey.self_registration` (default `true`). |

The OIDC backend is fully functional: discovery (`<issuer>/.well-known/openid-configuration` + its JWKS) runs once at boot, so Dex, Keycloak, Authentik, Zitadel and any OIDC-compliant IdP work without IdP-specific code. When discovery fails (issuer unreachable at boot), the server still starts and the OIDC routes stay unmounted — the other backends are unaffected. `auth.oidc.required_groups` enforces a group allow-list read from the `auth.oidc.role_claim` claim (default `groups`; accepts a JSON array or a space-separated string): a user holding none of the required groups is refused with `403` and no session is minted.

The backends share one DB-backed session table (`sessions`) and one
user table (`users`). A user created via the local backend can log
in with a passkey later (and vice versa) — the `provider` column on
`users` is a label, not a unique constraint.

### Storage engine

`auth.db.backend` chooses the storage engine **at runtime** — the
same binary compiles both, the operator picks at boot. The
`sqlx::migrate!` macro embeds the per-engine migration directories
(`crates/nagent-db/src/migrations/sqlite/` and `…/postgres/`) and
applies them on first start (idempotent; sqlx tracks applied versions
in its own `_sqlx_migrations` table). The migration set is squashed
periodically (plan 1797500000001 C1): `0001_baseline` carries the
full schema as of the squash point, followed by the incremental
migrations (`0002`+). Databases migrated with the pre-squash fileset
are reconciled by the compatibility shim in
`crates/nagent-db/src/migrate.rs` before the migrator runs.

| Backend    | Connection URL example                                            | Notes |
| ---------- | ----------------------------------------------------------------- | ----- |
| `sqlite`   | `sqlite://./data/auth.db?mode=rwc`                                | Single binary, no external service. The connection enables `WAL` journal mode + `foreign_keys = ON` + a 5 s busy timeout. The data directory (`./data/`) is auto-created on boot. |
| `postgres` | `postgres://nagent:pwd@db.internal/nagent`                        | Standard Postgres 14+. The schema uses native `UUID` / `BOOLEAN` / `TIMESTAMPTZ` column types; sqlite keeps `TEXT` UUIDs, `INTEGER` 0/1 flags and RFC 3339 `TEXT` timestamps. Each engine has its own migration directory under `crates/nagent-db/src/migrations/` and its own repository module, so the two schemas evolve independently. |

`PRAGMA foreign_keys = ON` is set on every sqlite connection so the
`ON DELETE CASCADE` clauses on `passkeys` / `sessions` actually
fire (sqlite ships with FK enforcement off by default).

### Cookie + CSRF model

Authenticated browser clients carry a `nagent_session` cookie
holding the session id (a UUID v4). API clients can pass the same id
via `Authorization: Bearer <session-id>`. State-changing browser
requests (POST / PUT / PATCH / DELETE) must also send a per-session
CSRF token via the `x-csrf-token` header (configurable via
`auth.csrf_header`); bearer requests skip the CSRF check because
they cannot be tricked into cross-site submissions. CSRF tokens are
32 random bytes hex-encoded, generated server-side at session
creation, and never leave the server otherwise.

The cookie `Secure` flag is **auto-disabled on `http://localhost`**
(`127.0.0.1` too) so a local dev setup does not silently drop
cookies. For every other URL the `Secure` flag mirrors the scheme
(an `https://` public URL gets `Secure = true`; `http://`
anywhere gets `Secure = false`).

Sessions are **absolute** (NIST SP 800-63B pattern): `expires_at` is
set to `now() + auth.session_ttl_days` at login and is never
extended by activity. The default TTL is 7 days, clamped to the
documented range `1..=90`. The `last_seen_at` column is debug-only
and does not feed back into the expiry calculation.

### Login rate-limit

The local backend counts login attempts per `(email, ip)` pair with
a 5-attempts / 15-min budget (progressive, in-process via `DashMap`).
Loopback IPs bypass. On exhaustion the server returns `429 Too Many
Requests` with a `Retry-After` header.

### Bootstrap

On server boot, when `auth.enabled = true`:

1. The server connects to the auth DB and runs the migrations
   (idempotent — sqlx tracks applied versions in its
   `_sqlx_migrations` table).
2. **SQLite only**: if the `users` table has zero rows, the server
   auto-bootstraps the first local admin with a random 24-char
   password, hashes it with argon2id, and logs the credentials to
   stderr at `WARN` level (along with a one-time "save this now"
   reminder). Postgres deployments never auto-create — admins
   must be created via the CLI to avoid silent privilege grants on
   a shared cluster.

To create additional admins after the bootstrap, run the CLI:

```bash
# The CLI opens the pool, runs the migration, and inserts the row
# — the server does NOT need to be running. It refuses (without
# --force) when data/server.pid points at a live process.
nagent-server auth create-admin \
  --email admin@example.com \
  --from-stdin           # password read from stdin to avoid argv / shell history
```

The CLI returns the new `user_id` on stdout and exits 0. Two
additional CLI subcommands round out the operator surface:

```bash
nagent-server auth list-users [--provider local|oidc|passkey]   # tab-separated
nagent-server auth delete-user --email <email> [--yes]          # refuses to remove the last local user when auth is enabled
```

The CLI reads the same `[auth.db]` configuration + env vars the
server uses, so there is no second source of truth. Boot the server
once to apply the schema; the CLI can run before or after.
note lives in `crates/nagent-server/src/auth/oidc.rs`.

### Per-user credentials (framework)

The server ships a **per-user credentials vault** so chat agents can
read hostnames, logins, and tokens the user has configured for
third-party integrations (IMAP/SMTP, CalDAV, Home Assistant, GitHub,
…) without leaking those secrets to the LLM prompt or to logs. This
section documents the framework only; concrete services land in
follow-up PRs.

#### Threat model

- Plaintext credentials are encrypted at rest with **AES-256-GCM**.
  The encryption key (64 hex chars / 32 raw bytes) is held in
  plaintext inside `[auth.credentials].key` in the server's TOML
  config. Operators who want to keep the secret out of disk should
  mount the TOML file from an encrypted volume (k8s `Secret` via
  `subPath`, Vault Agent, …) — the configuration shape itself does
  not force plaintext storage on disk, only on the source-of-truth
  file.
- Each agent call constructs a fresh `UserContext` that owns one
  in-memory `SecretCache`. The cache zeroises on drop, so
  plaintexts only live for the duration of one LLM tool round. There
  is no long-lived plaintext cache anywhere in the process.
- Every successful credential read writes one `auth_events` row
  (`kind = "credential_access"`, `target_service = <service-id>`).
  Missing rows write `"credential_missing"`; AES-GCM authentication
  failures write `"credential_decrypt_failed"`. Secret values are
  never stored in `auth_events`.
- Sessions are **per-user**: the credential owner is always the
  resolved `AuthUser`. There is no `?as=…` parameter and no admin
  override.

#### Boot wiring

The server refuses to boot when **`auth.enabled = true` AND at
least one agent is registered AND `[auth.credentials].key` is unset
or malformed**. Generate a 32-byte key once at install time and
paste it under `[auth.credentials].key` in the TOML config:

```bash
# 64 hex chars = 32 bytes. Paste the output under
# [auth.credentials].key in the TOML file. Rotating means:
# generate a new key, then re-encrypt every row in
# `user_credentials` (rotation is NOT supported in v1 — see
# "Risks" below).
openssl rand -hex 32
```

The matching TOML block:

```toml
[auth.credentials]
# 64 hex chars = 32 raw bytes (AES-256-GCM). Treat this file as
# a secret — encrypted volume, restricted ACLs, never VCS.
key = "<paste the 64-char hex string here>"
```

When `auth.enabled = false` OR every agent is disabled, the field
is silently ignored and the framework stays dormant (the
pre-credentials single-user trust boundary is preserved).

#### HTTP surface

All routes are mounted under the existing `RequireAuth` middleware
— there is no anonymous access. The credential owner is always the
session user.

| Method   | Path                                       | Description                                                                                       |
| -------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------- |
| `GET`    | `/api/integrations`                        | List every registered service with `configured: bool` per service for the caller.                 |
| `GET`    | `/api/integrations/:id`                    | Single-service summary. `404` (via `400 unknown service`) on unknown id.                            |
| `PUT`    | `/api/integrations/:id/credentials`        | Atomic replace of every field for the service. `204 No Content` on success.                       |
| `DELETE` | `/api/integrations/:id/credentials`        | Clear every field for the service. `204 No Content` on success.                                   |

`PUT` / `DELETE` are CSRF-protected via the same `x-csrf-token`
header that guards the auth subtree. `GET` responses never carry
plaintext values; only the per-field `filled` boolean is exposed.

Example (configure an integration):

```bash
# 1. Log in to obtain a session cookie + CSRF token.
# 2. PUT the credentials (plaintext — encrypted server-side at rest).
curl -X PUT http://localhost:8080/api/integrations/email_imap/credentials \
  -b "nagent_session=$SESSION_ID" \
  -H "x-csrf-token: $CSRF" \
  -H "Content-Type: application/json" \
  -d '{"fields": {"host": "imap.example.com", "port": "993", "username": "alice", "password": "…"}}'
```

The browser UI surfaces the same flow under **Advanced → Integrations**
in the Discussion view (hidden until `auth.enabled = true` and the
user is logged in). The drawer lists every registered service with
a "Configured" / "Not configured" pill and a Configure / Edit
button that opens a per-field modal.

#### Agent trait

Every `Agent::invoke` now takes `&UserContext` as its first
argument. Agents that do not need credentials ignore the parameter
(let-binding `_ctx: &UserContext`). Agents that need a credential
call:

```rust
let password = ctx.secret("email_imap", "password").await?
    .ok_or_else(|| anyhow::anyanyhow!("missing email_imap.password"))?;
// `password` is a `SecretString`; the compiler will refuse to log it.
```

Failures surface as `AgentError::CredentialsMissing { service,
field }` (the user has not configured it) or
`AgentError::CredentialsDecryptFailed { service, field }` (the
server-side key was rotated without re-encrypting the row). The
chat UI detects the first variant and renders a clickable
"configure `<service>`" link so the LLM can recover without a
round-trip.

#### Schema

The baseline migration adds:

- `auth_events.target_service TEXT` — backfilled as `NULL` for
  pre-migration rows. Never carries a secret value.
- `user_credentials` — one row per `(user, service, field)`. Holds
  the AES-256-GCM nonce + ciphertext. FK-cascades on `users.id`
  so deleting a user wipes their creds.

#### Risks & follow-ups

- **Key rotation is NOT supported in v1.** The
  `[auth.credentials].key` value is read once at boot. Rotating
  requires re-encrypting every row in `user_credentials`; a
  follow-up PR will add a double-write migration helper.
- **Server-wide fallback credentials** are not in v1. The
  framework is per-user only; shared agents (e.g. weather) keep
  their global config (`[agents.get_weather].api_key`).
 - **Concrete integrations** (IMAP, CalDAV, GitHub, Home Assistant,
   …) land in their own follow-up PRs. Adding one is a single
   `ServiceDef` to `crates/nagent-agents/src/services.rs` plus
   an agent that reads creds via `ctx.secret(...)`. The CalDAV
   plugin is the first such concrete integration: build with
   `--features nagent-server/caldav-agent` to enable
   `caldav_list_events` / `caldav_get_event` / `caldav_create_event`
   / `caldav_update_event` / `caldav_delete_event` /
   `caldav_suggest_slots`
   plus the setup-only `POST /api/integrations/caldav/probe-calendars`
    endpoint (see [`docs/integrations/caldav.md`](docs/integrations/caldav.md)
    and [`examples/caldav.toml`](examples/caldav.toml)).
  - **X (Twitter) timeline** is the second concrete integration
    (plan 1790695073418). Build with
    `--features nagent-server/x-agent` to enable the
    `x_timeline` chat agent, the PKCE OAuth 2.0 flow at
    `/api/auth/login/x/{start,callback,disconnect}`, and the
    `x_account` entry in the per-user service catalogue.
    Operator opt-in is `X_OAUTH_CLIENT_ID` (and optionally
    `X_OAUTH_CLIENT_SECRET` for confidential-client mode). The
    agent refreshes the access token itself on 401. See
    [`docs/integrations/x.md`](docs/integrations/x.md).

### Kubernetes overlays

`deploy/k8s/` ships one base manifest and four overlays. Pick exactly one
overlay per cluster. The `prod` overlay exposes the two services through
the Gateway API, so the cluster needs **Traefik with the Kubernetes
Gateway provider enabled** (`providers.kubernetesGateway.enabled=true`,
GatewayClass `traefik`) and **cert-manager** with a `ClusterIssuer`
named `letsencrypt-prod`; the `Gateway` terminates TLS on both hosts and
the two `HTTPRoute`s route to the Services. WebSockets (`/ws`) work
through Traefik with no extra configuration.

| Overlay                                | What it adds                                                                                                  |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `deploy/k8s/base`                      | Shared baseline for **all** overlays: Mistral LLM (`mistral-large-latest`, bearer on `/v1/*`), mandatory postgres auth, all agents, docs cache, secrets wiring, plus the voice split (plan 1791998742957): a `nagent-voice-service` Deployment + Service + NetworkPolicy, its own ConfigMap (`nagent-voice-config`, `VOICE_*` non-secret keys), the model PVC + downloader Job (mounted by the **voice** service only), and `VOICE_EXTERNAL_URL` + `VOICE_EXTERNAL_SHARED_SECRET` (from the `nagent-voice-secrets` Secret, see `base/secret-voice.example.yaml`) on the main server. |
| `deploy/k8s/overlays/dev`              | Namespaced service patch for local development (no Gateway/HTTPRoute).                                         |
| `deploy/k8s/overlays/prod`             | `stt` namespace, 2 replicas (both Deployments), images pinned to `v0.1.0`, a Traefik `Gateway` (cert-manager TLS on `stt.example.com` + `voice.stt.example.com`) with one `HTTPRoute` per service — the voice route exposes `/ws`, `/v1/audio/`, `/healthz` — prod-sized resources, `RUST_LOG` toned down. |
| `deploy/k8s/overlays/prod-gpu-nvidia`  | Inherits everything from `prod`, adds only the NVIDIA GPU request + toleration on the **voice-service** Deployment (no duplication). |
| `deploy/k8s/overlays/dev`, `prod`, `prod-gpu-nvidia` | Environment overlays on top of the base. |

Every overlay expects the Secrets (`nagent-secrets`, `nagent-config`, and
`nagent-voice-secrets` — see `deploy/k8s/base/secret-voice.example.yaml` for
the voice-split HMAC secret shared by both Deployments) to exist in its
namespace — the base Deployments wire them via `envFrom` / `env` + a
`/etc/nagent/config.toml` mount.

Render any overlay locally with `make kustomize-build-<name>` (see `make help`).



### Build / run targets

`make help` lists every target; the commonly relevant ones are:

- `make build` / `make debug` — release / debug build of the workspace.
- In debug builds (`make debug` / `cargo run`), assets under `crates/nagent-server/src/static/` are read from disk at request time (rust-embed default in debug): edit a frontend file and just reload the page — no recompile, no restart. Release builds embed the assets into the binary as before.
- `make run` — the main server (`nagent-server`, voice-less; needs `[voice.external]`).
- `make voice-run` — the voice service (real CPU Whisper backend + Piper TTS, always compiled).
- `make voice-run-mock` — same binary, but with `VOICE_STT_BACKEND=mock VOICE_TTS_ENABLED=false` at runtime — no model needed (smoke tests).
- `make voice-run-vulkan` / `voice-run-cuda` / `voice-run-hipblas` — GPU backends on the voice service.
- `make docker-build` + `make docker-build-voice[-vulkan|-cuda|-hipblas]` — the two images; `make docker-run-voice` runs the voice container.
- `make kustomize-build-{base,dev,prod}` / `make apply-prod` — Kubernetes workflow (the base now includes the voice service).

### Releasing images (multi-arch)

Normal CI (`ci.yml`) is single-arch (linux/amd64 on ubuntu-latest runners)
and never pushes an image. Pushing happens only in
`.github/workflows/release.yml`, triggered by a version tag
(`git tag vX.Y.Z && git push origin vX.Y.Z`): two parallel matrix legs
build for `linux/amd64,linux/arm64`. The server cross-compiles its ARM64
binary from the build platform, while the voice image keeps ARM64 under
QEMU emulation. The matrix legs push the server as
`ghcr.io/nerzhul/nagent-server:latest` plus `:<tag>`, and the voice image
(`Dockerfile.voice` with `BACKEND=cpu`) as
`ghcr.io/nerzhul/nagent-voice-service:latest` plus `:<tag>`. Both runtime
images use Debian trixie. Pushing uses the automatic `GITHUB_TOKEN`
(`packages: write` permission), no repository secret required. GHCR packages
are private by default: flip them to public in the GitHub package settings
after the first push so clusters can pull without an imagePullSecret. In `ci.yml` the two
images are likewise built (no push, Syft SBOM per image) by the parallel
jobs `image-sbom-server` and `image-sbom-voice`.

Every local `cargo build` / `test` / `clippy` run from this repository treats
warnings as errors: `.cargo/config.toml` sets `[build] rustflags = ["-D",
"warnings"]`, matching the CI (`RUSTFLAGS: "-D warnings"` in
`.github/workflows/ci.yml`). An externally exported `RUSTFLAGS` environment
variable takes precedence over that file.

## Testing

```
make fmt
make clippy
make test
```

The WS session-isolation test (Phase 6) lives in
`crates/nagent-voice-service/tests/integration.rs` and selects the mock STT
backend + mock synthesizer at runtime (`stt.backend = "mock"`), so it runs
without a model file or a GPU (building the voice service still needs the
system dev packages listed above); the main server's voice-token contract is
covered by `crates/nagent-server/tests/voice_token.rs`.

## Supply chain hygiene (S2a)

```
cargo install cargo-deny --locked        # bans / sources / licenses / advisories
cargo install cargo-cyclonedx --locked   # CycloneDX SBOM from Cargo.lock
```

Three independent checks plus a weekly Dependabot scan
keep the dependency tree auditable:

- `cargo deny check` — driven by [`deny.toml`](deny.toml).
  Bans cover `chrono <0.4.20` (Y2K38), `webauthn-rs <0.6.2`
  (must be the audited stable build), and any future supply-chain
  addition; licenses allow the standard permissive family plus
  the project's `LicenseRef-OpenCore-Source-Available-1.0`;
  sources pin `crates-io`. CI runs `cargo deny check bans
  licenses sources` so CVEs (separate `cargo audit` run) do not
  hide the other categories.
- `cargo audit` — reads the RustSec database and fails CI on any
  vulnerability. The single advisory the tree has to carry
  (`RUSTSEC-2023-0071`, the `rsa` Marvin timing side channel) is
  ignored in [`.cargo/audit.toml`](.cargo/audit.toml) and
  mirrored in `deny.toml`; the file documents why no fixed
  release is reachable from the current `webauthn-rs` /
  `crypto-glue` chain.
- `cargo cyclonedx` — emits one `sbom.cargo.json` per workspace member
  (the `nagent-server` one is uploaded as a build artefact for
  downstream consumers; `--manifest-path crates/nagent-server/Cargo.toml`
  selects the crate, current cargo-cyclonedx has no `--target-crate`).
- Syft (`anchore/sbom-action`) — emits a CycloneDX manifest of
  the runtime Docker image, uploaded alongside the cargo one.
  Together the two SBOMs cover the source tree and the shipped
  image.

## Chat (Ollama)

The web UI has two modes, switched at the top of the page:

- **Transcript** — the default STT UI (unchanged).
- **Discussion** — a chat UI backed by a server-side proxy to a local
  Ollama-compatible endpoint.

Discussion mode is opt-in: the instance-wide `internal` LLM provider is
**off** unless `LLM_ENABLED=true` is set. When disabled, requests that
resolve to `internal` are rejected but per-user providers (registered
via `POST /api/llm/providers`) keep working; the chat UI is greyed out
when no provider is available at all. `CHAT_ENABLED=false` disables the
chat UI entirely regardless of providers.

### Quick start

1. Install Ollama (<https://ollama.com>) and pull a model:

   ```
   ollama pull llama3.1
   ```

2. Start `nagent-server` with the proxy enabled (plus the voice service,
   see Quick start):

   ```
   make run
   # equivalent to: LLM_ENABLED=true cargo run -p nagent-server --release \
   #     --features all-agents
   ```

3. Open <http://localhost:8080>, click **Discussion**, type a message.

To use a hosted API instead of a local Ollama, set the `internal`
provider and its key (the server fails closed at boot if a hosted
provider's key is missing):

```
LLM_ENABLED=true LLM_PROVIDER=mistral MISTRAL_API_KEY=sk-… make run
```

Users can also register their own providers at runtime (Settings → LLM →
LLM providers, or `POST /api/llm/providers`); the chat model picker then
shows every provider and routes each request with the `x-llm-provider`
header or a `provider/model` full id.

See `docs/llm-configuration.md` §Providers for the full contract
(`provider`, `max_tokens`, per-provider defaults, request-body
adaptation).

### Configuration

All settings are environment variables (no code changes required). The full
master table lives in the [Configuration](#configuration) section above; the
LLM-specific knobs are:

| Variable                     | Default                  | Meaning                                                           |
| ---------------------------- | ------------------------ | ----------------------------------------------------------------- |
| `LLM_ENABLED`                | `false`                  | Disables only the `internal` provider; `/v1/*` routes and per-user providers stay up |
| `CHAT_ENABLED`               | `true`                   | Master switch for the chat UI (`[chat].enabled`); `false` hides the Discussion tab |
| `LLM_PROVIDER`               | `ollama`                 | Upstream provider of the `internal` instance provider: `ollama` (default), `mistral`, `anthropic`, `openai-compatible`. Picks the `base_url`/`default_model` defaults and the request-body shape (`options.*` vs `max_tokens`). Strict parse. |
| `LLM_VISIBLE_MODELS`         | `"all"`                  | Display filter for the chat model picker on the `internal` provider: `"all"` or a JSON array of model ids. Display only. |
| `LLM_BASE_URL`               | per provider             | Base URL of the upstream, any provider (`https://api.mistral.ai/v1` for mistral) |
| `LLM_MODEL`                  | per provider             | Default model when the client omits it (`mistral-small-latest` for mistral) |
| `LLM_UPSTREAM_API_KEY`       | _(unset)_                | Generic outbound bearer token on upstream requests, any provider    |
| `MISTRAL_API_KEY`            | _(unset)_                | Required when `LLM_PROVIDER=mistral` (fail-closed at boot); falls back to `LLM_UPSTREAM_API_KEY` |
| `LLM_MAX_TOKENS`             | _(unset)_                | Per-response token cap sent as top-level `max_tokens` on non-Ollama providers |
| `LLM_SUBTASK_MODEL`          | _(unset)_                | Default model for `task_spawn` subtasks (ladder: tool argument > user Settings preference > this default > parent model) |
| `LLM_SUBTASK_MODELS_ALLOWLIST` | _(unset)_              | Comma-separated glob rail on subtask models (full-id match); gates the tool argument + user preference |
| `OLLAMA_BASE_URL`            | `http://localhost:11434` | Legacy alias for `LLM_BASE_URL`, only when `provider = "ollama"`      |
| `OLLAMA_MODEL`               | `llama3.1`               | Legacy alias for `LLM_MODEL`, only when `provider = "ollama"`         |
| `OLLAMA_API_KEY`             | _(unset)_                | Legacy outbound bearer, only when `provider = "ollama"`. Unrelated to `LLM_API_KEY` below. |
| `LLM_API_KEY`                | _(unset)_                | Optional bearer token required on inbound `/v1/*` requests when `LLM_AUTH_MODE=bearer`. Has no effect in `forward` / `disabled` modes. |
| `LLM_AUTH_MODE`              | `forward`                | Inbound auth gate for `/v1/*` requests. `bearer` requires `Authorization: Bearer <LLM_API_KEY>` (returns `401` otherwise). `forward` keeps the historical behaviour (no inbound inspection). `disabled` is the explicit opt-out — `main` logs a startup warning when the server binds a non-loopback address. |
| `LLM_REQUEST_TIMEOUT_SECS`   | `120`                    | Per-chunk idle timeout on the upstream stream                     |
| `LLM_CORS_ALLOW_ORIGINS`     | _(empty)_                | Comma-separated list of origins allowed to call `/v1/*` cross-origin (empty = same-origin only) |
| `LLM_SYSTEM_PROMPT`          | _(unset)_                | Optional default system prompt prepended to every `/v1/chat/completions` request as `messages[0]` (the browser's "Additional instructions" textarea is appended after it). Empty / whitespace-only values are treated as unset. |
| `LLM_ALLOW_USER_LOCATION`    | `true`                   | When `false`, the server strips the browser-injected `User's approximate location:` system message before forwarding to the upstream model. The browser still requires explicit user consent; this is a defence-in-depth kill-switch for sensitive deployments. |
| `LLM_ALLOW_USER_TIMEZONE`    | `true`                   | When `false`, the server strips the browser-injected `The user's local timezone is` system message before forwarding to the upstream model. Independent of `LLM_ALLOW_USER_LOCATION`. |
| `LLM_ALLOW_USER_REPLY_LANGUAGE` | `true`                | When `false`, the server strips the server-injected `The user's preferred reply language is` system message before forwarding to the upstream model. The block is emitted only when the authenticated user has set a non-default reply language in the Advanced drawer. Independent of the two flags above. |
| `LLM_ALLOW_USER_MEMORY`       | `true`               | When `false`, the server strips the per-user `The user's long-term memories include:` system message before forwarding to the upstream model. The block is emitted only when the authenticated user has opted in via `memory_enabled`. Independent of the three flags above. |
| `LLM_ALLOW_USER_SHORTCUT_LANGUAGE` | `true`               | When `false`, the server strips the server-injected `The user's Shortcut story-writing language is` system message before forwarding to the upstream model. The block is emitted only when the authenticated user has saved a non-`auto` `language` field on the `shortcut` integration. Independent of the four flags above; TOML key `[llm].allow_user_shortcut_language`. |
| `MEMORY_TOP_K`                | `10`                 | Maximum number of decrypted memory rows injected per turn. Clamped `[1, 64]`. TOML key `[memory].recalled_top_k`. |
| `LLM_RATE_PER_MIN`           | `30`                     | Inbound LLM HTTP requests per source IP per minute                |

### Agents (`web_fetch`)

The `make run` target compiles the server with `all-agents` (including
`web-agent`), so the LLM can call a server-side `web_fetch` agent that
fetches an HTTP(S) URL and feeds the cleaned text back into the model
as a `role: "tool"` message whenever the LLM proxy is also enabled
(`LLM_ENABLED=true`). Two
bubbles appear inline under the assistant message while the agent
runs:

```
assistant ┃ Sure, let me fetch that for you.
tool      ┃ 🔎 web_fetch https://example.com
tool      ┃ ✓ 1.2 KB — Example Domain
assistant ┃ Example Domain is a simple illustrative page created by…
```

Tool bubbles are persisted into the chat history; a follow-up turn
keeps the fetched content in the LLM's context without re-fetching.

| Variable                  | Default | Meaning                                                                              |
| ------------------------- | ------- | ------------------------------------------------------------------------------------ |
| `AGENTS_ENABLED`          | `true`  | Master switch; when `false` the registry is empty and the LLM sees no `tools` array |
| `LLM_MAX_TOOL_ROUNDS`     | `4`     | Hard cap on tool-call rounds per user turn (defends against a runaway tool loop)     |
| `LLM_TOOL_DEBUG_LOG_PATH` | _(unset)_ | When set, appends a JSONL trace of every tool-loop event (rounds, `tools=[]`, `search_tools` hits, dispatches, guard trips) to this path — see `docs/architecture/tool-loading.md` §10 |
| `LLM_TOOL_DEBUG_MAX_FIELD_BYTES` | `4096` | Per-string truncation cap for the debug log (clamped `256..=1048576`)           |
| `WEB_FETCH_ALLOW_PUBLIC`  | `false` | When `true`, the agent may reach public IP ranges. Loopback and RFC1918 are still blocked as SSRF protection. |
| `WEB_FETCH_ALLOWLIST`     | _(empty)_ | Comma-separated hostname allow-list (suffix match, `*.foo` wildcards, bare `*` for everything). Takes precedence over `WEB_FETCH_ALLOW_PUBLIC`. |
| `WEB_FETCH_MAX_BYTES`     | `2097152` | Maximum response size the agent will read (2 MiB). The agent iteratively doubles the budget on overflow, capped here. |
| `WEB_FETCH_TIMEOUT_MS`    | `30000` | Per-request timeout in milliseconds.                                                |
| `WEB_FETCH_USER_AGENT`    | Chrome-on-Linux UA | `User-Agent` sent on every fetch (shared with `link_preview`). The browser-class default avoids the `403`s that non-browser clients get from Cloudflare-fronted sites. |

Every `Agent::invoke` carries a `&UserContext` (the per-request
context built by the LLM proxy). Agents that ignore credentials
let-bind `_ctx: &UserContext`; agents that need them call
`ctx.secret("service_id", "field_key").await` to decrypt on demand
— see the "Per-user credentials" section below.

### Daily agents (datetime, weather, stock quote, calculate, unit convert, wikipedia, dictionary)

Seven small, read-only agents complement `web_fetch` for everyday chat
queries. They are wired by default on every `make run*` target
through the `datetime-agent`, `weather-agent`, `stock-agent`,
`calculate-agent`, `unit-convert-agent`, `wikipedia-agent`, and
`dictionary-agent` cargo features; set `AGENTS_ENABLED=false` to
disable all agents at runtime without recompiling.

Agents are invoked only through the chat (`POST /v1/chat/completions`,
tool-call loop) — there is no direct per-agent HTTP route in any build
(AGENTS.md §9), so the examples below describe the tool arguments, not
a curl-able endpoint.

**`get_datetime`** — current local time, optionally localised to an
IANA timezone. No network.

- FR: "quelle heure est-il à Tokyo ?", "date du jour"
- EN: "what time is it in New York?", "current date"
- Params: `timezone` (optional, e.g. `Europe/Paris`)

**`get_weather`** — current conditions, 14-day forecast, 24h
hourly, historical data, and astronomy (sunrise/sunset, moon phase)
for any location. Backed by [WeatherAPI.com](https://www.weatherapi.com/);
requires `WEATHER_API_KEY` (free tier: 1M calls/month, key issued
by email — no card required).

- FR: "météo à Paris demain", "il va pleuvoir à Londres ce soir ?",
  "coucher de soleil à Tokyo", "UV à Lyon ce week-end"
- EN: "weather in Tokyo", "will it rain in London tonight",
  "sunset in Paris tomorrow"
- Params: `location` (required — city name, `"lat,lon"`, postal
  code, or iata code), `days` (1-14, default 1, ignored when
  `date` is set), `date` (YYYY-MM-DD, past dates back to
  2010-01-01), `hourly` (bool, default false — include 24h
  hourly breakdown).

**`get_stock_quote`** — latest Stooq quote for a ticker. Three
resolution layers, tried in order:

1. **Company-name shortcut** — a small built-in table maps
   common European / French company names (Atos, LVMH, BNP
   Paribas, Sanofi, Airbus, …) plus US big-tech names (Apple,
   Microsoft, NVIDIA, …) to their Stooq ticker. The agent lands
   on the right exchange on the first round-trip — type "Atos",
   get the Euronext Paris quote for `ATO.PA`.
2. **Ticker normalisation** — bare tickers (`AAPL`, `NVDA`) get
   the `.US` suffix; already-suffixed tickers (`AIR.PA`,
   `MC.PA`) pass through.
3. **Multi-exchange fallback** — when the primary lookup returns
   no data and the user did not pin an explicit exchange, the
   agent tries the same root ticker on `.PA`, `.L`, `.DE`,
   `.MI`, then `.US` last. The first success wins; on total
   failure the agent reports every ticker it tried so the LLM
   can suggest the next step.

- FR: "cours de Atos", "prix action LVMH", "BNP Paribas"
- EN: "AAPL stock price", "quote for TSLA"
- Params: `ticker` (required, ≤40 chars)

**`calculate`** — evaluates an arithmetic expression locally with
[`meval`](https://crates.io/crates/meval). Supports `+ - * / ^ %`,
parentheses, common math functions (`sin`, `cos`, `sqrt`, `log`,
`abs`, …), and constants (`pi`, `e`). A character-class allow-list
plus a 256-character cap is applied before evaluation; anything
outside `[0-9a-zA-Z_+\-*/()., \t\n]` is rejected with a clear error
so a typo never reaches the parser. No network, no I/O, no user
variables.

- FR: "combien font 15 % de 87,50 ?", "sqrt(2) + 1", "2^10"
- EN: "what is 17% of 230?", "log(1000) in base 10"
- Params: `expression` (required, ≤256 chars)

**`unit_convert`** — pure-local unit conversions across eight
categories: length, mass, volume, time, data (binary + decimal),
speed, area, and temperature (special-cased since °F / °C / K are
not linear). Each unit entry knows its category; cross-category
conversions (`km` → `kg`) are rejected. Symbols that map to
multiple categories (e.g. `pt` = pint / typographic point) are
intentionally absent from the table — the agent asks the LLM to
pick a less ambiguous name rather than guessing.

- FR: "12 miles en km", "100 GB en MB", "100 °C en °F", "1 h en secondes"
- EN: "convert 12 miles to km", "100 GB to MB", "100°C to °F"
- Params: `value` (number, required), `from` (string, required),
  `to` (string, required). Accepts full names (`kilometre`,
  `celsius`) or symbols (`km`, `°C`, `K`, `GB`, `MiB`).

**`wikipedia`** — short summary of a Wikipedia article via the
public REST endpoint
`https://en.wikipedia.org/api/rest_v1/page/summary/{title}`. No API
key required; Wikimedia's policy is to reject unidentified clients,
so the agent unconditionally sets a descriptive `User-Agent`
header (override via `WIKIPEDIA_USER_AGENT`).

- FR: "qui est Marie Curie ?", "parle-moi de la Renaissance", "résumé wikipédia de la photosynthèse"
- EN: "who is Marie Curie?", "tell me about the Renaissance", "Wikipedia summary of photosynthesis"
- Params: `title` (required, ≤200 chars)
- NOT for cities-as-places (use `get_weather` for weather forecasts or
  a geo tool for "où suis-je"); this tool returns the encyclopedia
  article ABOUT a subject (people, events, concepts, works, historical
  places).

**`dictionary`** — definitions, phonetics, examples, and synonyms
for an English word via the anonymous Free Dictionary REST API
(<https://api.dictionaryapi.dev/api/v2/entries/en/{word}>). No API
key required; the agent trims the upstream payload to the fields
the LLM actually needs and surfaces a 404 as a clear
"no definitions found" so the LLM does not silently fabricate a
definition.

- FR: "définition de 'sérendipité'", "synonyme de 'rapide'", "comment prononcer 'quinoa'"
- EN: "define serendipity", "what does 'ephemeral' mean?", "synonym of 'fast'", "how do you pronounce 'quinoa'?"
- Params: `word` (required, ≤100 chars, ASCII letters / hyphens / apostrophes / spaces).
- NOT for encyclopedic / biographical / historical questions
  (answer those from your own knowledge); the tool is scoped to
  English vocabulary lookups.

**Caching.** v1 ships without a cache. All three providers tolerate
~10 req/s from a single IP, which is comfortable for a personal
chat deployment; revisit if rate limits bite.

#### Supported models

The wire format is OpenAI-flavoured `tools` + `tool_calls`, so any
model that supports function calling works. Tested / known-good:

- Qwen 2.5 (7B / 14B / 32B) — **Qwen 2.5 14B is the recommended default**
- Llama 3.1+
- Mistral-Nemo
- Firefunction-v2

Smaller quantisations (e.g. Qwen 2.5 3B) sometimes ignore the
injected `tools` schema and answer from memory. If a model
consistently skips the tool call, add a one-line nudge to the system
prompt: *"You may use the provided `web_fetch`, `get_datetime`,
`get_weather`, `get_stock_quote`, `calculate`, `unit_convert`,
`wikipedia`, and `dictionary` tools when the user asks for live data."*
No code change required.

### Security

The proxy binds to localhost by default and Ollama is expected to be
on the same host. Out of the box, `LLM_AUTH_MODE=forward` keeps the
historical behaviour (no inbound inspection) so an existing
deployment behind a reverse proxy with authentication keeps working
unmodified. To make the proxy itself the auth gate, switch to
`LLM_AUTH_MODE=bearer` and set `LLM_API_KEY=<token>`; every `/v1/*`
request then needs to carry `Authorization: Bearer <token>` and a
missing / wrong key gets a `401` with a `WWW-Authenticate` hint. A
boot-time warning is logged when `LLM_AUTH_MODE=disabled` is paired
with a non-loopback bind, or when `LLM_AUTH_MODE=bearer` is enabled
without `LLM_API_KEY`. The `web_fetch` agent defaults to **blocking
all public internet access** — only loopback and RFC1918 ranges are
reachable out of the box — so even a malicious prompt cannot trick
the LLM into exfiltrating data to an attacker-controlled host unless
an operator has explicitly opted in via `WEB_FETCH_ALLOW_PUBLIC=true`
or `WEB_FETCH_ALLOWLIST`. The daily agents (`get_datetime`,
`get_weather`, `get_stock_quote`) reach their fixed public endpoints
(WeatherAPI.com, Stooq, and `chrono-tz`'s bundled IANA data); they
expose no SSRF surface.

### Smoke test

```
make smoke-llm
# equivalent to: curl -N POST /v1/chat/completions | grep '^data:'
```

## Documents (Discussion-mode uploads + `read_document` tool)

The Discussion-mode sidebar ships a **Documents** panel. Users
upload `.txt`, `.pdf`, `.md`, or `.log` files via the `+` button,
drag-and-drop on the panel, `Ctrl+V` from the OS clipboard, or
the composer **paperclip** / drag-onto-`#chat-form` affordance
(see `docs/ui_features.md` §4.11). Both surfaces share the same
per-session document store, so a file uploaded from either one
appears in the other. The LLM picks which document to consult
through the `read_document` tool — the prompt includes the list
of available documents by name + size, and the model calls the
tool when it needs a specific file's text.

Images (`.png`, `.jpg`/`.jpeg`, `.webp`, `.gif` — configurable via
`allowed_image_types`) take the **multimodal** path (X14): they are
stored without text extraction, and the composer inserts an
`[image:<id>]` marker into the outgoing message. The LLM proxy
resolves the marker against the session's document store and
forwards the image to the provider as an `image_url` content part —
vision-capable models see the picture directly (no `read_document`
round-trip). Image uploads are capped by `max_image_bytes` (default
10 MiB) on top of the generic `max_file_size_bytes`.

### Cargo feature

```sh
make run            # documents module is compiled in
DOCS_ENABLED=false make run       # runtime gate to disable routes
```

### Configuration

Add a `[documents]` block to the TOML overlay (or rely on the
env-var overrides listed below):

```toml
[documents]
enabled = true
cache_dir = "/var/cache/nagent/docs"   # must be writable; PVC in k8s
max_file_size_bytes = 20_971_520
max_extracted_chars = 100_000          # per-call cap for non-PDF text rows (legacy truncation marker)
max_pages_per_call = 20                # hard cap on pages per `read_document(page_range=…)` call
max_page_chars_per_call = 20_000       # hard cap on chars per range-mode read
max_docs_per_session = 50
pdf_extract_timeout_secs = 30
purge_interval_hours = 24              # 0 disables the periodic task
default_ttl_days = 30                  # rows + files older than this are purged
max_image_bytes = 10_485_760           # X14: per-image cap on top of max_file_size_bytes
allowed_image_types = ["image/png", "image/jpeg", "image/webp", "image/gif"]  # X14 multimodal allow-list
```

Equivalent env vars (env always wins over TOML):

| Setting                     | Env var                         |
| ---------------------- | -------------------------------- |
| `enabled`              | `DOCS_ENABLED`                  |
| `cache_dir`            | `DOCS_CACHE_DIR`                |
| `max_file_size_bytes`  | `DOCS_MAX_FILE_BYTES`           |
| `max_extracted_chars`  | `DOCS_MAX_CHARS`                |
| `max_pages_per_call`   | `DOCS_MAX_PAGES_PER_CALL`       |
| `max_page_chars_per_call` | `DOCS_MAX_PAGE_CHARS_PER_CALL` |
| `max_docs_per_session` | `DOCS_MAX_PER_SESSION`          |
| `pdf_extract_timeout_secs` | `DOCS_PDF_TIMEOUT_SECS`     |
| `purge_interval_hours` | `DOCS_PURGE_INTERVAL_H`         |
| `default_ttl_days`     | `DOCS_TTL_DAYS`                 |
| `max_image_bytes`      | `DOCS_MAX_IMAGE_BYTES`          |
| `allowed_image_types`  | `DOCS_ALLOWED_IMAGE_TYPES` (comma-separated) |

`documents.enabled = true` requires `auth.enabled = true` (the
table lives in the auth DB). The server refuses to boot when the
cache dir is not writable at boot, surfacing a clear error in
the startup log.

### Blueprints (user pipelines) — `[blueprints]`

Per-user node-graph pipelines (the **Blueprints** tab) chain input
nodes (`input.text`, `input.github_pr`, `input.shortcut_story`), an
`llm.prompt` processor node (model picker fed by the configured
providers), and an `output.text` sink. The **Tasks** tab lists named
tasks that each reference one blueprint; running a task fills the
blueprint's `input.text` nodes. Runs stream per-node progress as SSE
(`POST /api/blueprints/:name/run`) and are kept as history
(`blueprint_runs`, capped and pruned).

```toml
[blueprints]
enabled = true
max_nodes = 64
max_graph_bytes = 262144
max_template_bytes = 16384
max_text_bytes = 65536
max_node_output_bytes = 262144
max_parallel_nodes = 4
max_run_result_bytes = 1048576
max_run_seconds = 300
max_concurrent_runs_per_user = 2
max_runs_per_blueprint = 50
tool_agents = ["local_list_files", "local_read_file", "github_*"]
self_review_enabled = false
```

Equivalent env vars (env always wins over TOML):

| Setting | Env var |
| --- | --- |
| `enabled` | `BLUEPRINTS_ENABLED` |
| `max_nodes` | `BLUEPRINTS_MAX_NODES` |
| `max_graph_bytes` | `BLUEPRINTS_MAX_GRAPH_BYTES` |
| `max_template_bytes` | `BLUEPRINTS_MAX_TEMPLATE_BYTES` |
| `max_text_bytes` | `BLUEPRINTS_MAX_TEXT_BYTES` |
| `max_node_output_bytes` | `BLUEPRINTS_MAX_NODE_OUTPUT_BYTES` |
| `max_parallel_nodes` | `BLUEPRINTS_MAX_PARALLEL_NODES` |
| `max_run_result_bytes` | `BLUEPRINTS_MAX_RUN_RESULT_BYTES` |
| `max_run_seconds` | `BLUEPRINTS_MAX_RUN_SECONDS` |
| `max_concurrent_runs_per_user` | `BLUEPRINTS_MAX_CONCURRENT_RUNS` |
| `max_runs_per_blueprint` | `BLUEPRINTS_MAX_RUNS_PER_BLUEPRINT` |
| `max_events_per_run` | `BLUEPRINTS_MAX_EVENTS_PER_RUN` |
| `max_artifact_bytes` | `BLUEPRINTS_MAX_ARTIFACT_BYTES` |
| `tool_agents` | `BLUEPRINTS_TOOL_AGENTS` (comma-separated) |
| `self_review_enabled` | `BLUEPRINTS_SELF_REVIEW_ENABLED` — automatic review pass (doc-sync check + the sandbox `verify_command`) over a successful run's worktree diff, appended to the run result under `self_review` before the run row is finalized (HL7). Opt-in; never blocks or fails the run. |

Blueprints are per-user, so the subsystem is mounted only when
`auth.enabled = true` and a credentials key is configured
(`[auth.credentials].key`); with `BLUEPRINTS_ENABLED=false` the
`/api/blueprints*` and `/api/tasks*` routes are not registered.
See `docs/blueprints.md`.

### Disk layout

Uploaded files land at
`<cache_dir>/<aa>/<bb>/<uuid>.<ext>` — two hex characters
from the UUID form a 2-level shard, capping any single
directory at ~65 Ki entries. The DB row records the absolute
`disk_path`; the `read_document` tool reads it back.

### `read_document` tool

```json
{
  "name": "read_document",
  "description": "Read the text content of a document previously uploaded by the user to this chat session. Use the `name` field returned by GET /v1/documents. For PDFs, optionally restrict to a `page_range` (e.g. \"3-7\") to limit context size.",
  "parameters": {
    "type": "object",
    "properties": {
      "name":       { "type": "string", "description": "Document id (UUID)" },
      "page_range": { "type": "string", "description": "Optional, format 'N' or 'N-M'" }
    },
    "required": ["name"]
  }
}
```

The tool looks up the document by `(id, user_id, session_id)` —
uploads from another user, or from a different chat session in
the same browser profile, are invisible to the caller. The
browser sends the active session id on every `/v1/chat/completions`
request as the `X-Chat-Session-Id` header.

### Server-bound chat session id

The `X-Chat-Session-Id` header value is **server-bound**, not
client-minted (SEV 2 fix):

```http
POST /v1/chat/session
Cookie: nagent_session=<id>
x-csrf-token: <csrf>

{"id": "01234567-89ab-cdef-0123-456789abcdef"}
```

The browser adopts the returned UUID as its chat session id (the
UI session list is `GET /v1/chat/sessions`, so a page reload
reuses the user's existing sessions instead of minting a new one;
`POST /v1/chat/session` is only called for a genuinely new chat).
Nothing chat-related is cached in `localStorage`. A `403` from any
documents / chat-completions endpoint (typically because the
binding was lost — e.g. logout from another tab) triggers an
automatic re-mint + retry.

Failure modes the tool surfaces (mapped to `role: "tool"` errors
so the LLM can recover):

- `name` not found in this session → `unknown document`
- file on disk was purged between upload and call → `document
  file no longer available on disk; ask the user to re-upload`
- `page_range` malformed → `invalid page range`

### CLI: `nagent documents purge`

Sweep expired rows + files from a shell — useful for cron /
k8s `CronJob`, recovery from a misconfigured TTL, or freeing
disk space without restarting the server.

```sh
# Default: same TTL the periodic task uses.
nagent documents purge --older-than 30d

# Inspect only — print what WOULD be removed.
nagent documents purge --older-than 30d --dry-run

# Override the config-file path.
nagent documents purge --older-than 7d --config /etc/nagent/config.toml

# Run even when data/server.pid points at a live process.
nagent documents purge --older-than 30d --force
```

`--older-than` accepts `Nd` / `Nh` / `Nm` / `Ns` (or bare
seconds). Exit code is non-zero on any unlink / DB error so
the CLI can be wired to cron / k8s `CronJob` without further
plumbing.

### Kubernetes

The kustomize base (`deploy/k8s/base/`) ships a
`nagent-docs-cache` PVC (5 Gi) mounted at `/var/cache/nagent/docs`
in the server pod. Set `DOCS_ENABLED=true` in the configmap to
enable it; the server refuses to boot otherwise (the cache dir
is not writable without the PVC bound).

### Hiding the panel when disabled

The frontend decides whether to render the panel by hitting
`GET /api/features` after `/api/me` succeeds. The endpoint is
authenticated (under `RequireAuth` when `auth.enabled = true`);

```http
GET /api/features
Cookie: nagent_session=<id>

{
  "documents": true,
  "llm": true,
  "stt": true,
  "tts": false,
  "agents": false,
  "agent_names": [],
  "chat_sessions": true,
  "tools": []
}
```

The same endpoint also drives the Discussion-mode tab
(`features.llm` — hidden when the LLM proxy is off), the STT
mic button + voice oscilloscope in both modes (`features.stt` —
hidden when `[voice.external]` is not configured), the TTS settings
drawer (`features.tts` — same condition), and any other gated
control. `features.voice_embedded` is always `false` (plan
1791998742957: there is no embedded voice mode). Operators
flip a flag, restart the server, refresh the
browser; the UI hides the section that no longer has a backend.

## Text-to-Speech (local: Piper, or Kokoro opt-in)

The Discussion view can read the LLM's replies aloud in the browser
default-output voice using a fully local ONNX TTS model. Since the
voice split (plan 1791998742957) synthesis runs in the
**standalone `nagent-voice-service` process** (CPU, no GPU required), not in
`nagent-server`; the browser POSTs to the voice service's
`/v1/audio/speech` with the JWT from `GET /api/voice/token` and just plays
the resulting WAV through Web Audio.

Two engines are available, selected by `[tts].engine` (env
`VOICE_TTS_ENGINE`):

- **`piper`** (default) — [Piper](https://github.com/rhasspy/piper)
  voices, always compiled in.
- **`kokoro`** — the [Kokoro-82M](https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX)
  engine (plan 1797500000003): one shared model + per-voice style
  vectors, noticeably more natural English. Requires the voice
  service built with `--features nagent-tts/kokoro`; when the feature
  is off, boot warns and `/v1/audio/*` stays unregistered. Kokoro is
  **not** the default yet — the benchmark gate in `docs/tts.md`
  ("Benchmark gate") must pass (EN + FR MOS listening test) before a
  default flip.

### Prerequisites

Install the `espeak-ng` C library + headers — `piper-rs` calls into it
for phonemisation — plus `libsonic` (audio time-stretching) and
`libpcaudio` (audio output backend). On Debian/Ubuntu:

```
sudo apt install espeak-ng libsonic-dev libpcaudio-dev
```

On Arch Linux:

```
sudo pacman -S espeak-ng libsonic libpcaudio
```

On Fedora:

```
sudo dnf install espeak-ng libsonic libpcaudio
```

> **Why `libsonic` + `libpcaudio`?** espeak-ng with
> `COMPILE_INTONATIONS=ON` and `USE_LIBPCAUDIO=ON` (both defaults)
> calls into libsonic for pitch / time-stretch control and into
> libpcaudio for audio output. `piper-rs` 0.2's build script bundles
> espeak-ng + libsonic via CMake but has packaging bugs where it
> forgets to relay the `-lsonic` and `-lpcaudio` link directives
> to Cargo. The build scripts of `nagent-voice-service` and
> `nagent-tts` (the latter re-emits them for its own test binaries
> whenever the `tts` or `kokoro` feature is on) re-inject both
> directives, so the link step resolves against the system
> `libsonic.so` / `libpcaudio.so` you just installed. If you want
> fully static links (no runtime deps on either), set
> `SONIC_LINK_KIND=static` and `PCAUDIO_LINK_KIND=static` at build
> time.

### Download voices

The engine discovers voices from the voice service's `[tts].model_dir`
(default `/models/piper`; env `VOICE_TTS_MODEL_DIR`). Each voice is a
`<id>.onnx` + `<id>.onnx.json` pair. The two voices used by default are:

- `en_US-lessac-medium` — natural-sounding US English female
- `fr_FR-upmc-medium` — natural-sounding French (UPMC/LIMSI)

Fetch the official Piper voice set with:

```
./scripts/download-piper-voices.sh en_US-lessac-medium fr_FR-upmc-medium
# → writes ./models/piper/en_US-lessac-medium.onnx{,.json}
#        ./models/piper/fr_FR-upmc-medium.onnx{,.json}
```

Or browse the full catalogue at
[huggingface.co/rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices/tree/main)
and drop the matching files into the voice service's `model_dir` directly.

### Configuration

`[tts]` TOML section of the **voice service** (`voice.toml`), or matching
`VOICE_TTS_*` env vars (see
[`docs/examples/voice-service.toml.example`](docs/examples/voice-service.toml.example)):

| Key | Env var | Default | Purpose |
|---|---|---|---|
| `enabled` | `VOICE_TTS_ENABLED` | `false` | Master switch. When off, `/v1/audio/*` routes are not registered and the discussion UI hides the "Read response aloud" checkbox. |
| `engine` | `VOICE_TTS_ENGINE` | `piper` | Engine selector: `piper` or `kokoro`. An unknown value fails boot with a loud error. `kokoro` also requires the `nagent-tts/kokoro` cargo feature at build time. |
| `model_dir` | `VOICE_TTS_MODEL_DIR` | `/models/piper` | Piper: directory holding `<voice>.onnx` + `<voice>.onnx.json` files. Kokoro: directory holding `onnx/model_q8f16.onnx` + `tokenizer.json` + `voices/<id>.bin` (see "Kokoro engine" below). |
| `voice_en` | `VOICE_TTS_VOICE_EN` | `en_US-lessac-medium` | English voice used when the request's `lang` is non-French. With `engine = "kokoro"` and the value left at the Piper default, it projects onto `af_heart` instead. |
| `voice_fr` | `VOICE_TTS_VOICE_FR` | `fr_FR-upmc-medium` | French voice used when the request's `lang` starts with `fr`. With `engine = "kokoro"` and the value left at the Piper default, it projects onto `ff_siwis` (the only Kokoro FR voice) instead. |
| `default_lang` | `VOICE_TTS_DEFAULT_LANG` | `en` | Language hint when the client doesn't send one. |
| `length_scale` | `VOICE_TTS_LENGTH_SCALE` | `1.0` | Piper `length_scale`; `>1.0` = slower, `<1.0` = faster. Per-request `speed` overrides this. |
| `noise_scale` | `VOICE_TTS_NOISE_SCALE` | `0.667` | Piper upstream default; controls audio variability. |
| `noise_w` | `VOICE_TTS_NOISE_W` | `0.8` | Piper upstream default; controls phoneme variability. |
| `max_input_chars` | `VOICE_TTS_MAX_INPUT_CHARS` | `2000` | Hard cap on a single `/v1/audio/speech` request body. |

Example TOML block (mirrors `docs/examples/voice-service.toml.example`):

```toml
[tts]
enabled = true
engine = "piper"
model_dir = "/models/piper"
voice_en = "en_US-lessac-medium"
voice_fr = "fr_FR-upmc-medium"
default_lang = "en"
length_scale = 1.0
max_input_chars = 2000
```

### Kokoro engine (opt-in)

Kokoro-82M is an 82M-parameter TTS model (Apache-2.0) that loads ONE
shared ONNX model and swaps per-voice 256-float style matrices —
noticeably more natural English than Piper, single French voice
(`ff_siwis`, graded B/B−). It is **opt-in** on two axes:

1. **Build time** — the voice service must be compiled with the
   `nagent-tts/kokoro` cargo feature (pulls in `ort`, the ONNX
   runtime — prebuilt binaries are downloaded at build time, no
   system ONNX dependency — and `espeak-rs` for the G2P fast path).
   Without the feature, `engine = "kokoro"` warns at boot and the
   `/v1/audio/*` routes stay unregistered.
2. **Runtime** — `[tts].engine = "kokoro"` (env `VOICE_TTS_ENGINE`).
   The default voice ids project onto the Kokoro equivalents when
   left at their Piper defaults (`af_heart` / `ff_siwis`).

```
# Build with the engine:
cargo build -p nagent-voice-service --features nagent-tts/kokoro
# or: make voice-run  (after adding the feature to the Makefile target)

# Download the model + voices (pinned revision, SHA-256 verified):
./scripts/download-kokoro-voices.sh
# → writes ./models/kokoro/onnx/model_q8f16.onnx  (~86 MB)
#          ./models/kokoro/tokenizer.json
#          ./models/kokoro/voices/{af_heart,ff_siwis}.bin

# Point the voice service at it:
VOICE_TTS_ENABLED=true VOICE_TTS_ENGINE=kokoro \
VOICE_TTS_MODEL_DIR=./models/kokoro \
./target/debug/nagent-voice-service
```

Notes:

- Kokoro's output is 24 kHz (the WAV header carries it; players and
  the browser handle the resample transparently).
- `length_scale` / `noise_scale` / `noise_w` are Piper-specific and
  ignored by Kokoro in v1 (the model's `speed` input is hardcoded to
  1.0; plumbing it through is a documented follow-up).
- Inputs over ~510 phoneme tokens are rejected with an actionable
  error (the model's context is 512 tokens; text chunking is a
  follow-up).
- The G2P fast path is espeak-ng (the same backend Piper uses); a
  misaki-rs swap is planned before the benchmark gate. Phoneme
  inventories differ slightly — characters outside the Kokoro vocab
  are dropped, and a phonemizer output that maps to nothing is an
  error.
- **Quality gate before flipping the default**: `docs/tts.md`
  ("Benchmark gate") — run `scripts/benchmark-tts.sh` against both
  engines, then a human MOS listening test on the EN + FR samples.

### HTTP endpoints (on the voice service, `Authorization: Bearer <jwt>`)

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/v1/audio/speech` | Body: `{"input": "...", "voice": "...", "lang": "...", "speed": 1.0}`. Returns `audio/wav` PCM 16-bit mono at the model's native sample rate. |
| `GET` | `/v1/audio/voices` | Lists voices discovered in `model_dir`, plus the per-language defaults. The UI calls this on boot to populate its voice selectors. |

Errors are surfaced as plain-text HTTP responses:

- `400` — empty input or input over `max_input_chars`.
- `401` — missing / invalid / expired JWT.
- `404` — unknown voice id.
- `429` — per-IP STT/TTS rate limit (`[server.rate_limits].stt_per_min` on the voice service).
- `503` — TTS disabled on the voice service, or no voices installed.

### Voice attribution & license

All Piper voices ship under **CC-BY-NC-SA** (some under MIT — the
catalogue metadata on each Hugging Face page is authoritative). The
included defaults are:

- `en_US-lessac-medium` — © Lessac (https://github.com/rhasspy/piper/blob/master/VOICES.md), CC-BY-NC-SA.
- `fr_FR-upmc-medium` — © UPMC / LIMSI, CC-BY-NC-SA.

When redistributing the binary or the voice files together, you MUST
preserve this attribution and the non-commercial clause. If you ship a
fork with a different default voice, update this section accordingly.
**Do not use Piper voices (or this binary configured to use them) in a
commercial product without picking a voice with a permissive
license.** The Chromium `Orca` offline voices bundled with modern Linux
desktops are MIT-licensed and a drop-in alternative if you need a
permissive-license TTS path; the engine abstraction in
`crates/nagent-tts` (`Synthesizer` trait) is the seam where
such a backend would slot in.

### Build & runtime impact

The Piper engine (`piper-rs`, `ort`, the espeak-ng FFI crate) is **always
compiled** into `nagent-voice-service` — there is no `tts` cargo feature
anymore. Building the voice service therefore always requires the system
dev packages: `libclang-dev`, `cmake`, `make`, `espeak-ng`,
`libsonic-dev`, `libpcaudio-dev`, `libssl-dev`, `pkg-config`.

The runtime surface follows `VOICE_TTS_ENABLED`: when `false`, the
`/v1/audio/*` routes are not registered on the voice service and the
discussion UI hides the "Read aloud" checkbox (the UI trusts
`/api/features` — no probe of the voice service; if it is down, the
error surfaces on the actual request).

## Speech-to-Text (Whisper, WebSocket)

The STT pipeline lives in `nagent-voice-service` (plan 1791998742957):
the browser opens `GET /ws?token=<jwt>` **against the voice service**
(not against `nagent-server`) and streams `AudioFrame`s; the service
runs the whisper backend (CPU `whisper-rs` by default, or a GPU flavour
chosen at build time via the `whisper-rs-*` cargo features) and answers
with `PartialTranscript` / `FinalTranscript` frames. The whisper backend
is **always compiled**; `[stt].backend = "mock"` (`VOICE_STT_BACKEND=mock`)
selects the in-process mock at runtime for smoke runs without a model.
The runtime switch is `[stt].enabled` / `VOICE_STT_ENABLED` in
`voice.toml`; when `false` the `/ws` route is not registered and the
frontend reads `stt: false` from `/api/features` (which simply mirrors
whether `[voice.external]` is configured on the main server) and
hides every STT control — the Transcript Record button + language
picker + voice oscilloscope, and the Discussion mic button +
language picker + inline voice widget. The `Ctrl+Shift+R` (Transcript)
and `Ctrl+Shift+D` (Discussion) shortcuts are gated the same way.

### Browser-side playback model

When the Discussion-mode master TTS toggle is on, the discussion UI
does two things:

- **Autoplay (streaming)** — each SSE delta is fed to a sentence
  buffer in `tts.js`. The buffer splits on `[.!?]+\s+` and
  `\n\n+`, and each completed sentence triggers one
  `POST /v1/audio/speech` round-trip. Chunks play gapless via
  Web Audio's `AudioBufferSourceNode.start(t)` with absolute
  timestamps. The user hears the first sentence while the LLM
  is still generating the rest.
- **Per-message replay** — every assistant bubble gets a small
  speaker-icon button (top-right). Clicking it fetches the *full*
  sanitised bubble text in one HTTP round-trip and plays the
  whole message as a single utterance. Useful for re-listening
  to a finished reply, or to share a specific response with
  someone at the desk.

The autoplay and replay paths share the same underlying
`TtsPlayer` (single Web Audio `AudioContext`, single voice
configuration) but use different API surfaces: `feed(delta)` /
`flush()` for streaming, `speak(fullText)` for replay.

### Markdown sanitization

Before text reaches the Piper synth pipeline, `chat.js` runs it
through `sanitizeForTts()` which strips the most common markdown
markers (`**bold**`, `` `code` ``, `[link](url)`, headers,
bullets, etc.). Without this step espeak-ng falls back to
phonemicising the raw punctuation, which makes Piper read
"astérisque" out loud for `*` and ruins the prose rhythm. The
visible bubble still renders the original markdown via `marked.parse`
+ `DOMPurify`; only the audio path gets the stripped variant.

The sanitizer is regex-based (not a full markdown parser) and
applied at SSE-delta granularity. A multi-delta construct like
`**bo` followed by `ld**` may briefly match an extra `*`
mid-stream; in practice LLM tokens are short enough that this
rarely matters, and a stray single `*` is far less audible than
the doubled form would be.
the *binary's* ability to serve TTS; the runtime knob controls
*whether it does*.

`piper-rs` depends on `ort` (ONNX Runtime) and `espeak-ng`, and the
whisper backend on `whisper.cpp` — all always compiled into the voice
service. Building it therefore requires the system dev packages
(apt: `apt install libclang-dev cmake make libespeak-ng-dev libsonic-dev
libpcaudio-dev libssl-dev pkg-config`); CI installs them before any
cargo command. Tests do **not** require Piper voices or a whisper model —
the HTTP integration tests inject a mock synthesizer and select the mock
STT backend (`stt.backend = "mock"`) at runtime, so the test harness
never touches `espeak-ng` at runtime or loads an `.onnx` / `.bin` file.

At runtime, `espeak-ng` needs its phoneme + voice tables under an
`espeak-ng-data/` directory. `main.rs` auto-detects this directory
at boot by trying, in order:

1. The bundled build output (`target/release/build/espeak-rs-sys-*/
   out/share/espeak-ng-data/`) — picked up when you run via
   `cargo run`.
2. A system-installed `espeak-ng` (`/usr/share/espeak-ng-data/` on
   Arch / Debian / Fedora) — picked up when you run from
   `cargo install` and the package is present.
3. `${PIPER_ESPEAKNG_DATA_DIRECTORY}/espeak-ng-data/` and the
   current working directory + executable directory — handled by
   `espeak-rs` itself.

Operators who install the binary into a non-standard layout can
override the auto-detect by setting `PIPER_ESPEAKNG_DATA_DIRECTORY`
explicitly in their environment.

## License

Dual-licensed under MIT or Apache-2.0, at your option. Piper voices are
not part of this license; see the "Voice attribution & license" section
above for their separate CC-BY-NC-SA terms.
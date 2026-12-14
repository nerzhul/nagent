# P1-7 — cleaner seams: shared `nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim voice image

Status: **workstreams A–C not started**; workstream D1 is **already
satisfied** — `Dockerfile.voice` has been multi-stage (builder +
`debian:trixie-slim` runtime, binary-only copy, non-root user) since
the voice split (`f94f805`), verified at both the `8aec18c` anchor and
HEAD `7d9d2eb`. Re-audited 2026-12-14. Source: roadmap `1796658886857`
§8 item **P1-7** (medium refactor backlog of §2.3): "shared
`nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim
voice image — cleaner seams for everything after", effort M. Four
independent workstreams, one plan because they share the same
"crate boundary" theme and review surface.

Goal: make the next features cheaper to build by (1) giving every
integration client one shared reqwest builder in `nagent-support`,
(2) extracting a pure `nagent-llm` crate out of `nagent-server/src/llm`,
(3) bundling the ~20 parameters of `run_tool_loop` into a
`ToolLoopCtx`, and (4) slimming the voice Docker image.

## 0. Measured today (why this plan exists)

- **HTTP clients are built ad hoc**: `GithubClient::new` /
  `ShortcutClient::new` (`nagent-github/src/client.rs:194`,
  `nagent-shortcut/src/client.rs:152`) take an injected
  `reqwest::Client`, but the construction sites are ad hoc: every
  credentials probe/builder (`credentials/github_probe.rs:166`,
  `shortcut_probe.rs:204,457,647`, `github_api.rs:1384,1395`,
  `github_accounts.rs:654`, `shortcut_api.rs:763`,
  `github_probe_repo.rs:446`), plus a bare `reqwest::Client::new()` in
  `mcp/routes.rs:202`. Six crates depend on reqwest
  (`nagent-agents`, `nagent-github`, `nagent-server`, `nagent-shortcut`,
  `nagent-support`, `nagent-voice-service`). Timeouts/pool/UA defaults
  drift between call sites.
- `nagent-support` (`src/lib.rs`; modules `bm25`, `cpu`, `cron`,
  `diagnostics`, `egress`, `jwt`, `ratelimit`, `ttl_map` —
  `diagnostics` landed with H1) already owns the **hardened
  egress client** (`egress.rs`: SSRF pre-flight, hostname allow-list,
  redirect re-check, body cap — `MAX_REDIRECTS`, `DEFAULT_MAX_BODY_BYTES`
  at `:63-73`) but has **no general REST builder**.
- **`llm/` lives inside `nagent-server`**: `llm/mod.rs:32-62` —
  `anthropic`, `client`, `context_budget`, `context_window`,
  `debug_log`, `discovered_tools`, `permission`, `privacy`, `prompt`,
  `provider`, `providers`, `proxy` (1532 lines, `chat_completions`
  at `proxy.rs:86`), `resolve`, `sse`, `tool_loop` (1877 lines,
  `run_tool_loop` at `tool_loop.rs:297` with 25 parameters through
  `:327`; call site `proxy.rs:826`), `tool_output` (P0-1; DB-free but
  reads `config::llm::LlmConfig`). No layering test exists
  (`tests/layering.rs` does not exist yet).
- **Voice image**: `Dockerfile.voice` (151 lines) already builds in two
  stages — a `rust:1.100-trixie` builder (`libclang-dev` for the
  `whisper-rs-sys` bindgen step, `cmake`+`make` for whisper.cpp) and a
  `debian:trixie-slim` runtime that copies only the binary; dev headers
  never reach the final image, and `nagent-voice-service` hard-depends
  on `whisper-rs-backend`. What remains open is the roadmap's §2.2
  note: the whisper worker pool serializes inference behind one mutex
  (`stt-core/src/whisper_backend.rs`).

## 0.1 Existing seams (verified anchors at `8aec18c`)

| Concern | Anchor |
| --- | --- |
| support crate surface | `nagent-support/src/lib.rs` module list; `egress.rs:63-190` caps + `EgressConfig` |
| reqwest call sites | injection points `nagent-github/src/client.rs:194`, `nagent-shortcut/src/client.rs:152`; ad-hoc builders in `credentials/*.rs` + `mcp/routes.rs:202` |
| llm module | `nagent-server/src/llm/mod.rs:32-62`; `proxy.rs:86` `chat_completions`; `proxy.rs:826` spawn; `tool_loop.rs:297-327` `run_tool_loop` signature |
| workspace | root `Cargo.toml` members = 11 crates under `crates/`; release profile `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes ~7 MB vendor JS |
| voice | `Dockerfile.voice:1-151` (multi-stage builder → `debian:trixie-slim` runtime); `crates/nagent-voice-service`; stateless + JWT-gated + concurrency-capped (roadmap §6) |
| tests | `crates/nagent-server/tests/` e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`, voice integration) |
| docs | `docs/architecture.md` (crate table + subsystems), `docs/llm-configuration.md` |

## 1. Workstream A — `nagent_support::rest` shared REST client

1. New module `nagent-support/src/rest.rs` + `pub mod rest;` in
   `lib.rs`: `RestConfig { timeout, connect_timeout, pool_idle,
   max_connections_per_host, user_agent, max_redirects, max_body_bytes }`
   + `rest::client(&RestConfig) -> reqwest::Client` + a
   `get_json`/`request` helper with the body cap and a JSON error
   envelope. **Two distinct clients, never merged**: `rest` is for
   operator-configured integration base URLs (GitHub/Shortcut API,
   MCP servers, probes) whose host is validated at config load;
   `egress` stays the only path for untrusted fetch (`web_fetch`, link
   preview) with SSRF pre-flight + allow-list + default deny
   (roadmap §6 fail-closed). Document the split in the module doc.
2. Migrate, in this order: `nagent-github` + `nagent-shortcut` clients
   (take the built client as today — no signature change), then the
   `credentials/*` probe builders, then `mcp/routes.rs:202`, then any
   remaining `reqwest::Client::new()` in `nagent-agents` that is *not*
   the egress path. One shared default config built once in `AppState`
   and cloned into the clients that accept one.
3. Per-integration overrides (e.g. a longer timeout for MCP) stay
   possible via `RestConfig` — do not hardcode per-site values in
   `rest.rs`.

## 2. Workstream B — extract `nagent-llm` crate

1. New crate `crates/nagent-llm` holding the provider-facing,
    DB-free modules: `provider`, `providers`, `anthropic`, `resolve`,
    `sse`, `client` (HTTP to the LLM provider), `context_budget`,
    `context_window`, `prompt`, `privacy`. **Stay in `nagent-server`**:
    `proxy.rs`, `tool_loop.rs`, `permission*`, `debug_log`,
    `discovered_tools` (they touch `AppState`, `nagent-db`, agents).
    **Decide during B1**: `tool_output.rs` (P0-1) is DB-free but reads
    `config::llm::LlmConfig` — move the config types with it or keep it
    server-side. `nagent-llm` may depend on `nagent-support` only —
    never on `nagent-db`, `nagent-agents`, or `nagent-server`.
2. Add `crates/nagent-server/tests/layering.rs` (workspace-level
   layering test): assert via `cargo metadata`-free static rules —
   parse `crates/*/Cargo.toml` dependency lists and fail if
   `nagent-llm` depends on db/agents/server crates, or if
   `nagent-agents` gains a reqwest direct dependency outside the
   egress path. Keep it cheap (toml parse, no build).
3. Mechanical move: `git mv` the modules, fix `crate::` paths, re-export
   from `llm/mod.rs` (`pub use nagent_llm::…`) so call sites change
   minimally in phase 1; a follow-up pass rewrites the call sites.
4. Decompose `chat_completions` (`proxy.rs:86`, ~600 LOC) only after
   the move: split request validation / body adaptation / SSE
   plumbing into named functions in the same file. No behavior
   change.

## 3. Workstream C — `ToolLoopCtx`

1. Introduce `pub(crate) struct ToolLoopCtx` in `tool_loop.rs`
    bundling the 25 parameters of `run_tool_loop`
    (`tool_loop.rs:297-327`): http/headers/url/body, `llm_cfg`,
    `agents`, the round limits, `tx` + `first_stream`, session/user
    ids, the secret/memory/skill sources, `permission_store`,
    `tool_perms`, `tools_router`, `discovered_tools`, `sandbox`,
    `tool_debug_log`, the `chat_messages`/`chat_tool_events` stores,
    `compact_requests`. Group with doc comments per field cluster.
2. `run_tool_loop(ctx: ToolLoopCtx)` — single call site
    (`proxy.rs:826`) constructs it. Pure mechanical refactor; the
    e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`) are the
    regression net.

## 4. Workstream D — slim voice image (D1 already satisfied; D2 open)

1. ~~Multi-stage `Dockerfile.voice` + slim runtime~~ — **already in
    place**: the image has been two-stage since the voice split
    (`rust:1.100-trixie` builder with libclang-dev/cmake/make;
    `debian:trixie-slim` runtime copying only the
    `nagent-voice-service` binary, non-root user, healthcheck). Dev
    headers never reach the final image and no model is baked in
    (`ggml-base.bin` stays an operator mount; the no-model smoke path is
    `VOICE_STT_BACKEND=mock` per the file header). Nothing to do here.
2. Optional (separate commit if it grows): whisper worker pool — the
    single-mutex serialization (`stt-core/src/whisper_backend.rs`,
    roadmap §2.2) becomes a small pool of N workers; the service stays
    stateless + JWT-gated + concurrency-capped.

## 5. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| A1 | `nagent-support::rest` + migrate github/shortcut clients + credentials probes + mcp + tests | M | none |
| C | `ToolLoopCtx` mechanical refactor | S | none |
| B1 | `nagent-llm` crate skeleton + move provider-side modules + re-exports | M | none |
| B2 | `tests/layering.rs` + move `proxy`/`tool_loop`-adjacent shared bits + decompose `chat_completions` | M | B1, C |
| ~~D1~~ | ~~multi-stage `Dockerfile.voice`~~ — already in place (see §4) | — | — |
| D2 | whisper worker pool (optional) | M | none |
| docs | `docs/architecture.md` crate table + subsystem sections updated in the same commits (AGENTS.md §5); `docs/llm-configuration.md` if module paths are referenced | S | each |

## 6. Invariants (never regress)

- `rest` must never become the untrusted-fetch path: SSRF pre-flight,
  allow-list, default-deny stay exclusively in `egress`
  (`nagent-support/src/egress.rs`); integration base URLs are
  validated at config load. No credential in any error path
  (AGENTS.md §6) — client builders must not log URLs with tokens.
- `nagent-agents` stays pure of server/db deps; the layering test
  enforces it (roadmap §2.3 "protect" list).
- Voice service stays stateless, JWT-gated, concurrency-capped
  (roadmap §6); the voice integration e2e stays green.
- Zero-warning build with **zero warnings** across all targets,
  `cargo fmt`, `clippy`, `cargo audit` clean (AGENTS.md §2); no new
  dependency without a note in the commit body (`Cargo.lock` is a
  doc surface per §5).
- e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`, blueprints,
  voice) stay green through every phase; English-only content (§1).

## 7. Open questions

1. `nagent-llm` boundary: does `discovered_tools`/`tool_search` move too,
   or stay server-side? (Recommend: stays — it needs the registry/db.)
2. One shared `reqwest::Client` in `AppState` for all integrations vs
   one per client via `rest::client`? (Recommend: per-client built
   from a shared `RestConfig`, so MCP/GitHub can diverge without
   touching the others.)
3. ~~Voice image base: debian-slim vs distroless?~~ — resolved by the
    existing image: `debian:trixie-slim` runtime (glibc >= 2.38
    requirement for the statically linked onnxruntime objects);
    distroless only revisited if size becomes a problem.
4. Is the whisper worker pool worth it before the trust-zone split
    (roadmap §7 item 4)? (Recommend: yes if the mutex is measurable in
    the voice e2e timings; otherwise defer.)

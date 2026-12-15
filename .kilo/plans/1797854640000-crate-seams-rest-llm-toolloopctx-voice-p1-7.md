# P1-7 — cleaner seams: shared `nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim voice image

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §1.2 (workstreams B + C), §4.1 (workstream A) and §3.5 (D2 whisper
> pool), 2026-12-14. This annex retains the measured state with code
> anchors, the existing-seams table, the phasing and the still-open
> questions. The full original is in the git history.
>
> **Status 2026-12-15 (pruned):** A1 (`nagent_support::rest` +
> call-site migration) landed `b3bb486`; C (`ToolLoopCtx`) landed
> `a674584`; B1 landed incrementally (`nagent-llm` crate with `sse` +
> `context_budget`, `tests/layering.rs`, `a674584`). Remaining: B2
> (full module move + `chat_completions` decomposition) and D2 (whisper
> pool, optional). The phasing table below marks the landed rows.

## Measured today (why this plan exists)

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

## Existing seams (verified anchors)

| Concern | Anchor |
| --- | --- |
| support crate surface | `nagent-support/src/lib.rs` module list; `egress.rs:63-190` caps + `EgressConfig` |
| reqwest call sites | injection points `nagent-github/src/client.rs:194`, `nagent-shortcut/src/client.rs:152`; ad-hoc builders in `credentials/*.rs` + `mcp/routes.rs:202` |
| llm module | `nagent-server/src/llm/mod.rs:32-62`; `proxy.rs:86` `chat_completions`; `proxy.rs:826` spawn; `tool_loop.rs:297-327` `run_tool_loop` signature |
| workspace | root `Cargo.toml` members = 11 crates under `crates/`; release profile `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes ~7 MB vendor JS |
| voice | `Dockerfile.voice:1-151` (multi-stage builder → `debian:trixie-slim` runtime); `crates/nagent-voice-service`; stateless + JWT-gated + concurrency-capped |
| tests | `crates/nagent-server/tests/` e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`, voice integration) |
| docs | `docs/architecture.md` (crate table + subsystems), `docs/llm-configuration.md` |

## Phasing

| Phase | Content | Effort | Depends on | Status |
| --- | --- | --- | --- | --- |
| A1 | `nagent-support::rest` + migrate github/shortcut clients + credentials probes + mcp + tests | M | none | landed `b3bb486` |
| C | `ToolLoopCtx` mechanical refactor | S | none | landed `a674584` |
| B1 | `nagent-llm` crate skeleton + move provider-side modules + re-exports | M | none | landed incrementally `a674584` (`sse` + `context_budget` + `tests/layering.rs`) |
| B2 | move the remaining provider-side modules + decompose `chat_completions` | M | B1, C | **open** |
| D2 | whisper worker pool (optional) | M | none | open |
| docs | `docs/architecture.md` crate table + subsystem sections updated in the same commits (AGENTS.md §5); `docs/llm-configuration.md` if module paths are referenced | S | each |

## Open questions (still open)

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
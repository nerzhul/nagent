# Plan — global deduplication & reorganization (software-architect review)

Status: proposed, not started.

## 1. Goal

Deduplicate the code and reorganize what should be reorganized, **without
changing any observable behavior**: same routes, same tool JSON schemas, same
error strings, same audit rows, same cargo feature flags, same config surface.
The global architecture (crate layering, capability traits, descriptor table,
BM25 router) is sound and stays; the problem is horizontal copy-paste inside
the layers, one copy per feature.

Anchor example: `resolve_registration_token`
(`crates/nagent-server/src/mcp/mod.rs:361`) is the self-declared "server-side
twin" of the agents crate's OAuth refresh logic — the duplication this plan
removes.

## 2. Baseline metrics (2026-12-01, HEAD `5a45a67` + working tree)

- 355 `.rs` files, ~125k lines total.
- `nagent-server`: 45 102 src + 19 479 tests · `nagent-agents`: 38 930 ·
  `nagent-db`: 9 690 · `nagent-github`: 4 485 · `nagent-shortcut`: 1 591 ·
  `nagent-support`: 2 803 · `nagent-tts`: 1 095 · `stt-*`: 1 632.
- 67 `impl Agent for` blocks in `nagent-agents`.
- 27 hand-built `EgressConfig { … }` construction sites.
- 14 hand-built `EncryptedSecret { nonce, ciphertext }` row conversions in
  `nagent-server/src`.
- 72 `NeedsConfirmation` mentions across ~25 agent files (confirmation policy
  is procedural per agent instead of declarative).

## 3. What is already sound — do not touch

- Crate layering: strictly top-down; `nagent-agents` has no `sqlx` / server
  dependency and reaches secrets/documents only through `SecretSource` /
  `SecretSink` / `DocumentSource`.
- `AGENT_DESCRIPTORS` + per-feature registration, the BM25 `ToolsRouter`, the
  per-round `tools=[]` projection (`docs/architecture/tool-loading.md`).
- The pure REST client crates (`nagent-github`, `nagent-shortcut`) — already
  well factored, shared by chat tools and dashboards.
- The hardened egress client itself (`nagent-support/src/egress.rs`); only its
  27 construction sites are duplicated, not the client.

## 4. Findings — six duplication hotspots

| # | Hotspot | Evidence |
| ---| --- | --- |
| D1 | OAuth `grant_type=refresh_token` round-trip implemented 5×: `nagent-agents/src/agents/mcp/agent.rs:381` (`force_refresh_oauth`), `agents/mcp/oauth.rs:60` (`refresh_oauth_tokens`), `agents/x_timeline/mod.rs:111`, `agents/shortcut/client.rs:212`, plus the server-side twin `refresh_oauth_access_token` + expiry check `resolve_registration_token` (`nagent-server/src/mcp/mod.rs:~197` and `:361`). Root cause: the server side reads the vault directly via `Db` + `CredentialsKey` instead of going through `UserContext` | grep `grant_type` / `token_expires_at` |
| D2 | Vault row → `EncryptedSecret` conversion copied 14× (`mcp/mod.rs:187`, `credentials/resolver.rs:126`, `credentials/github_api.rs`, `github_accounts.rs`, `shortcut_api.rs`, `github_probe_repo.rs`, `memories/adapter.rs`, …). Missing: `From<CredentialRow> for EncryptedSecret` + a `Vault` helper (`read_field` / `write_fields`) | grep `EncryptedSecret {` |
| D3 | `EgressConfig { … }` built by hand on 27 sites — every web agent, each of the 5 CalDAV tools with an identical `build_egress`, the probes, `mcp/*`. Missing: a builder / `EgressClient::for_agent(…)` in `nagent-support` | grep `EgressConfig {` |
| D4 | Per-tool agent boilerplate ×67, concentrated in families: GitHub 20 tools (~6.9k lines, already partly factored via `run` / `run_all` / `confirm_reason_for`), Shortcut 12, CalDAV 5, email 5. Each file re-implements `name` / `description` / `parameters_schema` / `keywords` / `requires_confirmation` / `untrusted_output` | `impl Agent for` inventory |
| D5 | Confirmation policy re-implemented per agent (72 `NeedsConfirmation` sites) instead of a declarative descriptor field | grep `NeedsConfirmation` |
| D6 | Probe endpoints share one skeleton (body → allowlist validation → audit row → network call → verdict): `credentials/caldav_probe.rs`, `github_probe.rs`, `github_probe_repo.rs`, `shortcut_probe.rs`, `email_probe.rs` ×2. Config is hand-parsed field by field: `config_file.rs` (2 474 lines) + `config/*.rs` (8.4k total) | `credentials/*probe*` |

## 5. Phases

| Phase | Work | Target files | Risk |
| --- | --- | --- | --- |
| 0 — Baseline | Green `cargo test --workspace` + zero-warning `cargo build --all-targets` as the reference; the existing tests pin the external contracts (tool schemas, routes, error strings, redaction markers) | none | none |
| 1 — Mechanical server-side dedup | `impl From<CredentialRow> for EncryptedSecret`; `Vault` helper replacing `read_vault_field` and the 13 other sites; `EgressConfig` builder / `EgressClient::for_agent(…)` absorbing the 27 sites | `credentials/*`, `memories/adapter.rs`, `mcp/mod.rs`, `mcp/oauth.rs`, web agents | low |
| 2 — Single OAuth refresh (the anchor) | One `OAuthTokenStore` trait (get/put of the token fields) + one `refresh_oauth_tokens` in `nagent-agents`; `x_timeline`, `shortcut`, `McpToolAgent` plug in closures over `ctx.secret` / `ctx.update_secret`; server-side `resolve_registration_token` + `refresh_oauth_access_token` become a thin `Db` adapter (~30 lines) over the same algorithm | `agents/mcp/{oauth,agent}.rs`, `x_timeline/mod.rs`, `shortcut/client.rs`, `nagent-server/src/mcp/mod.rs` | medium — covered by existing tests (`auth_error_detection_matches_rmcp_authrequired`, `refresh_skew_window_is_applied`, `refresh_form_never_leaks_into_debug`) |
| 3 — Agent-family factoring | Generalize GitHub's `run` / `run_all` into a `SimpleToolAgent` (or `define_tool!` macro): declarative name/description/keywords/schema/policy + invoke closure; a tool file shrinks from ~150 to ~40 lines. Families in order: caldav (5, `build_egress` ×5 → 1), email (5), shortcut (12), github (20). Confirmation policy becomes declarative (D5) | `agents/{caldav,email,shortcut,github}/*` | medium — one existing test per agent |
| 4 — Generic probes + config | One `run_probe` skeleton in `credentials/` (allowlist + audit + verdict); each probe keeps only its network call. Config: `serde(default)` + env-override macro instead of manual per-field parsing | `credentials/*probe*`, `config_file.rs`, `config/*.rs` | higher — **last**, touches documented surfaces |
| 5 — Closure | `docs/architecture.md` / README sync if any surface moved (AGENTS.md §5), clippy/audit clean, full diff review | docs | none |

Value-over-risk order: phases 1→2 first (high impact, D1–D3, almost no
behavioral surface), then 3 family by family, config (phase 4) last because it
touches documented env/TOML surfaces.

Estimated gain: −15k to −25k lines across `nagent-server` + `nagent-agents`,
tests and feature flags untouched, with the OAuth refresh and vault-access
logic present exactly once — which removes by construction the "refresh works
at invoke time but not at registration" divergence documented on
`resolve_registration_token`.

## 6. Safety rules (apply to every phase)

1. Pure refactor only: no observable behavior change (routes, tool schemas,
   error strings, audit rows, SSE frames, feature flags, config keys).
2. Per phase: `cargo fmt`, `cargo build --all-targets` with **zero warnings**,
   `cargo clippy` clean, `cargo test --workspace` green, `cargo audit`
   (AGENTS.md §2/§3). Any failing test is analyzed before moving on; code vs
   test arbitration goes to the user, never silently one-sided.
3. AGENTS.md §6: no credential ever enters a log, error string, UI line or
   test fixture during the refactor — assert against `<redacted>`.
4. No new `#[allow(...)]`; fix warnings at the source.
5. No commit without an explicit user instruction (AGENTS.md §7); each phase
   ends with the diff shown and the working tree left uncommitted.

## 7. Definition of done

- All six hotspots have a single implementation; `grep` for the old patterns
  (`EncryptedSecret {` outside `crypto.rs`, hand-built `EgressConfig {`,
  `grant_type` outside the one refresh module) returns only the canonical
  site.
- `cargo test --workspace`, clippy, build `--all-targets` zero-warning, audit:
  all green on the final tree.
- `docs/architecture.md` still matches the code (no drift introduced).

## 8. Out of scope

- Crate boundary changes, new crates, splitting the binary.
- Behavior changes, new features, new config knobs, new routes.
- Test rewrites (tests are the safety net, not the target).
- The JS/CSS/HTML under `crates/nagent-server/src/static/`.

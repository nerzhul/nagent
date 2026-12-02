# Plan — global deduplication & reorganization (software-architect review)

Status: phase 1 (D2 + D3) **landed in the working tree, uncommitted** —
analysis refreshed and dedup implemented 2026-12-01 (HEAD `558bbad`).

Result of the landed pass — **pure code diff: 33 files, +259/−301, net −42
lines** (the earlier +717/−389 figure was polluted by this plan doc and by
the user's parallel in-flight files, e.g. `credentials/shortcut_api.rs`
+293 = plan 1796166350675's `/defaults` endpoint, not this pass).
`cargo fmt` + clippy + `cargo check --all-targets` (workspace + server with
`all-agents,shortcut-agent,mcp-agent,tool-search-agent,local-exec-agent,test-util`)
zero-warning (HEAD verified fmt-clean on all touched files, so fmt added no
noise); tests: nagent-server 480 lib + all integration binaries green,
nagent-agents 496 green, all other crates green; `cargo audit` clean.
Duplication sites eliminated (HEAD → worktree): `EgressConfig {…}` literals
~21 → 0 (only the struct def / `Default` / egress's own test remain);
caldav `build_egress` 5 copies → 1; private `host_of` 3 → 0 (one
`host_of_url`); `EncryptedSecret { nonce: row.… }` literals 13 → 0;
`read_vault_field` full copy → 8-line delegation. The gross additions are
the new canonical helper bodies + doc comments in their new homes
(`egress.rs` +35, `crypto.rs` +26, `caldav/mod.rs` +19, `resolver.rs` +23,
`web_fetch.rs` +20) — moved code, not new duplication:

- D2 done: `EncryptedSecret::from_parts` / `From<&UserCredentialRow>` /
  `decrypt_row` in `credentials/crypto.rs`, silent `read_decrypted_field` in
  `credentials/resolver.rs`; all 13 former literal sites now one-liners
  (`grep 'EncryptedSecret {'` outside `crypto.rs` = 0).
- D3 done: `EgressConfig::new(…)` + `host_of_url(…)` in
  `nagent-support/src/egress.rs`; one shared `caldav::build_egress` (was ×5),
  one shared `web_fetch::web_egress_config(cfg, ua)` (web_fetch + link_preview),
  3 private `host_of` deleted; all 21 struct-literal sites migrated
  (`grep 'EgressConfig {'` outside `egress.rs` = its own test only).
- D1: MCP anchor was already unified by `551315c`; x/shortcut left deliberately.

Known pre-existing issues found while testing (fail on pristine HEAD too,
NOT caused by this pass, left for the user to arbitrate per AGENTS.md §3):
`agents::github::loopback::repo_account_resolution_tries_accounts_and_caches`
(asserts 3 loopback requests, gets 4) and the flaky
`ttl_map::tests::concurrent_inserts_do_not_panic`.

## 1. Goal

Deduplicate the code and reorganize what should be reorganized, **without
changing any observable behavior**: same routes, same tool JSON schemas, same
error strings, same audit rows, same cargo feature flags, same config surface.
The global architecture (crate layering, capability traits, descriptor table,
BM25 router) is sound and stays; the problem is horizontal copy-paste inside
the layers, one copy per feature.

## 2. Baseline metrics (refreshed 2026-12-01, HEAD `558bbad`)

- ~106k `src` lines across the 9 workspace crates (+ ~20k test lines in
  `nagent-server/tests`). `nagent-server` src ≈ 45k, `nagent-agents` ≈ 39k.
- 67 `impl Agent for` blocks in `nagent-agents`.
- 19 `EgressConfig { … }` struct-literal construction sites (25 lines
  matched, some files build it twice).
- 14 `EncryptedSecret { … }` literals in `nagent-server/src` (13 outside
  `crypto.rs` itself).
- 85 `NeedsConfirmation` mentions across the agent files.
- 3 identical private `host_of()` helpers (dictionary / weather / wikipedia).

## 3. What is already sound — do not touch

- Crate layering: strictly top-down; `nagent-agents` has no `sqlx` / server
  dependency and reaches secrets/documents only through `SecretSource` /
  `SecretSink` / `DocumentSource`.
- `AGENT_DESCRIPTORS` + per-feature registration, the BM25 `ToolsRouter`, the
  per-round `tools=[]` projection (`docs/architecture/tool-loading.md`).
- The pure REST client crates (`nagent-github`, `nagent-shortcut`).
- The hardened egress client itself (`nagent-support/src/egress.rs`); only its
  construction sites are duplicated, not the client.

## 4. Findings — duplication hotspots (status after refresh)

| # | Hotspot | Status |
| ---| --- | --- |
| D1 | OAuth `grant_type=refresh_token` round-trip. **MCP family already unified** in `551315c`: one transport core `nagent-agents/src/agents/mcp/oauth.rs` (`refresh_oauth_tokens`, `token_expires_within`) shared by invoke-time `McpToolAgent` (`agents/mcp/agent.rs`) and registration-time `resolve_registration_token` / `refresh_oauth_access_token` (`nagent-server/src/mcp/mod.rs:361`, which now delegates). Remaining copies: `x_timeline` (uses the `oauth2` crate's `exchange_refresh_token` — different transport) and `shortcut/client.rs` (env-based client creds, `client_secret` in the form body, extra `scope` field, distinct error strings pinned by `refresh_form_never_leaks_into_debug`). **Deliberately left as-is**: merging them would change error strings / auth method = observable behavior change | done (MCP) / deferred with rationale (x, shortcut) |
| D2 | Vault row → `EncryptedSecret` conversion copied 13× outside `crypto.rs` (`resolver.rs`, `github_api.rs` ×2, `github_accounts.rs`, `github_probe_repo.rs`, `shortcut_api.rs`, `routes.rs`, `memories/adapter.rs` ×2, `auth/routes.rs`, `llm/proxy.rs`, `mcp/mod.rs`). Fix: `From<&UserCredentialRow>`, `EncryptedSecret::from_parts`, `decrypt_row`, one silent `read_decrypted_field` helper | **done in this pass** |
| D3 | `EgressConfig { … }` literal on ~19 sites; 5 byte-identical `build_egress` in the caldav tools; `egress_config_for` duplicated in web_fetch/link_preview; 3 identical `host_of` helpers. Fix: `EgressConfig::new(…)` canonical constructor + `host_of_url` in `nagent-support`, one shared `caldav::build_egress`, one shared `web_fetch::web_egress_config(cfg, ua)`, migrate all literal sites | **done in this pass** |
| D4 | Per-tool agent boilerplate ×67 (github 20 / shortcut 12 / caldav 5 / email 5 …). GitHub already has `run` / `run_all` helpers | remaining — phase 3 |
| D5 | Confirmation policy procedural per agent (85 `NeedsConfirmation` sites) instead of declarative | remaining — phase 3 |
| D6 | Probe endpoints. Note: `nagent-server/src/probe.rs` already hosts the shared audit/validation helpers (`write_probe_audit_with_kind`, allowlist checks); the per-probe handlers still repeat the fetch→decrypt→validate skeleton (partly D2). Config still hand-parsed field-by-field (`config_file.rs` 2 474 lines + `config/*.rs`) | remaining — phase 4 |

## 5. Phases

| Phase | Work | Status |
| --- | --- | --- |
| 0 — Baseline | `cargo check --workspace --all-targets --all-features` green before any edit; existing tests pin the external contracts | done |
| 1 — Mechanical dedup (D2 + D3) | `EncryptedSecret` From/from_parts/decrypt_row + `read_decrypted_field` replacing 13 sites; `EgressConfig::new` + `host_of_url` in `nagent-support`; shared caldav `build_egress`; shared `web_egress_config`; migrate all struct-literal sites | **done in working tree** |
| 2 — Single OAuth refresh | MCP anchor already landed (`551315c`); x/shortcut left deliberately (different transport, see D1) | done / deferred |
| 3 — Agent-family factoring (D4 + D5) | Generalize GitHub's `run`/`run_all` into a declarative `SimpleToolAgent` / macro; families in order caldav → email → shortcut → github; confirmation policy declarative | not started |
| 4 — Probes + config (D6) | One `run_probe` skeleton in `credentials/`; serde(default) + env-override macro for config. Touches documented env/TOML surfaces → last | not started |
| 5 — Closure | `docs/architecture.md` sync if any surface moved (AGENTS.md §5), clippy/audit clean, diff review, commit only on explicit user instruction (AGENTS.md §7) | pending |

## 6. Safety rules (applied to every phase)

1. Pure refactor only: no observable behavior change (routes, tool schemas,
   error strings, audit rows, SSE frames, feature flags, config keys, UA
   strings, allowlist semantics).
2. Per phase: `cargo fmt`, `cargo build --all-targets --all-features` with
   **zero warnings**, `cargo clippy`, `cargo test --workspace`, `cargo audit`
   (AGENTS.md §2/§3). Unused imports left behind by a dedup are removed in
   the same edit — warnings are errors here.
3. AGENTS.md §6: no credential ever enters a log, error string, UI line or
   test fixture during the refactor — assert against `<redacted>`.
4. No new `#[allow(...)]`; fix warnings at the source.
5. No commit without an explicit user instruction (AGENTS.md §7); the diff is
   shown and the working tree left uncommitted.

## 7. Definition of done

- `grep 'EncryptedSecret {'` outside `crypto.rs` returns nothing;
  `grep 'EgressConfig {'` returns only the definition + `Default` impl;
  `grep 'fn host_of'` returns nothing in `nagent-agents`.
- `cargo test --workspace`, clippy, `build --all-targets --all-features`
  zero-warning, audit: all green on the final tree.
- `docs/architecture.md` still matches the code.

## 8. Out of scope

- Crate boundary changes, new crates, splitting the binary.
- Behavior changes, new features, new config knobs, new routes.
- Test rewrites (tests are the safety net, not the target).
- The JS/CSS/HTML under `crates/nagent-server/src/static/`.

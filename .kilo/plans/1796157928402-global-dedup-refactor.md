# Plan — global deduplication & reorganization (software-architect review)

Status: phases 0–2 **landed** (D1 MCP OAuth anchor in `551315c`; D2
vault-row helpers + D3 `EgressConfig::new` / `host_of_url` / shared
caldav `build_egress` / shared `web_egress_config` in `b5c10d3`,
verified in the tree: no `EncryptedSecret {` literal and no
`EgressConfig {` literal outside their defining modules). Only the
open phases below remain.

Known pre-existing test failures (fail on pristine HEAD too, NOT
caused by the landed pass, left for the user to arbitrate per
AGENTS.md §3):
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

## 2. What is already sound — do not touch

- Crate layering: strictly top-down; `nagent-agents` has no `sqlx` / server
  dependency and reaches secrets/documents only through `SecretSource` /
  `SecretSink` / `DocumentSource`.
- `AGENT_DESCRIPTORS` + per-feature registration, the BM25 `ToolsRouter`,
  the per-round `tools=[]` projection (`docs/architecture/tool-loading.md`).
- The pure REST client crates (`nagent-github`, `nagent-shortcut`).
- The hardened egress client itself (`nagent-support/src/egress.rs`).

## 3. Remaining findings — duplication hotspots

| # | Hotspot | Status |
| ---| --- | --- |
| D4 | Per-tool agent boilerplate ×67 (github 20 / shortcut 12 / caldav 5 / email 5 …). GitHub already has `run` / `run_all` helpers | remaining — phase 3 |
| D5 | Confirmation policy procedural per agent (85 `NeedsConfirmation` sites) instead of declarative | remaining — phase 3 |
| D6 | Probe endpoints. `nagent-server/src/probe.rs` already hosts the shared audit/validation helpers (`write_probe_audit_with_kind`, allowlist checks); the per-probe handlers still repeat the fetch→decrypt→validate skeleton. Config still hand-parsed field-by-field (`config_file.rs` + `config/*.rs`) | remaining — phase 4 |

(D1 OAuth refresh, D2 vault-row conversion, D3 egress construction are
done — see Status.)

## 4. Phases

| Phase | Work | Status |
| --- | --- | --- |
| 3 — Agent-family factoring (D4 + D5) | Generalize GitHub's `run`/`run_all` into a declarative `SimpleToolAgent` / macro; families in order caldav → email → shortcut → github; confirmation policy declarative | not started |
| 4 — Probes + config (D6) | One `run_probe` skeleton in `credentials/`; serde(default) + env-override macro for config. Touches documented env/TOML surfaces → last | not started |
| 5 — Closure | `docs/architecture.md` sync if any surface moved (AGENTS.md §5), clippy/audit clean, diff review, commit only on explicit user instruction (AGENTS.md §7) | pending |

## 5. Safety rules (applied to every phase)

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

## 6. Definition of done

- `cargo test --workspace`, clippy, `build --all-targets --all-features`
  zero-warning, audit: all green on the final tree.
- `docs/architecture.md` still matches the code.

## 7. Out of scope

- Crate boundary changes, new crates, splitting the binary.
- Behavior changes, new features, new config knobs, new routes.
- Test rewrites (tests are the safety net, not the target).
- The JS/CSS/HTML under `crates/nagent-server/src/static/`.

# Implementation plan — HL13 ask-your-metrics (Prometheus/VictoriaMetrics + mTLS)

Step-by-step implementation guide, written for an implementing LLM.
Follow the existing code patterns exactly, read every file referenced
below BEFORE editing it, and do not invent new patterns. All content
in English (AGENTS.md §1). JS files: ZERO comments (AGENTS.md §4).
Backlog item: consolidated plan §2.3 / §5 row 5. Decision §7 #13
RESOLVED by the owner: endpoints are PER-USER config (each user adds
their own), never a global operator config; mTLS material lives in
the per-user credentials vault.

## Goal

Let each user ask natural-language questions over THEIR OWN metrics
stack ("why is p99 latency up on api-gw?", "top 5 pods by
restarts"). The user declares their own Prometheus / VictoriaMetrics
endpoints in Settings → Integrations (exactly like they declare
their GitHub accounts or CalDAV calendar today). The agent
translates NL to PromQL, executes READ-ONLY queries against the
caller's own endpoints, and returns an interpreted answer. mTLS
client certificates are supported; cert/key material is stored
AES-256-GCM encrypted in the per-user credentials vault — never in
any config file, never echoed back.

The operator's global config keeps ONLY egress policy (host
allowlist, timeouts, caps) — no endpoint URLs, no cert material.
This mirrors how per-user MCP servers already work.

## Current state (verified 2026-12-20 — re-verify before editing)

Per-user integration catalogue (the pattern to copy):
- `crates/nagent-agents/src/services.rs`: `ServiceDef` / `FieldDef`
  / `FieldKind` (Text, Password, Url, Select, Number, Checkbox) /
  `ServiceRegistry`. `FieldDef.echo_on_edit` controls whether a
  saved value is echoed back on edit; `Password` fields are never
  echoed regardless. `ServiceDef.managed_fields` lists fields
  written out of band (never rendered/submitted by the generic
  form). `to_summary` computes `filled`/`configured` per caller.
- `crates/nagent-agents/src/github_service.rs`: `GITHUB_SERVICE` —
  the multi-account precedent. `accounts` is a JSON array blob
  `{name, token, username, scopes}` in the vault, listed in
  `managed_fields`, `echo_on_edit = false` (multi-credential blob,
  AGENTS.md §6). `default_account` names the fallback account.
- `crates/nagent-agents/src/caldav_service.rs`: `CALDAV_SERVICE` —
  the single-endpoint precedent (`url` Url field, `username`
  echo_on_edit=false, `password` Password).
- `crates/nagent-server/src/app.rs:509-523`: `static SERVICES:
  &[ServiceDef]` with one `#[cfg(feature = "...")]`-gated element
  per service, then `ServiceRegistry::new(SERVICES).into_arc()`.
- `crates/nagent-server/src/credentials/github_accounts.rs`: the
  dedicated management routes precedent —
  `GET /api/integrations/github/accounts` (token-free list, :270),
  `POST .../accounts` (add/update one, :318),
  `DELETE .../accounts/{name}` (:475). A multi-credential blob is
  managed ONLY through such dedicated routes, never through the
  generic credentials PUT.
- `crates/nagent-server/src/static/integrations.js` (1732 lines):
  the integrations UI. Per-service custom sections are attached by
  dedicated functions (`attachCalDavDiscover` :678,
  `attachGithubReposPickerButton` :891); the GitHub accounts
  section uses `GITHUB_ACCOUNTS_PATH =
  "/api/integrations/github/accounts"` (:914). Mirror this for the
  metrics endpoints section.
- Agent-side vault reading: `crates/nagent-agents/src/agents/github/accounts.rs`
  — `vault_account_defs(ctx, cfg)` (:66) reads
  `ctx.secret("github", "accounts")`, `vault_default_account` (:84),
  `all_accounts` (:99), `resolve_account` (:129).

Per-user endpoints + operator egress policy (the MCP precedent):
- `crates/nagent-agents/src/agents/mcp/agent.rs:236-330`:
  `resolve_endpoint` returns `(cache_key, url, token, allowlist)`;
  the effective allowlist is the global `[agents.mcp].allowlist`
  UNION the per-server `host_allowlist` (:249-250); FAIL-CLOSED at
  :278-281 — when the operator allowlist is empty and
  `allow_public` is false, per-user servers are refused outright.
  Per-user rows are re-checked at call time, not only at save time
  (:486).
- `crates/nagent-agents/src/agents/mcp/client.rs:137-167`:
  `build_http_client` with a fail-closed redirect policy.
- Per-user MCP servers are rows in `crates/nagent-db/src/mcp_servers.rs`
  (alternative storage pattern — a DB table; this plan uses the
  vault-blob pattern instead, see Step 2).

Egress / HTTP layer:
- `crates/nagent-support/src/egress.rs`: `EgressClient` wraps a
  `reqwest::Client` built once (timeout, redirect policy, TLS
  defaults), `EgressConfig` behind an Arc, circuit breaker, DNS
  pinning, host allowlist via `host_matches_allowlist`. NO custom
  CA and NO client identity (mTLS) support today — Step 5 extends
  that builder. `EgressClient`'s `Debug` prints
  `"<reqwest::Client>"` — keep it that way.
- Agent pattern: `agent_descriptor!` macro (see
  `agents/github/review_pr.rs`), `confirm:` clause, feature gate
  like `github-agent` (workspace `Cargo.toml` + cfg-gated
  registration in `agents.rs` + the `SERVICES` array in `app.rs`),
  response caps (`cap_text` pattern).
- Prometheus HTTP API: `GET /api/v1/query?query=<promql>`
  (instant) and `GET /api/v1/query_range` (range).
  VictoriaMetrics exposes the same endpoints. Read-only by design;
  the agent must only ever issue GETs.

## Invariants (never regress)

- PER-USER config only: endpoint URLs and mTLS material are stored
  per user in the credentials vault. The operator config file holds
  NO endpoint URLs and NO cert material — only egress policy.
- Cert/key material NEVER in logs, errors, Debug output, or UI
  (AGENTS.md §6). The `endpoints` blob is a multi-credential field:
  `echo_on_edit = false`, managed only through dedicated routes,
  exactly like GitHub's `accounts`.
- Read-only: the agent issues GET requests only. No
  `/api/v1/admin/*`, no deletes, no writes — enforce by construction
  (only GET helpers exist) and by test.
- Egress fail-closed, MCP-style: at query time the endpoint host
  must pass the effective allowlist (operator allowlist UNION
  per-endpoint `host_allowlist`); when the operator allowlist is
  empty and `allow_public` is false, per-user endpoints are
  refused. Re-check at call time, not only at save time.
- Existing egress behavior unchanged for all other consumers
  (web_fetch, webhooks, MCP, etc.) — additive builder options only.
- One user can never read another user's endpoints or certs: every
  vault read goes through the caller's `UserContext`.

## Step 1 — Read first (no edits)

Read end to end: `crates/nagent-agents/src/services.rs`,
`github_service.rs`, `caldav_service.rs`;
`crates/nagent-server/src/app.rs` (the `SERVICES` array area);
`crates/nagent-server/src/credentials/github_accounts.rs`;
`crates/nagent-agents/src/agents/github/accounts.rs`;
`crates/nagent-agents/src/agents/mcp/agent.rs` (:236-330) and
`agents/mcp/client.rs` (:137-167);
`crates/nagent-support/src/egress.rs`;
`crates/nagent-server/src/static/integrations.js` (the GitHub
accounts section around :914 and one `attach*` function);
`crates/nagent-agents/src/agents.rs` (the `UserContext::secret`
area and cfg-gated agent registration);
`agents/github/review_pr.rs` (descriptor pattern). Check the
workspace `Cargo.toml` for the active reqwest TLS backend
(native-tls vs rustls) — Step 5 depends on it.

Acceptance: you can explain (a) how a `ServiceDef` reaches the UI,
(b) how the GitHub `accounts` blob is written/read without ever
echoing tokens, (c) how MCP combines operator allowlist with
per-user server hosts fail-closed.

## Step 2 — per-user `metrics` integration in the catalogue

Files: `crates/nagent-agents/src/metrics_service.rs` (new),
`crates/nagent-agents/src/lib.rs` (module export, mirror how
`github_service` is exported), `crates/nagent-server/src/app.rs`
(`SERVICES` array).

Changes:
- New `METRICS_SERVICE: ServiceDef` mirroring `GITHUB_SERVICE`:
  - id `"metrics"`, display name `"Metrics (Prometheus / VictoriaMetrics)"`.
  - `base_url` (Url, required) — the default endpoint base URL,
    e.g. `https://victoria.example.com:8428`. Echoed on edit.
  - `default_endpoint` (Text, optional) — name of the endpoint
    used when a tool call names no endpoint. Echoed on edit.
  - `endpoints` (Text, optional, `managed_fields`,
    `echo_on_edit = false`) — JSON array of
    `{name, base_url, host_allowlist, client_cert, client_key, ca_cert}`
    entries holding the EXTRA named endpoints. Multi-credential
    blob (contains key material): managed ONLY through the
    dedicated routes of Step 3, never through the generic
    credentials PUT, never echoed. Cap the array length with the
    operator `max_endpoints` policy (Step 4).
- Register in `app.rs` `SERVICES` behind the new cargo feature
  (same `#[cfg(feature = ...)]` element style as the others).
- Unit test mirroring `github_service.rs`'s test: even when
  `to_summary` is handed the decrypted plaintext map, the
  `endpoints` field must serialize with `value: None` and no cert
  material may appear anywhere in the summary JSON.

Acceptance: `cargo build -p nagent-agents -p nagent-server` zero
warnings; the new service appears in `GET /api/integrations` for a
logged-in user when the feature is on; the never-echo test passes.

## Step 3 — dedicated endpoint-management routes + UI section

Files: `crates/nagent-server/src/credentials/metrics_endpoints.rs`
(new, mirror `github_accounts.rs`), route registration wherever
`github_accounts` routes are registered (find it:
`grep -rn "github_accounts" crates/nagent-server/src --include="*.rs"`),
`crates/nagent-server/src/static/integrations.js`.

Changes:
- `GET /api/integrations/metrics/endpoints` — token-free list
  (names + base_url + which cert fields are set, NEVER the
  material), mirroring the GitHub list handler (:270).
- `POST /api/integrations/metrics/endpoints` — add or update one
  named endpoint `{name, base_url, host_allowlist, client_cert?,
  client_key?, ca_cert?}`, mirroring the GitHub POST (:318).
  Validate: name non-empty and unique-ish (update semantics),
  base_url http(s), array cap = operator `max_endpoints`. On
  update, omitted cert fields PRESERVE the saved value (same
  semantics as the GitHub accounts POST — read it carefully).
- `DELETE /api/integrations/metrics/endpoints/{name}` (:475
  mirror).
- All vault writes go through the caller's `UserContext` under
  service `"metrics"`, field `"endpoints"` (read-modify-write the
  JSON blob like `github_accounts.rs` does).
- UI: in `integrations.js`, add a metrics endpoints section
  mirroring the GitHub accounts section (`GITHUB_ACCOUNTS_PATH`
  area, :914): list existing endpoints, add/edit form with
  base_url + optional PEM textareas for client_cert/client_key/
  ca_cert (password-style inputs, never re-filled on edit),
  delete button. ZERO comments in the JS.
- Audit rows: mirror whatever `github_accounts.rs` writes to
  `auth_events` (kind/target_service/outcome only, no material).

Acceptance: with two browser users A and B, A's endpoints are
invisible to B; adding an endpoint with a client key then editing
it without re-pasting the key preserves the key; the key never
appears in any GET response, log line, or error message;
`deno check` on the modified JS.

## Step 4 — operator policy config `[agents.metrics]` (policy ONLY)

Files: wherever `[agents.mcp]` is parsed (find it:
`grep -rn "agents.mcp" crates/nagent-server/src/config --include="*.rs"`),
mirror that section.

Changes:
- New `MetricsAgentConfig` parsed from `[agents.metrics]` TOML:
  - `allowlist: Vec<String>` — operator-controlled host allowlist.
  - `allow_public: bool` — default false.
  - `max_endpoints: usize` — per-user cap on the `endpoints`
    blob (default 8, like GitHub's `max_accounts`).
  - timeouts and `max_response_bytes` caps (mirror
    `[agents.mcp]` / `WebFetchAgentConfig` fields).
- NO endpoint URLs, NO cert material, NO per-user data in this
  section. If you find yourself adding a URL field here, stop —
  that is the design this plan explicitly rejects.
- Validation: fail-closed posture documented — empty allowlist +
  `allow_public = false` means per-user endpoints are refused at
  query time (Step 6), same as MCP.

Acceptance: a TOML snippet parses; `cargo build -p nagent-server`
zero warnings; the config struct contains no URL/cert fields
(reviewers should be able to see that at a glance).

## Step 5 — egress: custom CA + client identity (mTLS)

Files: `crates/nagent-support/src/egress.rs` (and its
`EgressConfig` if the builder options live there).

Changes:
- Extend the reqwest builder construction with OPTIONAL per-client
  TLS material: `add_root_certificate` (custom CA) and client
  identity. Backend-specific:
  - native-tls: `reqwest::Identity::from_pem` (cert+key PEM) or
    `from_pkcs12`.
  - rustls: `reqwest::Identity::from_pem` — verify against the
    locked reqwest version in `Cargo.lock` and use the API that
    version actually exposes.
- The material is passed in as PEM bytes/strings by the CALLER
  (Step 6 reads them from the caller's vault); `EgressClient`
  itself never touches the vault and never logs the material.
  Keep `Debug = "<reqwest::Client>"`.
- Additive only: existing constructors keep working with no TLS
  material (all current callers unaffected).

Acceptance: `cargo build -p nagent-support` zero warnings; existing
egress tests still pass; a new unit test shows a client built WITH
a (test) CA cert and client identity constructs successfully, and
one with garbage PEM fails with an error that does NOT contain the
PEM.

## Step 6 — the `query_metrics` agent

Files: `crates/nagent-agents/src/agents/metrics.rs` (new),
registration in `crates/nagent-agents/src/agents.rs`, workspace
`Cargo.toml` feature gate (mirror `github-agent`).

Changes:
- Vault reading, mirroring `agents/github/accounts.rs`:
  - `vault_endpoint_defs(ctx, cfg)` reads
    `ctx.secret("metrics", "endpoints")` and parses the JSON blob.
  - The default endpoint is built from
    `ctx.secret("metrics", "base_url")`; `default_endpoint` names
    the fallback when a call names no endpoint.
- New descriptor agent `query_metrics` via `agent_descriptor!`:
  - Args: `query` (PromQL string, required), `endpoint` (name,
    optional), optional `time` / `start` / `end` / `step` for
    range queries.
  - `confirm:` level — check what `web_fetch` uses and mirror it
    (read-only but hits external infrastructure).
  - Description tells the LLM: translate the user's question to
    PromQL, prefer `query_range` for "over time" questions, never
    invent metric names — list available metrics first via
    `GET /api/v1/label/__name__/values` when unsure.
- Endpoint resolution + egress policy, MIRRORING MCP
  `resolve_endpoint` (`agents/mcp/agent.rs:236-330`):
  - effective allowlist = operator `[agents.metrics].allowlist`
    UNION the endpoint's own `host_allowlist`;
  - fail-closed: operator allowlist empty && !allow_public →
    refuse with a clear error (same posture as MCP :278-281);
  - re-check the host at call time via `host_matches_allowlist`,
    not only at save time;
  - build the `EgressClient` with the endpoint's vault-sourced
    TLS material (Step 5); missing cert when the endpoint
    references one = clear error naming the endpoint, never the
    material.
- Execution: GET `<base_url>/api/v1/query` (or `query_range`),
  GET only, PromQL URL-encoded. Response: cap the body
  (`cap_text` pattern), parse the Prometheus JSON envelope
  (`status`, `data.resultType`, `data.result`), return a compact
  textual summary for the LLM (top-N series by value, not the raw
  JSON dump). Non-2xx → error with status only.
- Registration: cfg-gated on the new cargo feature, mirroring how
  `github-agent` is registered (agent registration + `SERVICES`
  array + routes).

Acceptance: `cargo build --all-features` zero warnings; descriptor
table test updated (`descriptor_table_tests.rs`) and green; unit
tests: (a) PromQL is URL-encoded correctly, (b) only GET is ever
issued (mock server asserting method), (c) missing vault cert
produces an error without cert material, (d) response cap
truncates a huge result, (e) fail-closed: empty operator
allowlist + allow_public=false refuses the query, (f) user A
cannot query user B's endpoint (wrong-user vault read returns
nothing).

## Step 7 — tests, docs, plan bookkeeping

- `cargo fmt`, `cargo build --all-targets --all-features` zero
  warnings, `cargo clippy`, `cargo audit` (AGENTS.md §2).
- Full test suite: `cargo test -p nagent-agents -p nagent-support
  -p nagent-server` (DB-backed tests need `NAGENT_TEST_PG_URL` —
  see repo docs). Add an e2e mirroring
  `crates/nagent-server/tests/github_accounts_e2e.rs` for the
  metrics endpoints routes (two users, isolation, never-echo).
- Docs sync (AGENTS.md §5): add `docs/integrations/metrics.md`
  mirroring `docs/integrations/github.md` / `caldav.md` —
  per-user setup (Settings → Integrations → Metrics), the
  endpoints section, mTLS PEM fields, and the operator
  `[agents.metrics]` policy section (documented wherever
  `[agents.mcp]` is documented:
  `grep -rn "agents.mcp" docs/ README.md docs/examples/`).
  Record the §7 #13 decision: per-user vault, operator keeps
  egress policy only.
- Update the consolidated plan: remove backlog row 5 and the §2.3
  HL13 bullet per the backlog-only convention; mark §7 #13
  resolved with the decision taken; mention doc updates in the
  commit body.

## Out of scope

- Operator-provisioned global endpoints — deliberately rejected by
  the owner: endpoints are per-user config only.
- LogQL / Loki (a follow-up plan).
- Alertmanager or any write API.
- A dedicated UI page beyond the integrations section — the agent
  is usable from chat today.
- Auto-discovery of endpoints — endpoints are explicit per-user
  config.
- DB-table storage for endpoints (the MCP `mcp_servers.rs`
  pattern) — the vault-blob pattern was chosen to reuse the
  integrations UI and vault encryption; revisit only if the blob
  proves unwieldy.

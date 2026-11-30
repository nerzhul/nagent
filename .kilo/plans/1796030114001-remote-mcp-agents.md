# Remote sandbox execution via MCP servers — agents as remote tools

Status: **Phases 1 + 2 implemented** (2026-11-30, uncommitted on
`main`). Protocol client: the official **`rmcp = "=0.15.0"` SDK**
(modelcontextprotocol rust-sdk) with
`client` + `transport-streamable-http-client-reqwest`, riding the
workspace's existing reqwest 0.12 stack via
`StreamableHttpClientTransport::with_client(hardened_egress_client,
…)` — pinned to 0.15 because rmcp ≥ 0.16 moved to reqwest 0.13
(double HTTP stack + ring/aws-lc provider conflict); rmcp 0.x
client-only builds are broken upstream, so default features stay
on. Phase 1: `agents/mcp/{mod,client,agent}.rs` in nagent-agents +
`[agents.mcp]` config (TOML/env) + boot registration in
`app.rs`. Phase 2: migration `0016_mcp_servers`, `nagent-db`
`mcp_servers` repo, `/v1/mcp/servers*` CRUD+probe routes
(`mcp/routes.rs`), vault token as `mcp_<name>.access_token`,
dedicated **Settings → MCP** tab (`static/mcp-settings.js`,
document-level event delegation — the section lives in
`#app-shell-template` and is cloned after `/api/me`, which is why the
first integrations-embedded version silently fell back to a native
form submit; URL-first add flow with host-derived name).
Docs synced: `docs/integrations/mcp.md`,
`docs/architecture.md` §1.1/§1.3/§2.4/§2.6/§3.1, README, `examples/mcp.toml`,
`docs/examples/config.toml.example`. Phase 2b (per-user OAuth, the
Shortcut-blog flow): `mcp/oauth.rs` (RFC 9728 PRM → RFC 8414 AS
metadata → RFC 7591 DCR → PKCE start/callback at
`/api/auth/mcp/:name/start` + `/api/auth/mcp/callback`), vault fields
`oauth_client_id`/`oauth_client_secret`/`oauth_token_endpoint`/
`refresh_token`, agent-side refresh (proactive on `token_expires_at`,
reactive once on 401), Settings → MCP tab with auth=oauth option +
auto-redirect + `?mcp_connected=` banner. Discovery order fixed after
live testing against mcp.shortcut.com: `WWW-Authenticate:
resource_metadata` hint (401 on the MCP endpoint) first, then RFC
9728 well-known PRM; each AS host advertised by the PRM is allowlisted
for the metadata fetch (multi-host AS like shortcut.com works). DCR
sends `application_type: "native"` + PRM scopes per MCP spec
2026-07-28 (a `web` default is what made Shortcut's AS answer 400);
DCR rejections now surface the AS error body truncated. Redirect URI
= `<public_url>/api/auth/mcp/callback` where `<public_url>` is
`[auth].public_url` when it is an absolute http(s) URL, else derived
per request from `X-Forwarded-Proto` / `X-Forwarded-Host` / `Host`
(fixes the AS 400 `redirect_uris: should be a valid url` when
public_url is unset — the value used to be the relative path
`/api/auth/mcp/callback`); `/start` and `/callback` resolve it
identically so authorize and token exchange always match; boot logs a
warn when the configured value is unusable. Per-user MCP servers are
**enabled by default** (`enabled` absent on POST → true, absent on
PUT → keep stored); `enabled = false` unregisters the server's
`mcp_<name>_*` agents (out of `/v1/agents`, the BM25 router and the
LLM tool surface) without deleting the row — the MCP tab has an
Enable/Disable toggle (PUT) and the probe still works while disabled.
The OAuth callback only re-registers tools when the row is enabled.
The native `shortcut_*` chat agent is now **out of `all-agents`**
(split into `shortcut-api`, kept in `all-agents`, for the vault
service + probes + OAuth connect + the pure-API Stories dashboard
`/api/integrations/shortcut/stories*`; and opt-in `shortcut-agent`
for the chat tools) so the MCP server is the default Shortcut surface
in chat while the Stories view stays fully functional. Tool-routing
hardening after live testing: the BM25 router now indexes agent NAMES
(`_` split into spaces) in addition to description+keywords, so a
query like "shortcut stories" matches every `mcp_shortcut_*` tool even
when the remote description omits the server name; and the tool loop's
`unknown agent` reply lists up to 3 similar registered names (stale
`shortcut_list_stories` → suggests `mcp_shortcut_list_stories`) so the
LLM self-corrects. The prompt's shortcut-language block now names both
`mcp_shortcut_create_story` and the native tool. Name-collision
hardening: per-user server names whose sanitised slug collides with an
operator `[agents.mcp].servers[]` name or another of the caller's rows
are rejected with 409 at the CRUD layer (`check_name_not_reserved`,
covers `foo-bar` vs `foo_bar`), and `register_with_endpoint` skips+warns
when an agent name is already owned by another server (sanitisation or
96-char-truncation collisions within one server) instead of pushing a
shadowed duplicate. e2e `mcp_server_name_collisions_are_rejected`.
Restart hardening: per-user MCP servers are re-registered at boot
(`mcp::register_user_servers_at_boot` from `app::build_app`, enabled
rows across all users, vault token read via the same
row → `EncryptedSecret` → `decrypt` path as `CredentialResolver`),
so a restart no longer drops the `mcp_<name>_*` agents — previously
the LLM got `unknown agent: mcp_shortcut_list_stories` after a
restart because only operator `[agents.mcp].servers[]` were probed
at boot. e2e `per_user_servers_are_reregistered_at_boot` (mock MCP
over a raw TcpListener). Strict-schema hardening: `McpToolAgent::invoke`
now sanitizes the LLM arguments against the remote `inputSchema`
(`sanitize_args` in `agents/mcp/agent.rs`) — undeclared properties are
dropped (recursively into nested objects/arrays, kept when
`additionalProperties` is `true`/a subschema), so a strict server
(`additionalProperties: false`, e.g. Shortcut rejecting a
hallucinated `query` on `list_stories`) no longer fails the whole
call. Unit tests cover the strict/lenient/nested/array cases.
Phase 3 open.

Known accepted risks: RUSTSEC-2026-0189 (rmcp *server* transport DNS
rebinding — unused, client-only + our egress SSRF layer) and
RUSTSEC-2026-0462 (rmcp client unbounded body buffering — no 0.x fix;
pinned to =0.15.0 for reqwest 0.12; compensated by allowlisted
endpoints + timeouts + post-parse byte caps + untrusted fencing) are
ignored with rationale in `.cargo/audit.toml`; `cargo audit` exits 0. Companion to
the residual chat plan `1791464974103` (unrelated scope — that one
is chat-surface work; this one is the execution layer).

Goal: stop assuming the single `nagent-server` binary does all the
work locally. Let the chat LLM call **remote agents** exposed as MCP
(Model Context Protocol) servers, including a remote code-execution
sandbox, without changing the tool loop, the permission flow, or the
LLM-facing surface.

## 0. Verdict: MCP as a client, nagent stays the orchestrator

`nagent-server` already runs the tool loop against an upstream LLM
(`docs/architecture.md` §3), so the correct role for MCP is **MCP
client**: connect to remote MCP servers and project their tools into
the existing `AgentRegistry` as `Arc<dyn Agent>` impls. The mapping
is 1:1 with the `Agent` trait
(`crates/nagent-agents/src/agents.rs`):

| MCP concept | `Agent` trait method |
| --- | --- |
| `tools/list` → name / description / inputSchema | `name()` / `description()` / `parameters_schema()` |
| `tools/call` | `invoke(ctx, args) -> Result<String, AgentError>` |
| tool annotations `destructiveHint` / `openWorldHint` / `readOnlyHint` | `requires_confirmation()` → `ConfirmationDecision` |
| remote content by definition | `untrusted_output() = true` (injection fence, §3.5) |

Everything downstream then works unchanged: the BM25 tool router
(`tools_router.rs`), the per-session approval flow
(`PermissionStore`, §3.4.1), `GET /v1/agents`, and
`POST /v1/agents/:name/invoke`. Dynamic registration already has its
hook: `AgentRegistry::push_agent_boxed` (the same one `read_document`
uses) — MCP tools are appended after the static `AGENT_DESCRIPTORS`
walk.

Two deliberate MCP limits:

- MCP knows nothing of our approval flow — fine, confirmation happens
  **locally before** `invoke`, the remote server never sees it.
- Per-user vault secrets are **never forwarded** to an MCP server.
  Only the arguments the LLM emitted travel over the wire. A remote
  agent that needs a credential must receive it as an explicit tool
  argument (the LLM's responsibility) or hold its own.

The "remote sandbox" use case is then just one registered MCP server
exposing e.g. a `run`/`execute` tool: it surfaces as
`mcp_<server>_run`, always confirm-on-call, untrusted output, output
byte caps, per-call timeout.

Alternatives considered and rejected for v1: nagent-to-nagent
federation over our own `POST /v1/agents/:name/invoke` (simpler, zero
deps, but no ecosystem — keep as a possible later special transport);
a custom gRPC/JSON protocol (reinvents MCP); the `rmcp` SDK (heavy —
the crate's posture is hand-rolled, cf. the hand-rolled BM25, so v1
hand-rolls the streamable-HTTP subset over the existing egress
client).

## 1. Phase 1 — MCP client + operator-level server registration

1. **New module** `crates/nagent-agents/src/agents/mcp/` behind cargo
   feature `mcp-agent`:
   - `client.rs` — minimal JSON-RPC 2.0 client over `EgressClient`
     (`nagent-support/src/egress.rs`): `initialize` → cached
     `tools/list` → `tools/call`. Transport: **streamable HTTP only**
     (POST + `Accept: application/json, text/event-stream`; stdio is
     local-only and the legacy SSE transport is deprecated — both out
     of scope for v1). Notifications from the server are read and
     discarded in v1. Schema cache in a `TtlMap` (moka-backed,
     `nagent-support`), refreshed lazily on TTL expiry or on a
     JSON-RPC error suggesting a schema change — **never a blocking
     call at boot**.
   - `agent.rs` — `McpToolAgent` implements `Agent`: name
     `mcp_<server>_<tool>` (collision-proof prefix), schema passed
     through with a size cap, `tools/call` `isError: true` →
     `AgentError::AgentFailed`, annotations → `requires_confirmation`
     (`destructiveHint`/`openWorldHint` → `NeedsConfirmation`;
     `readOnlyHint` + no hints → no confirmation), `untrusted_output`
     always `true`.
2. **Config**: `McpAgentConfig` in `crates/nagent-agents/src/config.rs`
   + `AgentConfigs.mcp`, TOML/env parsing in
   `nagent-server/src/config/agents.rs`:
   ```toml
   [agents.mcp]
   servers = [
     { name = "sandbox", url = "https://mcp.example.internal/",
       auth = "bearer", token_env = "MCP_SANDBOX_TOKEN",
       tool_allowlist = ["run", "read_file"],
       host_allowlist = ["mcp.example.internal"],
       timeout_secs = 30, max_output_bytes = 65536 },
   ]
   ```
   Every server URL passes `EgressClient::validate` (SSRF pre-flight,
   DNS-rebinding mitigation) **and** the per-server `host_allowlist`
   — fail-closed, same posture as the IMAP/SMTP/GitHub allowlists.
   The bearer token comes from an env var (operator secret), is sent
   only in the `Authorization` header, and must never appear in an
   error path (AGENTS.md §6 redaction rule).
3. **Registration**: after `AgentRegistry::from_config`, the server
   builds one `McpToolAgent` per discovered tool of each configured
   server and appends them via `push_agent_boxed`. A server that is
   unreachable at boot logs a `warn` and contributes zero agents —
   discovery retries lazily on first `tools_schema()`/invoke.

## 2. Phase 2 — per-user MCP server registry ("on enregistre les serveurs MCP")

Two registration levels, mirroring credentials/services:

- **Operator level (Phase 1)** — TOML, trusted servers shared by all
  users.
- **Per-user level (Phase 2)** — migration
  `0016_mcp_servers.{up,down}.sql`, table
  `mcp_servers(user_id, name, url, auth_kind, enabled, tool_allowlist,
  created_at, UNIQUE(user_id, name))`; the bearer token lives in the
  credentials vault as service `mcp_<name>` field `access_token`
  (`echo_on_edit = false`). Routes:
  `GET/POST/PUT/DELETE /v1/mcp/servers`,
  `POST /v1/mcp/servers/:name/probe` (runs `initialize` + `tools/list`
  and returns the selectable tool list — same probe pattern as
  caldav/email/github), audit rows `mcp_probe_<outcome>` /
  `mcp_server_<create|update|delete>_ok` (never the token). Integrations
  UI: a dynamic "MCP servers" section next to the static `ServiceDef`s.
  Per-user servers are resolved at request time: the registry keeps a
  per-server factory, and `UserContext.user_id` selects the
  user-scoped config — the `Agent` impl reads the vault token through
  `ctx.secret("mcp_<name>", "access_token")` so the token is injected
  per call and redacted per §6.

## 3. Phase 3 — polish

- Persistent schema cache (reuse the `github_cache` L2 pattern).
- MCP progress notifications (`notifications/progress`) forwarded as
  SSE frames in the chat stream.
- Periodic health-check per server + simple circuit breaker
  (N consecutive failures → agent returns a recoverable error, no
  hammering).
- Optional "nagent remote" transport: a peer nagent exposing
  `/v1/agents/:name/invoke` registered as an MCP-shaped server.

## 4. Security decisions (locked)

- **SSRF**: MCP URL validated through the hardened egress client on
  every call (redirect hops re-validated), plus operator allowlist.
  Test: `169.254.169.254` refused.
- **Injection**: remote tool descriptions are untrusted input — size
  cap on `tools/list` payload, all outputs fenced (§3.5), names
  sanitised to `[a-z0-9_]` after the `mcp_<server>_` prefix.
- **Secrets**: tokens in headers only, never in URLs, logs, error
  strings, or audit rows (§6); vault secrets never proxied to the MCP
  server.
- **Blast radius**: remote tools get per-call timeout + output byte
  cap; destructive-annotated tools always surface the approval card;
  a per-server `tool_allowlist` is the allowlist-first bypass (an
  unlisted tool is not registered at all).
- **Confirmation**: unchanged — the tool loop consults
  `requires_confirmation` before `invoke`, so a remote sandbox `run`
  always needs a user click unless the user picked "always for this
  session" (and the tool didn't opt out via `allow_session_override`).

## 5. Doc surfaces to sync in the same commits (AGENTS.md §5)

- `docs/architecture.md` §2 (new agent family + §2.7-style note),
  §3.1 (router sees `mcp_*` tools), §1.1 (new `/v1/mcp/servers`
  routes in Phase 2).
- `docs/integrations/mcp.md` — operator + per-user guide (new).
- `README.md` — config table entry for `[agents.mcp]` / `MCP_*`,
  API section entries for the Phase 2 routes.
- `docs/examples/config.toml.example` (+ any per-integration example
  TOML, e.g. `examples/mcp.toml`).
- `docs/llm-configuration.md` if tool-surface notes live there.

## 6. Validation

- Unit tests in `agents/mcp/` against an in-process axum mock MCP
  server: handshake, `tools/list` caching (TTL), `tools/call` happy
  path, `isError` mapping, annotation → confirmation mapping.
- Integration test (`crates/nagent-server/tests/`): configured server
  → `GET /v1/agents` lists `mcp_<server>_<tool>`; direct
  `POST /v1/agents/mcp_sandbox_run/invoke` round-trips through the
  registry.
- Collision test: a remote tool named `web_fetch` registers as
  `mcp_<server>_web_fetch`, local `web_fetch` untouched.
- SSRF test: server URL pointing at `169.254.169.254` /
  `127.0.0.1` refused before any packet leaves.
- Redaction test: a 401 from the MCP server with the token echoed in
  the body never surfaces the token in the `AgentError` string.
- Per AGENTS.md §2/§3, every commit: `cargo fmt --all`,
  `cargo build --all-targets --all-features` (zero warnings),
  `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test --all`, `cargo audit`; doc grep per §5:
  `rg -n "agents.mcp|mcp_servers|/v1/mcp/servers" docs/ README.md examples/`
  hits only in the expected surfaces.

## 7. Suggested commit order

1. `feat(agents): MCP streamable-HTTP client + McpToolAgent over the Agent trait` (Phase 1, module + unit tests)
2. `feat(config): [agents.mcp] operator-level MCP server registration` (config + wiring + `docs/integrations/mcp.md` + architecture/examples/README sync)
3. `feat(mcp): per-user MCP server registry (migration 0016 + vault + CRUD/probe routes + integrations UI)`
4. Phase 3 items, one commit each.

## 8. Open questions for the user

- Hand-rolled client (v1 proposal) vs `rmcp` SDK — hand-rolled matches
  the crate posture, `rmcp` is less code to maintain.
- Should per-user MCP servers be allowed at all in v1, or operator-only
  until Phase 2 is reviewed?
- For the remote sandbox specifically: do we want a curated
  `tool_allowlist` by default (e.g. only `run` + `read_file`), or
  register everything the server exposes behind confirmation?

# Remote MCP servers (`mcp_*`) — remote sandbox execution

The `mcp-agent` cargo feature (part of `all-agents`) turns nagent
into an **MCP client**: remote MCP servers — including a remote
code-execution sandbox — are projected into the existing
`AgentRegistry` as `mcp_<server>_<tool>` agents. The tool loop, the
BM25 tool router, the per-session approval flow, and
`GET /v1/agents` all work unchanged; the chat LLM can call a remote
agent exactly like a local one (there is no per-agent invoke HTTP
route in any build, AGENTS.md §9).

The MCP wire protocol is handled by the official
[`rmcp`](https://crates.io/crates/rmcp) SDK (modelcontextprotocol
rust-sdk), not hand-rolled. Transport: **streamable HTTP only**
(POST + `Accept: application/json, text/event-stream`), over the
same hardened egress client the other integrations use. stdio and
the legacy SSE transport are out of scope.

## How a remote tool becomes an agent

| MCP concept | `Agent` trait |
| --- | --- |
| `tools/list` → name / description / inputSchema | `name()` = `mcp_<server>_<tool>` / `description()` / `parameters_schema()` |
| `tools/call` | `invoke(ctx, args)` — `isError: true` → `AgentError::AgentFailed` |
| annotations `destructiveHint` / `openWorldHint` | `requires_confirmation()` → `NeedsConfirmation` (session override **not** allowed) |
| annotation `readOnlyHint` (no destructive/open-world hint) | no confirmation |
| remote content, by definition | `untrusted_output() = true` (output always fenced, §3.5 of `docs/architecture.md`) |

Names are sanitised to `[a-z0-9_]` after the `mcp_<server>_`
prefix, so a remote tool named `web_fetch` registers as
`mcp_<server>_web_fetch` and never collides with the local
`web_fetch`. Each `tools/call` is bounded by a per-call timeout and
an output byte cap.

The remote `inputSchema` passes through verbatim as the agent's
`parameters_schema()`, which makes it the server-side enforcement
contract too: the central argument validator (plan P1-7) checks the
LLM-supplied arguments against it BEFORE `McpToolAgent::invoke` —
under `additionalProperties: false` an undeclared key is rejected
with a recoverable tool error (not silently dropped), and a scalar
supplied for an object schema is rejected (not converted to `{}`).
A remote schema that cannot compile or carries an external `$ref`
fails closed (validation runs offline; local `#/$defs/…` references
only).

## Two registration levels

### Operator level — `[agents.mcp].servers[]` (shared, trusted)

```toml
[agents.mcp]
servers = [
  { name = "sandbox", url = "https://mcp.example.internal/",
    token_env = "MCP_SANDBOX_TOKEN",
    tool_allowlist = ["run", "read_file"],
    host_allowlist = ["mcp.example.internal"],
    enabled = true },
]
allowlist = []            # global host allowlist, on top of per-server ones
allow_public = false
connect_timeout_ms = 10_000
call_timeout_ms = 60_000
schema_cache_secs = 300
max_output_bytes = 65_536
max_schema_bytes = 262_144
max_servers_per_user = 16
```

Env equivalents: `MCP_SERVERS` (JSON array, wins over TOML),
`MCP_ALLOWLIST`, `MCP_ALLOW_PUBLIC`, `MCP_CONNECT_TIMEOUT_MS`,
`MCP_CALL_TIMEOUT_MS`, `MCP_SCHEMA_CACHE_SECS`,
`MCP_MAX_OUTPUT_BYTES`, `MCP_MAX_SCHEMA_BYTES`,
`MCP_MAX_SERVERS_PER_USER`. See `examples/mcp.toml`.

At boot, each enabled server is probed concurrently
(`initialize` + `tools/list`); one agent per discovered tool is
appended via `AgentRegistry::push_agent_boxed` and indexed in the
BM25 router. A server that is unreachable at boot logs a `warn` and
contributes zero agents — discovery retries lazily on first
`tools_schema()` / `invoke`, the schema cache is a moka-backed
TTL map, so boot never blocks on a remote server.

### Per-user level — `/v1/mcp/servers*` (any user can register any MCP)

Each authenticated user manages their own servers from the dedicated
**Settings → MCP** tab (URL-first: paste the endpoint, press
"Add server"; the name is derived from the host when left empty, and
a bearer token can be pasted under "Advanced" when the probe reports
the server requires authentication):

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/v1/mcp/servers` | List the caller's servers (never the token). |
| `POST` | `/v1/mcp/servers` | Register one (`name`, `url`, `auth`, `token?`, `tool_allowlist?`, `enabled?`). `enabled` **defaults to `true`** (MCP is active by default): discovery runs best-effort and returns the discovered `tools` (plus `discovery_error` when the server was unreachable). |
| `PUT` | `/v1/mcp/servers/:name` | Update URL / allowlist / enabled / token (`enabled` absent = keep the stored value). Enabling (re-)registers the agents; disabling unregisters every `mcp_<name>_*` agent. |
| `DELETE` | `/v1/mcp/servers/:name` | Remove the server, its vault token, and its agents. |
| `POST` | `/v1/mcp/servers/:name/probe` | Run `initialize` + `tools/list` and return the selectable tool list (same probe pattern as caldav/email/github). Writes a `mcp_probe_<outcome>` audit row. |

Rows live in the `mcp_servers` table (the baseline migration,
`UNIQUE(user_id, name)`); the bearer token is stored in the
caller's credentials vault as service `mcp_<name>` field
`access_token` (`echo_on_edit = false`).

**Name collisions** — agent names are `mcp_<slug(server)>_<slug(tool)>`
and every agent of a server lives under the prefix `mcp_<slug(server)>_`,
so names are reserved per slug: `POST`/`PUT` with a name whose
sanitised slug collides with an operator-level `[agents.mcp].servers[]`
name or with another of the caller's rows answers **409** (otherwise
the re-registration's `remove_prefix` would wipe the other side's
agents; note `foo-bar` and `foo_bar` sanitise to the same slug). Inside
one server, if two remote tools collapse to the same agent name
(sanitisation or the 96-char truncation), the first one wins and the
colliding tool is skipped with a `warn` log — it is never shadowed
into unreachability. The `mcp_` prefix itself guarantees no collision
with local agents: a remote tool named `web_fetch` registers as
`mcp_<server>_web_fetch`, never as `web_fetch`. At request time the
`McpToolAgent` resolves the row for the calling `user_id` and reads
the token per call through `ctx.secret("mcp_<name>",
"access_token")` — the token is injected into the `Authorization`
header only. Mutations are CSRF-protected and write
`mcp_server_<create|update|delete>_ok` audit rows (never the
token). The per-user cap is `max_servers_per_user` (default 16).

**Enable / disable** — a per-user server is created **enabled** (its
tools join the chat tool surface immediately). The Enable/Disable
button in the MCP tab issues the `PUT` above: while disabled, the
server's agents are absent from `/v1/agents`, the BM25 router, and
the chat tool list (useful for a tool-heavy server like the Shortcut
MCP with 50+ tools), and the **List tools** probe still works so the
user can preview what the server exposes. This is independent of the
native **Stories dashboard** (`/api/integrations/shortcut/stories*`,
served by the `shortcut-api` feature), which reads the caller's vault
token server-side and never touches the LLM or the MCP agents —
disabling `mcp_shortcut_*` never affects that view.

**Restart behavior** — at boot the server re-registers every
**enabled** per-user server from the `mcp_servers` table
(`mcp::register_user_servers_at_boot`, run right after the operator
servers and before the BM25 router is built), reading each bearer
token from the credentials vault (`mcp_<name>` / `access_token`).
A restart therefore does **not** drop the `mcp_<name>_*` tools from
the chat surface; a server that is unreachable at boot logs a `warn`
and contributes zero agents until it is reachable again (discovery
retries lazily on first invoke, same as operator servers). Disabled
rows (`enabled = false`) are skipped at boot exactly as at runtime.

### OAuth (the "connect in one click" flow)

MCP servers that require auth advertise it through RFC 9728
Protected Resource Metadata — this is what
`https://mcp.shortcut.com/mcp` does. Selecting **auth = OAuth** in
the MCP tab (or letting the UI suggest it when the probe answers
401) runs the full dance server-side:

1. `GET /api/auth/mcp/:name/start` (RequireAuth) — discovers the
   authorization server in this order: the `WWW-Authenticate: Bearer
   resource_metadata="…"` hint from a 401 on the MCP endpoint itself
   (the MCP-spec-mandated path), then the RFC 9728 well-known PRM
   URLs (`/.well-known/oauth-protected-resource[/path]`), then the
   resource origin as a last resort. The AS metadata is fetched from
   `/.well-known/oauth-authorization-server` on the AS host — the PRM
   document vouches for that host, so it is added to the discovery
   egress allowlist (this is what makes multi-host setups like
   `mcp.shortcut.com` → AS on `shortcut.com` work). Then: RFC 7591
   DCR with `application_type: "native"` (required by the MCP spec
   2026-07-28 for localhost redirect URIs — omitting it defaults to
   `web` under OIDC and the AS rejects with 400
   `invalid_client_metadata`) plus the PRM's `scopes_supported` as
   `scope`; the `client_id` is cached in the vault so re-connects
   don't re-register. A DCR rejection surfaces the AS error body
   (truncated) in the error message. Then PKCE S256 + state, and a
   302 to the authorization endpoint with `resource` = the MCP URL
   (RFC 8707). The `redirect_uri` registered at the AS is
   `<public_url>/api/auth/mcp/callback`, where `<public_url>` is
   `[auth].public_url` / `NAGENT_AUTH_PUBLIC_URL` when it is an
   absolute http(s) URL — otherwise it is derived per request from
   the `X-Forwarded-Proto` / `X-Forwarded-Host` / `Host` headers
   (covers the dev setup on `http://localhost:8080` out of the
   box; behind a reverse proxy, set `public_url` explicitly). Both
   `/start` and `/callback` resolve it the same way, so the
   `redirect_uri` always matches between the authorize request and
   the token exchange.
2. `GET /api/auth/mcp/callback?code&state` — verifies the state
   round-trip and binds it to the calling user (same check as the
   X/Shortcut flows), exchanges the code at the token endpoint, and
   stores `access_token` / `refresh_token` / `token_expires_at` /
   `oauth_*` endpoint fields in the vault under `mcp_<name>`. The row
   flips to `auth_kind = "oauth"`, the discovered tools are
   re-registered, and the browser lands on `/?mcp_connected=<name>`.

Troubleshooting: `no oauth-authorization-server metadata found for
…` — the error now appends the last underlying fetch error (egress
refusal, 404, parse). Check that the resource host is in
`[agents.mcp].allowlist` and that the AS host advertised by the PRM
is reachable (it is allowlisted automatically during discovery).

Troubleshooting: `DCR rejected with HTTP 400 … "should be a valid
url"` on `redirect_uris` — the redirect URI sent to the AS was not an
absolute URL. That happens when `[auth].public_url` is unset or not
an absolute http(s) URL and the request carried no usable `Host` /
`X-Forwarded-Host` header. Fix: set `public_url` /
`NAGENT_AUTH_PUBLIC_URL` (e.g. `http://localhost:8080` in dev) —
the server logs a warning at boot when the configured value cannot
be used.

Token refresh happens in the agent itself (same locked pattern as
`x_timeline`): proactively when `token_expires_at` is within 60 s of
expiry, and reactively once on a 401-looking error (rotate → drop
the cached client → retry the call once). Every discovered URL
(PRM, AS metadata, authorization / token / registration endpoints)
passes `EgressClient::validate` with the global allowlist plus the
resource's own host — fail-closed. Secrets travel only in POST
bodies / `Authorization` headers, never in URLs, logs, error
strings, or audit rows (`mcp_oauth_start` / `mcp_oauth_connected`).
If the AS offers no `registration_endpoint` and no client_id is
cached, `/start` refuses with a clear error — use a bearer token
instead.

## Troubleshooting: tool discovery / stale names

- `search_tools("Shortcut list stories")` returning no `mcp_*` hits
  means the server binary predates the router fix: since then the
  BM25 router indexes each agent's **name** (underscores split), so
  server-name queries match every `mcp_<server>_<tool>` regardless
  of the remote description wording.
- `unknown agent: `shortcut_list_stories`` — the LLM called a name
  that is not registered (typically a pre-MCP native `shortcut_*`
  name remembered from an old conversation). The tool error now
  lists similar registered tools (e.g. `mcp_shortcut_list_stories`)
  so the model retries with the right name; nothing is dispatched
  under the stale name.
- `mcp tool list_stories on … returned an error: Input validation
  error: … data must NOT have additional property 'query'` — the LLM
  hallucinated an argument the remote `inputSchema` does not declare,
  and a strict server (`additionalProperties: false`, e.g. pydantic
  `extra="forbid"`) rejects the whole call. Since plan P1-7 the call
  never reaches the strict server with such an argument: the central
  argument validator enforces the remote `inputSchema` (projected
  verbatim as the agent's `parameters schema`) BEFORE dispatch, so an
  undeclared key under `additionalProperties: false` is rejected
  client-side with a recoverable tool error naming the failed keyword
  (never the model-supplied key or value), and the model corrects the
  call on the next round. `sanitize_args` remains inside
  `McpToolAgent::invoke` as a defense-in-depth fallback for remote
  servers whose implementation is stricter than their advertised
  schema; it only receives arguments that passed central validation.
- `unknown agent: `mcp_shortcut_list_stories`` **after a restart** —
  fixed: per-user servers are now re-registered at boot from the
  `mcp_servers` table (enabled rows only), so their `mcp_<name>_*`
  agents survive a restart. If it still happens, check the boot log
  for a `warn` on that server (unreachable endpoint → zero agents
  until the next lazy discovery) or a disabled row
  (`enabled = false` → zero agents by design).

## Troubleshooting: "refused by the egress policy"

`Save failed: MCP endpoint URL refused by the egress policy: host
\`mcp.shortcut.com\` resolves to a disallowed address
(34.236.53.18:443)` means the URL's host is not trusted yet. **You
configure hosts, never IPs** — the allowlist matches hostnames (exact,
`*.suffix` wildcard, or `*`) and IPs are only ever *resolved* to apply
the blocklist (loopback / link-local / cloud metadata), not to be
allowlisted:

```toml
[agents.mcp]
# verified hosts the users may register MCP servers on:
allowlist = ["mcp.shortcut.com", "*.example.internal"]
# env equivalent: MCP_ALLOWLIST=mcp.shortcut.com,*.example.internal
```

When a host matches the allowlist, the resolved-IP public check is
skipped by design — the operator vouches for that host. The broader
alternative is `allow_public = true` (`MCP_ALLOW_PUBLIC=true`), which
permits any URL resolving to a public IP (blocklist still applies);
prefer the host allowlist for known servers. Both are operator-level:
per-user rows have no `host_allowlist`, so users cannot self-allow
arbitrary hosts. Redirect hops are re-validated against the same
allowlist on every call.

## Security model (locked)

- **SSRF** — every server URL (operator or per-user) passes
  `EgressClient::validate` on every call (DNS-rebinding
  mitigation, redirect hops re-validated) **and** the per-server
  `host_allowlist` **and** the global `[agents.mcp].allowlist` —
  fail-closed, same posture as the IMAP/SMTP/GitHub allowlists.
  `169.254.169.254` / `127.0.0.1` are refused before any packet
  leaves.
- **Injection** — remote tool descriptions are untrusted input:
  the `tools/list` payload is size-capped (`max_schema_bytes`),
  descriptions are capped, names sanitised, and every tool output
  is wrapped in the untrusted-input fence before it reaches the
  LLM again.
- **Secrets** — tokens travel in the `Authorization` header only:
  never in URLs, logs, error strings, or audit rows (AGENTS.md §6).
  Per-user vault secrets are **never** forwarded to an MCP server;
  only the tool arguments the LLM emitted travel over the wire. A
  remote agent that needs a credential must receive it as an
  explicit tool argument or hold its own.
- **Blast radius** — per-call timeout + output byte cap on every
  `tools/call`; `tool_allowlist` is allowlist-first (an unlisted
  tool is not registered at all); destructive-annotated tools
  always surface the approval card.
- **Confirmation** — unchanged: the tool loop consults
  `requires_confirmation` before `invoke`, so a remote sandbox
  `run` always needs a user click unless the user picked
  "always for this session" (and the tool did not opt out via
  annotations — destructive/open-world tools opt out).

## The remote-sandbox use case

Register one MCP server exposing a `run` / `execute` tool (e.g.
`https://mcp.example.internal/` with `tool_allowlist =
["run", "read_file"]`). It surfaces as `mcp_sandbox_run`:
always confirm-on-call, untrusted output, output capped at
`max_output_bytes`, bounded by `call_timeout_ms`.

## Validation

- Unit tests in `crates/nagent-agents/src/agents/mcp/` against an
  in-process mock MCP server: handshake, `tools/list` caching,
  `tools/call` happy path, `isError` mapping, annotation →
  confirmation mapping, SSRF refusal of loopback/metadata IPs,
  redaction of a token echoed in a 401 body.
- `nagent-db` tests cover the `mcp_servers` CRUD, the
  `(user_id, name)` uniqueness conflict, and per-user scoping.

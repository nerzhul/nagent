# Metrics integration (Prometheus / VictoriaMetrics)

The metrics integration (HL13 — "ask-your-metrics") lets each user
query THEIR OWN metrics stack from chat in natural language. The
`query_metrics` agent translates the question to PromQL, executes
READ-ONLY GETs against the caller's own Prometheus or
VictoriaMetrics endpoint, and returns an interpreted, capped summary.

Endpoints are **per-user configuration**: every user declares their
own endpoints in Settings → Integrations → Metrics, exactly like
they declare GitHub accounts or CalDAV calendars (decision §7-13).
The operator config keeps egress policy ONLY (`[agents.metrics]`:
allowlist, caps) — no endpoint URLs, no certificate material, ever.

## Wire surface

| Tool | Kind | Confirmation | Args |
| --- | --- | --- | --- |
| `query_metrics` | read | confirm (inline card) | `query`, `endpoint?`, `time?`, `start?`, `end?`, `step?`, `list_metrics?` |

The agent reads per-user credentials from the existing AES-GCM vault
(service id `metrics`, fields `base_url`, `default_endpoint`,
`endpoints`).

- `query` — PromQL expression. Required unless `list_metrics` is true.
- `endpoint` — name of a configured endpoint; omit for the default.
- `time` / `start` / `end` / `step` — instant vs range query
  controls (RFC3339, unix seconds, or durations like `1h` / `30s`).
- `list_metrics` — when true, lists the available metric names
  (`GET /api/v1/label/__name__/values`) instead of running a query.
  The agent's instructions tell the LLM to use it when unsure which
  metric names exist — never invent metric names.

Only GETs are ever issued: `/api/v1/query`, `/api/v1/query_range`,
`/api/v1/label/__name__/values`. There is no write path — the agent
constructs only GET helpers, and a unit test asserts the mock server
sees `GET` exclusively.

Every call surfaces the inline approval card (the query hits the
user's own infrastructure with the user's certificates). The response
is capped (`max_response_bytes`) and reduced to a compact summary:
top-N series by value for instant queries, sample count + last value
per series for range queries.

## Vault layout

| Field | Managed | Echoed on edit | Content |
| --- | --- | --- | --- |
| `base_url` | no | yes | Base URL of the default endpoint (http/https). |
| `default_endpoint` | no | yes | Name of the endpoint used when a call names none; empty = the `base_url` endpoint named `default`. |
| `endpoints` | **yes** | **never** | JSON array of named endpoints: `{name, base_url, host_allowlist, client_cert, client_key, ca_cert}`. |

The `endpoints` blob holds mTLS key material, so it is a
multi-credential field under AGENTS.md §6: it is managed ONLY through
the dedicated endpoints below (never through the generic credentials
PUT, never echoed, never logged), and the list responses carry
presence booleans (`has_client_key`, …) instead of the PEM material.

### Dedicated management routes

| Route | Purpose |
| --- | --- |
| `GET /api/integrations/metrics/endpoints` | Material-free endpoint list + the saved `default_endpoint`. |
| `POST /api/integrations/metrics/endpoints` | Add or update one named endpoint (CSRF-protected). On update, omitted certificate fields PRESERVE the saved value; an explicit empty string clears a field. |
| `DELETE /api/integrations/metrics/endpoints/{name}` | Remove one endpoint (CSRF-protected). Refuses the current `default_endpoint`. |

Audit rows (`auth_events`) carry `metrics_endpoint_{add,update,delete,list}_<outcome>`
kinds with the endpoint NAME only — never the PEM material.

## Egress policy (fail-closed, MCP-style)

At query time the endpoint host must pass the EFFECTIVE allowlist:
the operator `[agents.metrics].allowlist` UNION the endpoint's own
`host_allowlist`. When the operator allowlist is empty and
`allow_public = false`, per-user endpoints are refused outright —
the same posture as `[agents.mcp]`. The host is re-checked at call
time by the hardened egress layer (SSRF pre-flight, IP policy,
circuit breaker, response cap), not only at save time.

mTLS: a named endpoint may carry `client_cert` + `client_key` (PEM)
and a custom `ca_cert`. The material is passed to the egress client
builder as per-client TLS material; it never enters logs, errors,
Debug output, or UI responses.

## Setup walkthrough

1. Operator: enable the feature at build time
   (`--features nagent-server/metrics-agent`).
2. Operator (optional, recommended): set `[agents.metrics].allowlist`
   (or `METRICS_ALLOWLIST`) to the hostnames of your metrics stack.
   Default is empty — every per-user endpoint call is refused until
   the operator sets at least one host or flips `allow_public`.
3. User: open Settings → Integrations → Metrics, fill the default
   endpoint base URL (e.g. `https://victoria.example.com:8428`),
   and click "Save".
4. User (optional): add named endpoints in the "Metrics endpoints"
   section — name, base URL, optional host allowlist, and optional
   PEM fields for mTLS (`client_cert`, `client_key`, `ca_cert`).
   The PEM inputs are write-only: they are never displayed again.
5. From this point on, asking the assistant "why is p99 latency up
   on api-gw?" routes to `query_metrics`, which translates to
   PromQL and queries the user's own endpoint.

## Configuration knobs (`[agents.metrics]`)

| Knob | Env | Default | Description |
| --- | --- | --- | --- |
| `allowlist` | `METRICS_ALLOWLIST` | `[]` | Operator host allowlist, unioned with per-endpoint ones. Fail-closed when empty. |
| `allow_public` | `METRICS_ALLOW_PUBLIC` | `false` | Allow endpoints resolving to public IPs. |
| `max_endpoints` | `METRICS_MAX_ENDPOINTS` | `8` | Per-user cap on the endpoints blob. |
| `timeout_ms` | `METRICS_TIMEOUT_MS` | `30000` | Per-query timeout. |
| `max_response_bytes` | `METRICS_MAX_RESPONSE_BYTES` | `524288` | Cap on one query response body. |

This section holds NO endpoint URL and NO certificate field by
design — adding one would invert the per-user configuration model
(decision §7-13).

## Troubleshooting

- **"metrics: no [agents.metrics].allowlist configured"** — the
  operator has not set the allowlist and `allow_public` is false.
  Set `METRICS_ALLOWLIST` (or the TOML key) with your metrics hosts.
- **"host … is not in the metrics allowlist"** — the endpoint's host
  matches neither the operator allowlist nor the endpoint's own
  `host_allowlist`. Add the host to one of them.
- **"invalid TLS material"** — a PEM field is malformed or the
  certificate has no matching key. Re-save the endpoint with the
  full PEM blocks; the error never quotes the material back.
- **"response exceeded the configured cap"** — the query result is
  larger than `max_response_bytes`. Narrow the query (shorter range,
  fewer series) or raise the cap.

## See also

- `docs/integrations/github.md` — sibling per-user integration with
  the same multi-credential vault-blob pattern (`accounts`).
- `docs/integrations/mcp.md` — the fail-closed egress posture this
  integration mirrors.
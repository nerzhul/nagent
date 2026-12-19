# Webhooks — inbound receiver + outbound delivery

Plan 1796658886857 Axis 3 §3.4 item 1 (P1-3), the baseline migration.
Outbound delivery (X13) is documented at the end of this file.

nagent accepts inbound provider webhooks on a **public** route —
`POST /api/webhooks/:source` — because the provider's HMAC signature
is the credential, not a nagent session. GitHub is the first (and, in
v1, only) source. Processing is **enqueue-only**: a verified delivery
is persisted as a `pending` row in `webhook_events` and answered
`202`; draining those rows into headless runs
(`blueprint_runs.source = 'webhook'`, already supported since
the baseline migration) is a later phase.

## HTTP surface

| Method | Path | Auth | Meaning |
| --- | --- | --- | --- |
| `POST` | `/api/webhooks/github` | HMAC signature | GitHub delivery. See responses below. |
| `POST` | `/api/webhooks/:other` | — | `404 unknown webhook source` |

Responses for the GitHub source:

| Status | When | Body |
| --- | --- | --- |
| `202` | accepted | `{"status":"accepted","delivery":"…"}` |
| `202` | replayed delivery id | `{"status":"duplicate","delivery":"…"}` |
| `202` | valid delivery without `repository` in the payload | `{"status":"ignored","delivery":"…"}` |
| `400` | missing `X-GitHub-Delivery`, or unparseable JSON body | `{"error":…}` |
| `401` | missing / invalid `X-Hub-Signature-256` | `{"error":…}` |
| `404` | `repository.full_name` not configured for any user | `{"error":"unknown repository"}` |
| `413` | body over `[webhooks].max_body_bytes` | axum `DefaultBodyLimit` |
| `429` | per-IP budget exhausted | `Retry-After` header set |
| `503` | no `github_secret` configured (fail closed) | `{"error":…}` |

## Security model (all fail-closed)

- **Signature**: `X-Hub-Signature-256: sha256=<hex>` must equal the
  HMAC-SHA256 of the **raw** body keyed with `[webhooks].github_secret`
  (computed before any JSON parsing; compared constant-time). The
  secret is operator-level — the same value configured on the GitHub
  App / repository webhook — never a user credential, never logged,
  never in an error body, and the `Debug` impl of the config redacts
  it (AGENTS.md §6).
- **Body cap**: `[webhooks].max_body_bytes` (default 1 MiB) applied as
  an inner `DefaultBodyLimit` on the webhook sub-router — the public
  subtree has no outer cap.
- **Per-IP rate limit**: `[server.rate_limits].webhooks_per_min`
  (`WEBHOOKS_RATE_PER_MIN`, default 60) on a dedicated bucket, keyed
  on the resolved client IP. `X-Forwarded-For` is honoured only when
  the TCP peer is in `[server].trusted_proxies.cidr`; loopback
  bypasses the bucket (same carve-out as the LLM envelope).
- **Dedupe**: `UNIQUE (source, delivery_id)` on `webhook_events` —
  GitHub replays the same `X-GitHub-Delivery` id on retries, and the
  insert is insert-if-absent, so a replay answers `202 duplicate`
  without re-processing.
- **Repo → owner**: the payload's `repository.full_name` is mapped to
  the user whose vault field `github.dashboard_repos` (the PRs
  dashboard repo list) contains it. The route is only mounted when
  the auth DB is reachable, because the mapping reads the per-user
  vault. Unknown repo → `404`.
- **Enqueue-only**: v1 never executes anything from a webhook. The
  row stores the payload's SHA-256, the event name, the repo, and the
  resolved user — **never** the raw payload, the signature, or any
  secret (AGENTS.md §6).

## Data model (the baseline migration)

`webhook_events(id, source, delivery_id, event, repo, payload_sha256,
user_id REFERENCES users(id) ON DELETE SET NULL, status DEFAULT
'pending', received_at, processed_at, error)` with
`UNIQUE (source, delivery_id)` and an index on `(status, received_at)`
as the drain cursor of the future worker.

Audit rows go to `auth_events` with `provider = 'webhooks'`,
`target_service = 'github'`, and one of the kinds
`webhook_received` / `webhook_duplicate` / `webhook_bad_signature` /
`webhook_no_owner` / `webhook_ignored` / `webhook_unconfigured`, plus
`ip` / `user_agent` and the resolved `user_id` when known. No
signature, secret, or payload content is ever written.

## GitHub setup

1. In the GitHub App / repo webhook settings, set **Payload URL** to
   `https://<nagent-host>/api/webhooks/github`, **Content type** to
   `application/json`, and a **Secret** — copy that secret into
   `WEBHOOKS_GITHUB_SECRET` / `[webhooks].github_secret`.
2. Pick the events you want (v1 accepts any; only deliveries whose
   payload carries `repository.full_name` are attributed).
3. The token used by the agent tools needs no extra scope for
   receiving webhooks; reading CI through `github_list_workflow_runs`
   / `github_get_job_log` needs `actions:read` (see
   `docs/integrations/github.md`).

## Configuration

`[webhooks]` in the config file (see
[`docs/examples/config.toml.example`](examples/config.toml.example));
env vars always win over TOML:

| TOML key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `enabled` | `WEBHOOKS_ENABLED` | `true` (auth on) | kill switch: route not mounted, state `None` |
| `max_body_bytes` | `WEBHOOKS_MAX_BODY_BYTES` | `1048576` | raw-body cap (413 above it) |
| `github_secret` | `WEBHOOKS_GITHUB_SECRET` | _(empty)_ | HMAC secret; empty = GitHub source answers 503 |
| `[server.rate_limits].webhooks_per_min` | `WEBHOOKS_RATE_PER_MIN` | `60` | per-IP webhook bucket |

## Draining into runs (plan 1797490828000, P1-4)

The receiver was enqueue-only; the `webhooks::drain` supervisor (migration
`0046`) turns those rows into headless runs. One row per verified
delivery becomes one run when a **binding** matches.

### Event excerpt

The row stores no payload, so at enqueue time (after signature
verification and dedupe) the receiver extracts a bounded, whitelisted
JSON **excerpt** of the event's structured facts into
`webhook_events.event_summary`. It carries only identifiers — never free
text (bodies, commit messages, comment contents), never a secret. Every
string is control-char-stripped and length-capped; logins are validated
against the GitHub charset, shas against hex; a value that does not fit
is dropped, and the whole excerpt is dropped above 2 KiB. The blueprint
re-fetches authoritative content through its own API tool nodes.

| Event | Excerpt fields |
| --- | --- |
| `pull_request` | `action`, `number`, `draft`, `merged`, `head_sha`, `head_ref`, `base_ref`, `sender` |
| `issues` | `action`, `number`, `state`, `sender` |
| `issue_comment` | `action`, `number`, `comment_id` |
| `push` | `ref`, `before`, `after`, `sender` |
| `check_run` | `action`, `name`, `status`, `conclusion`, `head_sha`, `sender` |
| `check_suite` | `action`, `status`, `conclusion`, `head_sha`, `sender` |
| `workflow_run` | `action`, `name`, `status`, `conclusion`, `head_sha`, `sender` |
| anything else | *(no excerpt — the event still drains)* |

### Bindings

A `webhook_bindings` row maps `(source, repo, event)` to ONE task
(`UNIQUE(user_id, source, repo, event)`). `repo` is `owner/repo` or `*`
(any repo attributed to the user); `event` is an event name or `*`.
Manage them at `GET/POST /api/webhook-bindings`,
`PUT/DELETE /api/webhook-bindings/:id`, or the **Webhook** button on a
task row. Validation mirrors the scheduler: the task must belong to the
caller, its blueprint must be runnable headless, and `repo` must be `*`
or in the caller's `github.dashboard_repos`.

### The drain

`[webhooks].drain_tick_secs` (default 15) a tick:

1. sweeps `processing` rows older than `drain_stale_secs` → `failed`
   (`drain crashed`) and `pending` rows older than `drain_max_age_hours`
   → `failed` (`stale event`) — a day-old backlog must not trickle into
   LLM runs;
2. claims up to `drain_batch` `pending` rows (`pending` → `processing`,
   atomically, before spawning — a crash never re-triggers an event);
3. per event: no owner / no binding → `ignored`; binding found → resolve
   the task, take a `drain_run_slots` permit (exhaustion leaves the row
   `pending` — backpressure), launch the run with `source = "webhook"`,
   link `webhook_events.run_id` and `blueprint_runs.webhook_event_id`,
   mark `processed`.

The run resolves the bound task's params like a scheduled run, then
overrides every `input.github_pr` node's `repo`/`number` from the event
and feeds the excerpt to every `input.webhook_event` node (fenced as
untrusted). `docs/examples/blueprints/pr-review-on-event.json` is a
ready-made event-driven review.

Status lifecycle: `pending → processing → processed | failed`;
`pending → ignored`. Audit rows (`auth_events`): `webhook_drain_ok`,
`webhook_drain_failed`, `webhook_no_binding`, `webhook_binding_*`,
`monitor_run_*` — names/statuses/run ids only.

## Outbound webhooks (X13)

The other half of the subsystem: instead of accepting deliveries from
providers, nagent **sends** events to operator-configured URLs (Slack,
Discord, ntfy, …). Each user manages their own targets through
`/api/outbound-webhooks*` (auth-protected, CSRF on mutations); when a
run finishes, the dispatcher fans a `run.finished` event out to the
caller's enabled targets whose `events` array matches.

### HTTP surface

| Method | Path | Meaning |
| --- | --- | --- |
| `GET` | `/api/outbound-webhooks` | List the caller's targets. |
| `POST` | `/api/outbound-webhooks` | Create a target (`name`, `url`, optional `hmac_secret`, optional `events`). |
| `DELETE` | `/api/outbound-webhooks/{id}` | Delete a target. |
| `PATCH` | `/api/outbound-webhooks/{id}/enabled` | Toggle `{"enabled": bool}`. |

The response never carries the signing secret — only
`has_hmac_secret: true/false` (AGENTS.md §6).

### Event payload

```json
{
  "event": "run.finished",
  "timestamp": "2026-12-19T00:00:00+00:00",
  "user_id": "…",
  "data": { "run_id": "…", "blueprint": "daily-brief", "status": "ok", "source": "manual" }
}
```

Deliberately minimal: run id, blueprint name, status, source. No
diffs, no logs, no credentials (AGENTS.md §6). When a target has a
signing secret, the delivery carries
`X-Nagent-Signature-256: sha256=<hmac-sha256-hex(body)>` (the GitHub
convention).

### Security model (fail-closed twice)

- **Master switch**: `[outbound_webhooks].enabled = false` (the
  default) builds no dispatcher and mounts no routes.
- **Operator allowlist**: an empty `allowlist` delivers NOTHING even
  when targets exist — the operator must name the hosts deliveries may
  go to (`OUTBOUND_WEBHOOKS_ALLOWLIST`, comma-separated; exact host,
  `*.suffix` glob, or `*` for tests). Every delivery runs through the
  shared egress client: SSRF pre-flight, allowlist membership, bounded
  timeout / response body, and the AR1 per-host circuit breaker.
- **Creation-time validation**: the URL must pass the egress
  pre-flight (scheme, resolution, allowlist) before the target is
  stored, so a target can never be created that would silently never
  fire.
- **Secret at rest**: the HMAC secret is sealed (AES-256-GCM, the
  vault key) before it reaches the `outbound_webhooks.hmac_secret`
  column and decrypted in memory only at delivery time.
- **Delivery is fire-and-forget**: the run lifecycle never waits on a
  webhook; failures are audited (`auth_events` kinds
  `outbound_webhook_ok` / `outbound_webhook_failed`, target NAME only
  — never the URL, the secret or the payload) and logged truncated.

### Configuration

`[outbound_webhooks]` (env mirrors: `OUTBOUND_WEBHOOKS_*`):

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Master switch (opt-in). |
| `max_targets_per_user` | `10` | Per-user target cap. |
| `timeout_secs` | `10` | Per-delivery request timeout. |
| `max_response_bytes` | `4096` | Response body bytes read (discarded after the cap). |
| `max_retries` | `1` | Bounded retry count. |
| `retry_backoff_ms` | `5000` | Retry backoff. |
| `allowlist` | `[]` | Operator egress guard. Empty = no delivery. |

Requires the auth DB (targets are per-user rows) and blueprints (the
run lifecycle is the event source).

## v1 limits (non-goals)

GitHub is the only source. The secret is operator-level (one GitHub
App), not per-user. No payload retention beyond the hash + the bounded
event excerpt. No server→browser push (the server has no WebSocket —
consumers poll). The drain launches one run per matched delivery with no
coalescing of a burst (bounded instead by `drain_batch`,
`drain_run_slots` and `drain_max_age_hours`); a `failed` row stays
`failed` for the operator (no dead-letter replay). A repo covered by
both a webhook binding and a polling monitor can trigger two runs — pick
one path per repo (see `docs/monitors.md`).

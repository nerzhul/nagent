# Webhooks — inbound webhook receiver

Plan 1796658886857 Axis 3 §3.4 item 1 (P1-3), migration `0024`.

nagent accepts inbound provider webhooks on a **public** route —
`POST /api/webhooks/:source` — because the provider's HMAC signature
is the credential, not a nagent session. GitHub is the first (and, in
v1, only) source. Processing is **enqueue-only**: a verified delivery
is persisted as a `pending` row in `webhook_events` and answered
`202`; draining those rows into headless runs
(`blueprint_runs.source = 'webhook'`, already supported since
migration `0023`) is a later phase.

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

## Data model (migration `0024`)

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

## v1 limits (non-goals)

Enqueue-only: no run is triggered from a delivery yet (the
`webhook_events.status = 'pending'` rows are the queue; draining them
into `blueprint_runs.source = 'webhook'` runs is the next step).
GitHub is the only source. The secret is operator-level (one GitHub
App), not per-user. No payload retention beyond the hash. No
server→browser push (the server has no WebSocket — consumers poll).

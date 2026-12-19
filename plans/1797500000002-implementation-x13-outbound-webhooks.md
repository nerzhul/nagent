# Implementation plan — X13 outbound webhooks

Step-by-step implementation guide. Follow the existing code patterns
exactly. Each step lists the files to modify and the acceptance
criteria. Run `cargo fmt`, `cargo build --all-targets`, `cargo clippy`,
`cargo test`, and `cargo audit` before considering the work done
(AGENTS.md §2).

---

## Goal

Publish events (run finished, PR created, approval pending) to
operator-configured URLs. Enables integration with external tools
(Slack, Discord, ntfy, …). Reuses the egress client with per-host
allowlists; HMAC signature optional per target.

## Design decisions (from consolidated plan §3.5 + §7-13)

- **Outbound is separate from inbound**: the existing `webhooks/`
  module handles inbound (`POST /api/webhooks/{source}`). Outbound
  gets its own module `webhooks/outbound.rs` — do NOT mix the two
  concerns.
- **Per-user targets**: each user configures their own outbound
  webhook URLs (stored in DB, not in operator config). This matches
  the per-user scoping invariant.
- **Egress client**: reuse `nagent_support::egress::EgressClient`
  for all outbound HTTP calls — SSRF pre-flight, allowlist, timeout,
  body cap, circuit breaker (AR1) all come for free.
- **HMAC signature**: optional per target. When configured, sign the
  body with HMAC-SHA256 and send as `X-Nagent-Signature-256` header
  (mirroring GitHub's `X-Hub-Signature-256` convention).
- **Events**: start with `run.finished` (ok/failed). Add
  `approval.pending` and `pr.created` in a follow-up if needed.
- **Delivery**: fire-and-forget with bounded retry (1 retry after
  5s). Never block the run lifecycle on webhook delivery. Failures
  are logged + audited, never surfaced to the user.
- **No credential in payloads**: event payloads carry run id, status,
  timestamp — never credentials, never full diffs, never secrets
  (AGENTS.md §6).

---

## Step 1: DB migration — `outbound_webhooks` table

### Files

- `crates/nagent-db/src/migrations/sqlite/0012_outbound_webhooks.up.sql` (new)
- `crates/nagent-db/src/migrations/sqlite/0012_outbound_webhooks.down.sql` (new)
- `crates/nagent-db/src/migrations/postgres/0012_outbound_webhooks.up.sql` (new)
- `crates/nagent-db/src/migrations/postgres/0012_outbound_webhooks.down.sql` (new)

### SQLite up

```sql
-- 0012_outbound_webhooks.up.sql — per-user outbound webhook targets (X13).

CREATE TABLE IF NOT EXISTS outbound_webhooks (
    id          TEXT NOT NULL PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    url         TEXT NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    hmac_secret TEXT,               -- NULL = no signature; encrypted at rest like other vault fields
    events      TEXT NOT NULL DEFAULT '["run.finished"]',  -- JSON array of event names
    created_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS outbound_webhooks_user
    ON outbound_webhooks (user_id, enabled);
```

### SQLite down

```sql
DROP TABLE IF EXISTS outbound_webhooks;
```

### Postgres up

```sql
-- 0012_outbound_webhooks.up.sql — per-user outbound webhook targets (X13).

CREATE TABLE IF NOT EXISTS outbound_webhooks (
    id          UUID NOT NULL PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    url         TEXT NOT NULL,
    enabled     BOOLEAN NOT NULL DEFAULT TRUE,
    hmac_secret TEXT,
    events      TEXT NOT NULL DEFAULT '["run.finished"]',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (user_id, name)
);

CREATE INDEX IF NOT EXISTS outbound_webhooks_user
    ON outbound_webhooks (user_id, enabled);
```

### Postgres down

```sql
DROP TABLE IF EXISTS outbound_webhooks;
```

### Acceptance

- [ ] `cargo build --all-targets` passes (migrations are baked in by `sqlx::migrate!`)
- [ ] `cargo test -p nagent-db` passes

---

## Step 2: DB repository — `outbound_webhooks.rs`

### Files

- `crates/nagent-db/src/outbound_webhooks.rs` (new)
- `crates/nagent-db/src/types.rs` — add `NewOutboundWebhook` + `OutboundWebhookRow`
- `crates/nagent-db/src/lib.rs` — register the module

### Types (in `types.rs`)

Follow the `NewWebhookEvent` / `WebhookEventRow` pattern:

```rust
#[derive(Debug, Clone)]
pub struct NewOutboundWebhook {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub hmac_secret: Option<String>,
    pub events: String, // JSON array
}

#[derive(Debug, Clone)]
pub struct OutboundWebhookRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub hmac_secret: Option<String>,
    pub events: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
```

### Repository (in `outbound_webhooks.rs`)

Follow the `WebhookEvents` enum pattern (Sqlite/Postgres variants):

```rust
pub enum OutboundWebhooks {
    Sqlite(sqlite::SqliteOutboundWebhooks),
    Postgres(postgres::PgOutboundWebhooks),
}

impl OutboundWebhooks {
    pub fn new(pool: &AnyPool) -> Self { /* match pool */ }
    pub fn for_user(&self, user_id: Uuid) -> ScopedOutboundWebhooks { /* ... */ }

    pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error>;
    pub async fn insert(&self, req: NewOutboundWebhook) -> Result<(), Error>;
    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error>;
    pub async fn set_enabled(&self, user_id: Uuid, id: Uuid, enabled: bool) -> Result<u64, Error>;
}
```

Key methods:
- `list_enabled(user_id)` — returns only `enabled = true` rows, used by the dispatcher
- `insert` — create a new target
- `delete` — remove a target (returns rows affected for 404 mapping)
- `set_enabled` — toggle without delete

### Acceptance

- [ ] `cargo build --all-targets` passes with zero warnings
- [ ] `cargo test -p nagent-db outbound_webhooks` passes
- [ ] Unit tests: insert + list_enabled + delete + cross-user isolation

---

## Step 3: Config — `[outbound_webhooks]` section

### Files

- `crates/nagent-server/src/config/outbound_webhooks.rs` (new)
- `crates/nagent-server/src/config/mod.rs` — register module
- `crates/nagent-server/src/config_file.rs` — add `TomlOutboundWebhooksConfig`

### Config struct

```rust
pub struct OutboundWebhooksConfig {
    /// Master switch. Default: false (opt-in).
    pub enabled: bool,
    /// Max targets per user. Default: 10.
    pub max_targets_per_user: i64,
    /// Request timeout for delivery (seconds). Default: 10.
    pub timeout_secs: u64,
    /// Max response body bytes to read (discard after cap). Default: 4096.
    pub max_response_bytes: usize,
    /// Retry count on failure. Default: 1.
    pub max_retries: u32,
    /// Retry backoff (ms). Default: 5000.
    pub retry_backoff_ms: u64,
    /// Host allowlist for outbound deliveries (SSRF guard).
    /// Empty = deny all (fail-closed). Default: empty.
    pub allowlist: Vec<String>,
}

impl Default for OutboundWebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_targets_per_user: 10,
            timeout_secs: 10,
            max_response_bytes: 4096,
            max_retries: 1,
            retry_backoff_ms: 5000,
            allowlist: vec![],
        }
    }
}
```

Env vars: `OUTBOUND_WEBHOOKS_ENABLED`, `OUTBOUND_WEBHOOKS_MAX_TARGETS_PER_USER`,
`OUTBOUND_WEBHOOKS_TIMEOUT_SECS`, `OUTBOUND_WEBHOOKS_MAX_RESPONSE_BYTES`,
`OUTBOUND_WEBHOOKS_MAX_RETRIES`, `OUTBOUND_WEBHOOKS_RETRY_BACKOFF_MS`,
`OUTBOUND_WEBHOOKS_ALLOWLIST` (comma-separated).

Follow the `WebhooksConfig::from_env_with_toml` pattern exactly.

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo test -p nagent-server config::outbound_webhooks` passes
- [ ] Unit tests: defaults, env precedence, TOML overlay, allowlist parsing

---

## Step 4: Outbound dispatcher module

### Files

- `crates/nagent-server/src/webhooks/outbound.rs` (new)
- `crates/nagent-server/src/webhooks/mod.rs` — add `pub mod outbound;`

### Core types

```rust
/// Event payload sent to outbound targets. Never carries credentials
/// or full content (AGENTS.md §6).
#[derive(Debug, Clone, Serialize)]
pub struct OutboundEvent {
    pub event: String,          // "run.finished"
    pub timestamp: String,      // RFC 3339
    pub user_id: String,
    pub data: serde_json::Value, // event-specific, capped + redacted
}

/// Dispatcher: fans out events to all enabled targets for a user.
pub struct OutboundDispatcher {
    store: nagent_db::Db,
    cfg: OutboundWebhooksConfig,
    egress: EgressClient,
}

impl OutboundDispatcher {
    pub fn new(store: nagent_db::Db, cfg: OutboundWebhooksConfig) -> Self {
        let egress_cfg = EgressConfig {
            allow_public: false, // always deny public IPs
            host_allowlist: cfg.allowlist.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs),
            max_body_bytes: cfg.max_response_bytes,
            ..Default::default()
        };
        Self {
            store,
            cfg,
            egress: EgressClient::new(egress_cfg),
        }
    }

    /// Dispatch an event to all enabled targets for `user_id`.
    /// Fire-and-forget: spawns a background task, never blocks.
    pub fn dispatch(&self, user_id: Uuid, event: OutboundEvent) {
        if !self.cfg.enabled {
            return;
        }
        let store = self.store.clone();
        let cfg = self.cfg.clone();
        let egress = self.egress.clone();
        tokio::spawn(async move {
            let targets = store.admin().outbound_webhooks
                .list_enabled(user_id).await.unwrap_or_default();
            for target in targets {
                if !target_matches_event(&target, &event.event) {
                    continue;
                }
                deliver_with_retry(&egress, &cfg, &target, &event).await;
            }
        });
    }
}

async fn deliver_with_retry(
    egress: &EgressClient,
    cfg: &OutboundWebhooksConfig,
    target: &OutboundWebhookRow,
    event: &OutboundEvent,
) {
    let body = serde_json::to_vec(event).unwrap_or_default();
    let mut attempt = 0;
    loop {
        match deliver_once(egress, target, &body).await {
            Ok(()) => {
                audit_delivery(&target, &event.event, "ok");
                return;
            }
            Err(e) => {
                attempt += 1;
                if attempt > cfg.max_retries {
                    audit_delivery(&target, &event.event, &format!("failed: {e}"));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(cfg.retry_backoff_ms)).await;
            }
        }
    }
}

async fn deliver_once(
    egress: &EgressClient,
    target: &OutboundWebhookRow,
    body: &[u8],
) -> Result<(), EgressError> {
    // SSRF pre-flight + allowlist check via egress.validate()
    egress.validate(&target.url).await?;

    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), "nagent-outbound-webhook/1.0".to_string()),
    ];

    // Optional HMAC signature
    if let Some(secret) = &target.hmac_secret {
        let sig = hmac_sha256(secret, body);
        headers.push((
            "X-Nagent-Signature-256".to_string(),
            format!("sha256={sig}"),
        ));
    }

    // POST via egress client (respects circuit breaker AR1)
    let resp = egress.post(&target.url, headers, body).await?;
    if !resp.status().is_success() {
        return Err(EgressError::Transport(format!(
            "target returned {}", resp.status()
        )));
    }
    Ok(())
}

fn target_matches_event(target: &OutboundWebhookRow, event: &str) -> bool {
    let events: Vec<String> = serde_json::from_str(&target.events)
        .unwrap_or_else(|_| vec!["run.finished".to_string()]);
    events.iter().any(|e| e == event || e == "*")
}

fn hmac_sha256(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn audit_delivery(target: &OutboundWebhookRow, event: &str, outcome: &str) {
    // Write auth_events row: kind = "outbound_webhook_<outcome>",
    // target_service = target name, never the URL or secret (AGENTS.md §6).
    tracing::info!(
        target = %target.name,
        event = %event,
        outcome = %outcome,
        "outbound webhook delivery"
    );
}
```

**Important**: The `EgressClient` may not have a `post` method yet —
check `nagent-support/src/egress.rs`. If it only has `get`/`get_stream`,
add a `post` method following the same pattern (validate → circuit
breaker check → request → record success/failure).

### Acceptance

- [ ] `cargo build --all-targets` passes with zero warnings
- [ ] `cargo clippy` is clean
- [ ] Unit tests: `target_matches_event`, `hmac_sha256`, event payload shape

---

## Step 5: Hook into run lifecycle

### Files

- `crates/nagent-server/src/blueprints/routes.rs` — hook after `finish_run`
- `crates/nagent-server/src/state.rs` — add `OutboundDispatcher` to `AppState`
- `crates/nagent-server/src/app.rs` — build the dispatcher at boot

### In `state.rs`

Add to `AppState`:

```rust
pub outbound_webhooks: Option<OutboundDispatcher>,
```

### In `app.rs` (build_app)

```rust
let outbound_webhooks = if config.outbound_webhooks.enabled {
    Some(OutboundDispatcher::new(
        store.clone(),
        config.outbound_webhooks.clone(),
    ))
} else {
    None
};
```

### In `blueprints/routes.rs` (after `finish_run`)

Find the spot after `finish_run` is called (around line 900, after the
`store2.for_user(user_id).blueprints().finish_run(...)` call). Add:

```rust
// X13: dispatch outbound webhook event (fire-and-forget).
if let Some(dispatcher) = &state.outbound_webhooks {
    let event = OutboundEvent {
        event: "run.finished".to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        user_id: user_id.to_string(),
        data: serde_json::json!({
            "run_id": run_id.to_string(),
            "blueprint": blueprint_name,
            "status": status,
            "source": source,
        }),
    };
    dispatcher.dispatch(user_id, event);
}
```

The payload is deliberately minimal: run id, blueprint name, status,
source. No diffs, no logs, no credentials (AGENTS.md §6).

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] Manual test: configure a target, run a blueprint, verify the
  target receives the POST

---

## Step 6: HTTP routes — manage targets

### Files

- `crates/nagent-server/src/webhooks/outbound_routes.rs` (new)
- `crates/nagent-server/src/http/mod.rs` — mount the routes

### Routes

```
GET    /api/outbound-webhooks              — list user's targets
POST   /api/outbound-webhooks              — create a target
DELETE /api/outbound-webhooks/:id          — delete a target
PATCH  /api/outbound-webhooks/:id/enabled  — toggle enabled
```

All routes are on the **protected** subtree (require auth). Follow the
`mount_webhook_bindings` pattern.

### Request/response types

```rust
#[derive(Debug, Deserialize)]
pub struct CreateTargetRequest {
    pub name: String,
    pub url: String,
    pub hmac_secret: Option<String>,
    pub events: Option<Vec<String>>, // default: ["run.finished"]
}

#[derive(Debug, Serialize)]
pub struct TargetResponse {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub events: Vec<String>,
    pub has_hmac_secret: bool, // never the secret itself
    pub created_at: String,
}
```

### Validation

- URL must pass `EgressClient::validate()` at creation time (SSRF pre-flight)
- URL host must be in the operator allowlist (fail-closed)
- Name: 1-64 chars, alphanumeric + `-`/`_`
- Max targets per user enforced (config `max_targets_per_user`)
- `hmac_secret` stored encrypted (use the credentials vault pattern,
  or encrypt with the vault key before storing in the DB column)

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo test -p nagent-server outbound_webhooks` passes
- [ ] e2e: create + list + delete + cross-user 404

---

## Step 7: Tests

### Unit tests

- `outbound.rs`: `target_matches_event` (exact match, wildcard, no match)
- `outbound.rs`: `hmac_sha256` (known-answer test)
- `outbound.rs`: event payload serialization (no credential fields)
- `config/outbound_webhooks.rs`: defaults, env precedence, TOML overlay

### Integration tests

- `tests/outbound_webhooks_e2e.rs` (new):
  - Create target → list → verify shape
  - Cross-user: user A cannot see user B's targets (404)
  - Delete target → list is empty
  - Toggle enabled → list_enabled reflects change
  - URL validation: reject non-allowlisted hosts at creation

### Manual test

1. Set `OUTBOUND_WEBHOOKS_ENABLED=true`
2. Set `OUTBOUND_WEBHOOKS_ALLOWLIST=webhook.site,your-domain.com`
3. Create a target pointing at `https://webhook.site/<your-id>`
4. Run a blueprint
5. Verify the POST arrives at webhook.site with the expected payload

---

## Step 8: Documentation

### Files

- `docs/architecture.md` — add outbound webhooks row in §1.3 table
- `docs/webhooks.md` — add outbound section
- `README.md` — add env vars to the configuration table
- `docs/examples/config.toml.example` — add `[outbound_webhooks]` example

### Acceptance

- [ ] All docs updated in the same commit (AGENTS.md §5)
- [ ] `cargo fmt` clean
- [ ] `cargo clippy` clean
- [ ] `cargo audit` clean

---

## Implementation order

1. **Step 1** (migration) — foundation, nothing depends on it yet
2. **Step 2** (DB repository) — needed by everything else
3. **Step 3** (config) — needed by dispatcher and routes
4. **Step 4** (dispatcher) — core logic
5. **Step 5** (hook into run lifecycle) — makes it actually fire
6. **Step 6** (HTTP routes) — makes it configurable
7. **Step 7** (tests) — verify everything
8. **Step 8** (docs) — same commit

Each step should be a separate commit. Do not commit until the user
explicitly asks (AGENTS.md §7).

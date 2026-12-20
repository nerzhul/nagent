# Implementation plan — X12 unified audit center

Step-by-step implementation guide. Follow the existing code patterns
exactly. Each step lists the files to modify and the acceptance
criteria. Run `cargo fmt`, `cargo build --all-targets`, `cargo clippy`,
`cargo test`, and `cargo audit` before considering the work done
(AGENTS.md §2).

---

## Goal

A read-only UI over `auth_events`, `tool_permissions`, runs, approvals
and `webhook_events` — "why did the agent do that", per autonomous
action. Observability only (AGENTS.md §9): no route dispatches an
agent, no mutation except revoking a tool permission (which already
exists via `DELETE /api/tool-permissions/:name`).

## Current state (verified 2026-12-20)

Existing data sources:
- **`auth_events`** — append-only audit trail (kind, provider, ip,
  user_agent, target_service, occurred_at). DB module: `events.rs`
  (only has `record()`, no query methods yet).
- **`tool_permissions`** — per-user permanent tool grants. Existing
  routes: `GET/DELETE /api/tool-permissions`.
- **`blueprint_runs`** — run history (status, source, result, error).
  Existing routes: `GET /api/blueprints/:name/runs`.
- **`pending_approvals`** — parked tool calls awaiting decision.
  Existing routes: `GET/POST /api/blueprints/:name/runs/:run_id/approvals`.
- **`webhook_events`** — inbound webhook delivery log. No query
  routes yet (only insert via the webhook receiver).
- **`outbound_webhooks`** — per-user outbound targets (shipped in
  `2257390`). Existing routes: `/api/outbound-webhooks*`.
- **`run_events`** — per-run event log. Existing routes:
  `GET /api/runs/:run_id/events`.

Existing UI patterns:
- Settings tabs: `settings-tools.js`, `settings-memory.js`, etc.
- Memory browser: `GET /api/memories` (metadata-only list + explicit
  detail)
- Tool permissions: `GET /api/tool-permissions` (list + revoke)

## Design decisions

- **Read-only**: the audit center is purely observational. The only
  mutation is revoking a tool permission (already exists).
- **Per-user scoping**: every query is `for_user`-scoped. A foreign
  user's data is indistinguishable from missing (404/empty).
- **No credentials**: audit rows carry names, statuses, outcomes,
  timestamps — never credentials, never full payloads (AGENTS.md §6).
- **Unified endpoint**: one `GET /api/audit` endpoint that aggregates
  across all sources, plus per-source detail endpoints.
- **UI**: new Settings tab "Audit" following the `settings-tools.js`
  pattern (Vue 3, `useApi`, `mountApp`).

---

## Step 1: DB query methods for `auth_events`

### Files

- `crates/nagent-db/src/events.rs` — add query methods
- `crates/nagent-db/src/types.rs` — add `AuthEventRow` if not present

### Changes

The `Events` module currently only has `record()`. Add:

```rust
impl Events {
    /// List auth events for a user, newest first, capped at `limit`.
    /// Optional `kind` filter (exact match). Optional `since` filter
    /// (RFC 3339 timestamp).
    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        limit: i64,
        kind: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<AuthEventRow>, Error>;
}
```

Add `AuthEventRow` to `types.rs` if not present:

```rust
#[derive(Debug, Clone)]
pub struct AuthEventRow {
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub kind: String,
    pub provider: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub target_service: Option<String>,
    pub occurred_at: DateTime<Utc>,
}
```

Both SQLite and Postgres variants needed. Follow the existing
`row_to_*` pattern in `webhook_events.rs`.

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo test -p nagent-db events` passes
- [ ] Unit test: insert events, list with filters, verify scoping

---

## Step 2: DB query methods for `webhook_events`

### Files

- `crates/nagent-db/src/webhook_events.rs` — add query methods

### Changes

Add a `list_for_user` method:

```rust
impl WebhookEvents {
    /// List webhook events for a user, newest first, capped at `limit`.
    /// Optional `status` filter (pending/processing/done/failed).
    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        limit: i64,
        status: Option<&str>,
    ) -> Result<Vec<WebhookEventRow>, Error>;
}
```

`WebhookEventRow` already exists in `types.rs`.

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo test -p nagent-db webhook_events` passes

---

## Step 3: Unified audit API — `GET /api/audit`

### Files

- `crates/nagent-server/src/audit/mod.rs` (new)
- `crates/nagent-server/src/audit/routes.rs` (new)
- `crates/nagent-server/src/http/mod.rs` — mount the routes

### Endpoint design

```
GET /api/audit?limit=50&source=all
  → aggregated recent activity across all sources

GET /api/audit/auth-events?limit=50&kind=&since=
  → auth_events detail

GET /api/audit/webhook-events?limit=50&status=
  → webhook_events detail

GET /api/audit/runs?limit=50&status=
  → blueprint_runs detail (reuses existing data)

GET /api/audit/approvals?limit=50&status=
  → pending_approvals detail
```

All routes on the **protected** subtree (require auth + CSRF).
All queries are `for_user`-scoped.

### `audit/mod.rs`

```rust
//! Unified audit center (X12) — read-only observability over
//! auth_events, tool_permissions, runs, approvals, webhook_events.
//! "Why did the agent do that" — per autonomous action.
//! Observability only (AGENTS.md §9): no agent dispatch, no mutation
//! except the pre-existing tool-permission revoke.

pub mod routes;
```

### `audit/routes.rs`

Follow the `tool_permissions/routes.rs` pattern exactly:

```rust
//! Unified audit center HTTP surface (X12).
//! Read-only: every route is GET. Per-user scoped. No credentials
//! in any response (AGENTS.md §6).

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::session::AuthUser;

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    #[serde(default = "default_limit")]
    pub limit: i64,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
}

fn default_limit() -> i64 { 50 }

pub fn build_audit_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/audit", get(audit_overview_handler))
        .route("/api/audit/auth-events", get(auth_events_handler))
        .route("/api/audit/webhook-events", get(webhook_events_handler))
        .route("/api/audit/runs", get(runs_handler))
        .route("/api/audit/approvals", get(approvals_handler))
        .with_state(state)
}

/// GET /api/audit — aggregated overview: recent activity counts +
/// latest items from each source.
async fn audit_overview_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let limit = q.limit.clamp(1, 200);
    let store = &state.auth.as_ref()
        .ok_or(AuthError::Internal("audit mounted without auth".into()))?
        .store;

    // Fetch latest from each source (capped at 5 each for overview)
    let auth_events = store.admin().events
        .list_for_user(user.id, 5, None, None).await
        .unwrap_or_default();
    let webhook_events = store.admin().webhook_events
        .list_for_user(user.id, 5, None).await
        .unwrap_or_default();

    // tool_permissions count
    let tool_perms = store.for_user(user.id)
        .tool_permissions().list().await
        .unwrap_or_default();

    Ok(Json(json!({
        "auth_events": auth_events.iter().map(|e| json!({
            "id": e.id.to_string(),
            "kind": e.kind,
            "provider": e.provider,
            "target_service": e.target_service,
            "occurred_at": e.occurred_at.to_rfc3339(),
        })).collect::<Vec<_>>(),
        "webhook_events": webhook_events.iter().map(|e| json!({
            "id": e.id.to_string(),
            "source": e.source,
            "event": e.event,
            "status": e.status,
            "received_at": e.received_at.to_rfc3339(),
        })).collect::<Vec<_>>(),
        "tool_permissions_count": tool_perms.len(),
    })).into_response())
}

/// GET /api/audit/auth-events — detailed auth event log.
async fn auth_events_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let limit = q.limit.clamp(1, 200);
    let store = &state.auth.as_ref()
        .ok_or(AuthError::Internal("audit mounted without auth".into()))?
        .store;

    let rows = store.admin().events
        .list_for_user(user.id, limit, q.kind.as_deref(), q.since.as_deref())
        .await
        .map_err(|e| AuthError::Internal(format!("auth_events query: {e}")))?;

    let data: Vec<serde_json::Value> = rows.iter().map(|e| json!({
        "id": e.id.to_string(),
        "kind": e.kind,
        "provider": e.provider,
        "ip": e.ip,
        "user_agent": e.user_agent,
        "target_service": e.target_service,
        "occurred_at": e.occurred_at.to_rfc3339(),
    })).collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// GET /api/audit/webhook-events — inbound webhook delivery log.
async fn webhook_events_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let limit = q.limit.clamp(1, 200);
    let store = &state.auth.as_ref()
        .ok_or(AuthError::Internal("audit mounted without auth".into()))?
        .store;

    let rows = store.admin().webhook_events
        .list_for_user(user.id, limit, q.status.as_deref())
        .await
        .map_err(|e| AuthError::Internal(format!("webhook_events query: {e}")))?;

    let data: Vec<serde_json::Value> = rows.iter().map(|e| json!({
        "id": e.id.to_string(),
        "source": e.source,
        "delivery_id": e.delivery_id,
        "event": e.event,
        "repo": e.repo,
        "status": e.status,
        "received_at": e.received_at.to_rfc3339(),
        "processed_at": e.processed_at.map(|t| t.to_rfc3339()),
        "error": e.error,
    })).collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// GET /api/audit/runs — blueprint run history.
/// Reuses the existing blueprints store.
async fn runs_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let limit = q.limit.clamp(1, 200);
    let store = &state.auth.as_ref()
        .ok_or(AuthError::Internal("audit mounted without auth".into()))?
        .store;

    // Use the existing blueprints run list — check the exact method
    // name in crates/nagent-db/src/blueprints.rs
    let rows = store.for_user(user.id)
        .blueprints()
        .list_runs(limit, q.status.as_deref())
        .await
        .map_err(|e| AuthError::Internal(format!("runs query: {e}")))?;

    let data: Vec<serde_json::Value> = rows.iter().map(|r| json!({
        "id": r.id.to_string(),
        "blueprint_id": r.blueprint_id,
        "status": r.status,
        "source": r.source,
        "created_at": r.created_at.to_rfc3339(),
        "finished_at": r.finished_at.map(|t| t.to_rfc3339()),
    })).collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// GET /api/audit/approvals — pending + decided approvals.
async fn approvals_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditQuery>,
) -> Result<Response, AuthError> {
    let limit = q.limit.clamp(1, 200);
    let store = &state.auth.as_ref()
        .ok_or(AuthError::Internal("audit mounted without auth".into()))?
        .store;

    // Check the exact method in crates/nagent-db/src/pending_approvals.rs
    let rows = store.for_user(user.id)
        .pending_approvals()
        .list(limit, q.status.as_deref())
        .await
        .map_err(|e| AuthError::Internal(format!("approvals query: {e}")))?;

    let data: Vec<serde_json::Value> = rows.iter().map(|r| json!({
        "id": r.id.to_string(),
        "tool_name": r.tool_name,
        "status": r.status,
        "decided_by": r.decided_by,
        "created_at": r.created_at.to_rfc3339(),
    })).collect();

    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}
```

**NOTE**: The exact method names (`list_runs`, `list` on
`pending_approvals`, etc.) need to be verified against the actual DB
modules. The implementer should check:
- `crates/nagent-db/src/blueprints.rs` for run listing methods
- `crates/nagent-db/src/pending_approvals.rs` for approval listing

If methods don't exist, add them following the existing patterns.

### Mount in `http/mod.rs`

Find the protected subtree construction (around line 353 where
`mount_memories` and `mount_tool_permissions` are merged) and add:

```rust
.merge(mount_audit(state.clone()))
```

And define:

```rust
/// Unified audit center (X12) — read-only observability routes.
/// Mounted on the protected subtree when auth is on.
fn mount_audit(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::audit::routes::build_audit_router(state)
}
```

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `GET /api/audit` returns aggregated overview
- [ ] `GET /api/audit/auth-events` returns filtered event list
- [ ] Cross-user: user A cannot see user B's events (empty/404)
- [ ] No credentials in any response field

---

## Step 4: Settings UI — Audit tab

### Files

- `crates/nagent-server/src/static/settings-audit.js` (new)
- `crates/nagent-server/src/static/settings-nav-view.js` — add tab entry
- `crates/nagent-server/src/static/index.html` — add mount point

### `settings-audit.js`

Follow the `settings-tools.js` pattern exactly:

```javascript
import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, isAuthenticated } from "/static/vue-support.js";

function formatDate(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

const AuditSettings = {
  setup() {
    const api = useApi();
    const authed = ref(isAuthenticated());
    const activeTab = ref("overview");
    const overview = ref(null);
    const authEvents = ref(null);
    const webhookEvents = ref(null);
    const runs = ref(null);
    const approvals = ref(null);
    const banner = ref("");
    const loading = ref(false);

    async function loadOverview() {
      loading.value = true;
      banner.value = "";
      try {
        const body = await api.get("/api/audit?limit=10");
        overview.value = body;
      } catch (e) {
        banner.value = e.message || "Failed to load audit overview.";
      } finally {
        loading.value = false;
      }
    }

    async function loadAuthEvents() {
      loading.value = true;
      try {
        const body = await api.get("/api/audit/auth-events?limit=50");
        authEvents.value = body.data || [];
      } catch (e) {
        banner.value = e.message || "Failed to load auth events.";
      } finally {
        loading.value = false;
      }
    }

    async function loadWebhookEvents() {
      loading.value = true;
      try {
        const body = await api.get("/api/audit/webhook-events?limit=50");
        webhookEvents.value = body.data || [];
      } catch (e) {
        banner.value = e.message || "Failed to load webhook events.";
      } finally {
        loading.value = false;
      }
    }

    async function loadRuns() {
      loading.value = true;
      try {
        const body = await api.get("/api/audit/runs?limit=50");
        runs.value = body.data || [];
      } catch (e) {
        banner.value = e.message || "Failed to load runs.";
      } finally {
        loading.value = false;
      }
    }

    async function loadApprovals() {
      loading.value = true;
      try {
        const body = await api.get("/api/audit/approvals?limit=50");
        approvals.value = body.data || [];
      } catch (e) {
        banner.value = e.message || "Failed to load approvals.";
      } finally {
        loading.value = false;
      }
    }

    function selectTab(tab) {
      activeTab.value = tab;
      if (tab === "overview") loadOverview();
      else if (tab === "auth") loadAuthEvents();
      else if (tab === "webhooks") loadWebhookEvents();
      else if (tab === "runs") loadRuns();
      else if (tab === "approvals") loadApprovals();
    }

    // Initial load
    loadOverview();

    return {
      authed, activeTab, overview, authEvents, webhookEvents,
      runs, approvals, banner, loading, selectTab, formatDate,
    };
  },
  template: `
    <div class="settings-audit">
      <h2>Audit Center</h2>
      <p class="audit-subtitle">Why did the agent do that — read-only observability.</p>

      <div v-if="banner" class="banner banner-error">{{ banner }}</div>

      <nav class="audit-tabs">
        <button :class="{ active: activeTab === 'overview' }" @click="selectTab('overview')">Overview</button>
        <button :class="{ active: activeTab === 'auth' }" @click="selectTab('auth')">Auth Events</button>
        <button :class="{ active: activeTab === 'webhooks' }" @click="selectTab('webhooks')">Webhooks</button>
        <button :class="{ active: activeTab === 'runs' }" @click="selectTab('runs')">Runs</button>
        <button :class="{ active: activeTab === 'approvals' }" @click="selectTab('approvals')">Approvals</button>
      </nav>

      <div v-if="loading" class="loading">Loading…</div>

      <!-- Overview tab -->
      <div v-if="activeTab === 'overview' && overview" class="audit-panel">
        <section>
          <h3>Recent Auth Events</h3>
          <table v-if="overview.auth_events?.length">
            <thead><tr><th>Kind</th><th>Provider</th><th>Service</th><th>When</th></tr></thead>
            <tbody>
              <tr v-for="e in overview.auth_events" :key="e.id">
                <td>{{ e.kind }}</td>
                <td>{{ e.provider }}</td>
                <td>{{ e.target_service || "—" }}</td>
                <td>{{ formatDate(e.occurred_at) }}</td>
              </tr>
            </tbody>
          </table>
          <p v-else class="empty">No auth events yet.</p>
        </section>
        <section>
          <h3>Recent Webhook Deliveries</h3>
          <table v-if="overview.webhook_events?.length">
            <thead><tr><th>Source</th><th>Event</th><th>Status</th><th>When</th></tr></thead>
            <tbody>
              <tr v-for="e in overview.webhook_events" :key="e.id">
                <td>{{ e.source }}</td>
                <td>{{ e.event || "—" }}</td>
                <td>{{ e.status }}</td>
                <td>{{ formatDate(e.received_at) }}</td>
              </tr>
            </tbody>
          </table>
          <p v-else class="empty">No webhook deliveries yet.</p>
        </section>
        <section>
          <h3>Tool Permissions</h3>
          <p>{{ overview.tool_permissions_count }} permanent grant(s).</p>
        </section>
      </div>

      <!-- Auth Events tab -->
      <div v-if="activeTab === 'auth'" class="audit-panel">
        <table v-if="authEvents?.length">
          <thead><tr><th>Kind</th><th>Provider</th><th>IP</th><th>Service</th><th>When</th></tr></thead>
          <tbody>
            <tr v-for="e in authEvents" :key="e.id">
              <td>{{ e.kind }}</td>
              <td>{{ e.provider }}</td>
              <td>{{ e.ip || "—" }}</td>
              <td>{{ e.target_service || "—" }}</td>
              <td>{{ formatDate(e.occurred_at) }}</td>
            </tr>
          </tbody>
        </table>
        <p v-else-if="!loading" class="empty">No auth events.</p>
      </div>

      <!-- Webhook Events tab -->
      <div v-if="activeTab === 'webhooks'" class="audit-panel">
        <table v-if="webhookEvents?.length">
          <thead><tr><th>Source</th><th>Event</th><th>Repo</th><th>Status</th><th>When</th></tr></thead>
          <tbody>
            <tr v-for="e in webhookEvents" :key="e.id">
              <td>{{ e.source }}</td>
              <td>{{ e.event || "—" }}</td>
              <td>{{ e.repo || "—" }}</td>
              <td>{{ e.status }}</td>
              <td>{{ formatDate(e.received_at) }}</td>
            </tr>
          </tbody>
        </table>
        <p v-else-if="!loading" class="empty">No webhook events.</p>
      </div>

      <!-- Runs tab -->
      <div v-if="activeTab === 'runs'" class="audit-panel">
        <table v-if="runs?.length">
          <thead><tr><th>Blueprint</th><th>Status</th><th>Source</th><th>Started</th><th>Finished</th></tr></thead>
          <tbody>
            <tr v-for="r in runs" :key="r.id">
              <td>{{ r.blueprint_id }}</td>
              <td>{{ r.status }}</td>
              <td>{{ r.source || "—" }}</td>
              <td>{{ formatDate(r.created_at) }}</td>
              <td>{{ formatDate(r.finished_at) }}</td>
            </tr>
          </tbody>
        </table>
        <p v-else-if="!loading" class="empty">No runs yet.</p>
      </div>

      <!-- Approvals tab -->
      <div v-if="activeTab === 'approvals'" class="audit-panel">
        <table v-if="approvals?.length">
          <thead><tr><th>Tool</th><th>Status</th><th>Decided by</th><th>When</th></tr></thead>
          <tbody>
            <tr v-for="a in approvals" :key="a.id">
              <td>{{ a.tool_name }}</td>
              <td>{{ a.status }}</td>
              <td>{{ a.decided_by || "—" }}</td>
              <td>{{ formatDate(a.created_at) }}</td>
            </tr>
          </tbody>
        </table>
        <p v-else-if="!loading" class="empty">No approvals yet.</p>
      </div>
    </div>
  `,
};

mountApp("#settings-audit", AuditSettings);
```

### Wire into settings navigation

In `settings-nav-view.js`, add an entry for the Audit tab following
the existing pattern for Tools/Memory/etc.

In `index.html`, add the mount point:
```html
<div id="settings-audit" hidden></div>
```

And add the script tag:
```html
<script type="module" src="/static/settings-audit.js"></script>
```

### Acceptance

- [ ] Audit tab appears in Settings navigation
- [ ] Overview tab shows recent activity from all sources
- [ ] Each detail tab loads and renders its data
- [ ] Empty states render correctly
- [ ] No console errors
- [ ] Zero comments in the JS file (AGENTS.md §4)

---

## Step 5: Tests

### Unit tests (DB layer)

- `events.rs`: `list_for_user` with kind filter, since filter, limit
- `webhook_events.rs`: `list_for_user` with status filter
- Cross-user isolation: user A cannot query user B's data

### Integration tests

- `tests/audit_e2e.rs` (new):
  - `GET /api/audit` returns 200 with expected shape
  - `GET /api/audit/auth-events` returns filtered list
  - Cross-user: user A gets empty/404 for user B's data
  - Unauthenticated: 401
  - No credentials in any response field

### Acceptance

- [ ] `cargo test -p nagent-db` passes
- [ ] `cargo test -p nagent-server audit` passes
- [ ] e2e: cross-user isolation verified

---

## Step 6: Documentation

### Files

- `docs/architecture.md` — add audit center row in §1.3 table
- `README.md` — no new env vars (uses existing auth config)

### Acceptance

- [ ] Docs updated in the same commit (AGENTS.md §5)
- [ ] `cargo fmt` clean
- [ ] `cargo clippy` clean
- [ ] `cargo audit` clean
- [ ] Zero warnings on `cargo build --all-targets`
- [ ] Zero comments in JS/CSS/HTML (AGENTS.md §4)

---

## Implementation order

1. **Step 1** (auth_events query methods) — foundation
2. **Step 2** (webhook_events query methods) — foundation
3. **Step 3** (unified API routes) — core backend
4. **Step 4** (Settings UI) — frontend
5. **Step 5** (tests) — verify everything
6. **Step 6** (docs) — same commit

## Risks

| Risk | Mitigation |
|---|---|
| Missing DB query methods | Check each DB module first; add methods following existing patterns |
| Credential leakage in responses | Audit every response field against AGENTS.md §6; never return raw payloads |
| Cross-user data leakage | Every query must be `for_user`-scoped; e2e test for isolation |
| UI pattern drift | Follow `settings-tools.js` exactly — same imports, same `mountApp` pattern |
| Performance on large tables | `limit` clamped to 200; indexes exist on `user_id` and `occurred_at` |
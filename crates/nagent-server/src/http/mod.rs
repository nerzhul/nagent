//! `http/` — HTTP transport plumbing.
//!
//! Pure plumbing: security headers, the static frontend embedding, the
//! `/api/features` discovery endpoint, the axum middleware shared by
//! every `/v1/*` route, and the [`build_router`] composition root that
//! stitches every per-subsystem subtree into a single `axum::Router`.
//!
//! Subsystems (LLM proxy, agents, documents, chat-sessions,
//! auth, credentials, `/api/features`, `/api/voice/token`) each
//! contribute a `mount_*` helper. [`build_router`] reads top-to-bottom:
//! public subtree → optional protected subtrees → auth subtree (when
//! `auth.enabled = true`) → outermost security-header + access-log
//! layers.
//!
//! There is no STT/TTS subtree: the voice pipeline runs only in the
//! standalone `nagent-voice-service` binary —
//! this server never serves `/ws` or `/v1/audio/*`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};

use crate::AppState;

pub mod features;
pub mod llm_guards;
pub mod misc;
pub mod origin_guard;
pub mod security_headers;
pub mod static_assets;
pub mod voice_token;

// The `build_llm_rate_limiter` / `llm_auth_middleware` /
// `llm_rate_limit_middleware` helpers live in [`llm_guards`] (the
// shared envelope around the `/v1/*` subtree) but are re-exported at
// the `http::` level so `main.rs` does not need to know about the
// internal split.
pub use llm_guards::{build_llm_rate_limiter, llm_auth_middleware, llm_rate_limit_middleware};

/// Feature-gated sub-router for the merge chains in [`build_router`]:
/// builds `$builder(state.clone())` when the cargo feature is enabled,
/// an empty router otherwise, so the `.merge(...)` calls stay
/// unconditional.
macro_rules! feature_gated_router {
    ($feature:literal, $name:ident, $builder:path, $state:expr) => {
        #[cfg(feature = $feature)]
        let $name = $builder($state.clone());
        #[cfg(not(feature = $feature))]
        let $name = axum::Router::new();
    };
}

/// Build the axum router around [`AppState`]. Exposed for tests.
///
/// When `auth.enabled = true` the router applies the [`RequireAuth`]
/// middleware  to every endpoint **except** a small set of
/// public carve-outs: the index page, `/static/*`, `/healthz`,
/// `/api/version`, and the auth login routes. The carve-out exists
/// so the browser can fetch the login page and submit credentials
/// without already being authenticated. Everything else —
/// `/v1/chat/completions`, agents, `/api/me`, `/api/auth/logout`,
/// `/api/voice/token` — requires a valid session cookie
/// (or `Authorization: Bearer <session-id>`).
///
/// When `auth.enabled = false` the router is unchanged: no
/// `RequireAuth` layer is installed anywhere and the pre-/// single-user trust boundary holds.
///
/// ## Plan S-1: HTTP transport guardrails
///
/// The protected subtree is wrapped in two `tower-http` layers:
///
/// - `DefaultBodyLimit::max([server.limits].body_limit_bytes)`
///   rejects oversized request bodies with `413 Payload Too
///   Large` before they reach a handler. The default (2 MiB)
///   matches axum's built-in limit, but is operator-overridable.
///   `/v1/documents` further overrides this cap to
///   `[documents].max_file_size_bytes` so PDF uploads up to that
///   size reach the handler (see `mount_documents` — the inner
///   `DefaultBodyLimit` layer wins over the outer one because
///   `RequestBodyLimit` is `insert`-overwritten during request
///   processing).
/// - `TimeoutLayer::new([server.limits].request_timeout_ms)`
///   cancels non-streaming requests that exceed the configured
///   timeout, so streaming (`/v1/chat/completions` SSE) stays
///   exempt.
///
/// The public subtree (`/`, `/static/*`, `/healthz`,
/// `/api/version`) is intentionally **not** wrapped — those routes
/// are cheap, server-reachable, and bounded by the static file
/// size cap (R-1).
///
/// [`RequireAuth`]: crate::auth::middleware::require_auth_middleware
pub fn build_router(state: Arc<AppState>) -> Router {
    // Always-on security headers applied to *every* response (static
    // frontend, health checks, version probe, LLM proxy,
    // auth subtree). Applied as the outermost layer on the merged
    // router so a single header copy runs regardless of which
    // subtree handled the request.
    let security_layers = (
        security_headers::security_headers_layer(),
        security_headers::referrer_policy_layer(),
        security_headers::nosniff_layer(),
    );

    // These endpoints stay reachable even when `auth.enabled = true`
    // so the browser can load the login page, fetch its assets,
    // submit credentials, and have ops tooling (health probes,
    // version probes) keep working. The auth login routes are
    // merged into `public` further down.
    let mut public = Router::new()
        // `/` and `/index.html` both serve the same shell; the
        // explicit alias catches crawlers / link-checkers that
        // probe `/index.html` directly.
        .route("/", get(misc::index_handler))
        .route("/index.html", get(misc::index_handler))
        .route("/healthz", get(misc::healthz))
        .route("/metrics", get(misc::metrics_handler))
        .route("/api/version", get(misc::version_handler))
        .route("/static/{*path}", get(misc::static_path_handler));

    // inbound webhook receiver
    // `POST /api/webhooks/{source}`. Public on purpose — the provider's
    // HMAC signature is the credential — with its own body cap and
    // per-IP rate limit inside the sub-router. Mounted only when the
    // webhooks state exists (enabled + auth DB, since the repo →
    // owner mapping reads the per-user vault).
    if state.webhooks.is_some() {
        public = public.merge(crate::webhooks::routes::build_webhooks_router(
            state.clone(),
        ));
    }

    // Each subsystem contributes its own `mount_*` helper that returns
    // a Router pre-wrapped in the shared CORS / rate-limit / bearer-auth
    // envelope (when applicable). The global `RequireAuth` layer is
    // applied below, after we know whether auth is enabled.
    //
    // Every handler extracts its sub-state through
    // `FromRef<Arc<AppState>>`, so the whole tree keeps the
    // `Router<Arc<AppState>>` type. Start from `mount_features`
    // (which already returns `Router<Arc<AppState>>`) so axum
    // infers the state type from that branch's signature rather
    // than from the first `State<T>` extractor on a fresh `Router`.
    let mut protected: Router<Arc<AppState>> = mount_features(state.clone());

    // `GET /api/voice/token` — mints the browser JWT for the external
    // voice service. There is no embedded voice
    // mode: the main server never serves `/ws` or `/v1/audio/*`, those
    // routes live in the `nagent-voice-service` binary.
    protected = protected.merge(voice_token::build_voice_token_router(state.clone()));

    if state.agents.is_some() {
        protected = protected.merge(mount_agents(state.clone()));
    }

    // per-user MCP server registry. Mounted
    // when the `mcp-agent` feature is on (the routes need `state.mcp`).
    #[cfg(feature = "mcp-agent")]
    if state.mcp.is_some() {
        protected = protected.merge(mount_mcp(state.clone()));
    }

    if state.llm.is_some() {
        protected = protected.merge(mount_llm_proxy(state.clone()));
    }

    if state.documents.is_some() {
        protected = protected.merge(mount_documents(state.clone()));
    }

    if state.chat_sessions.is_some() {
        protected = protected.merge(mount_chat_sessions(state.clone()));
    }

    // reminders + timers + the
    // `/api/events` push WebSocket. Mounted when the reminders state
    // exists (`[reminders].enabled = true` + auth DB).
    if state.reminders.is_some() {
        protected = protected.merge(crate::reminders::routes::build_reminders_router(
            state.clone(),
        ));
    }

    // Two `tower-http` layers wrap the protected subtree:
    //
    // - `DefaultBodyLimit::max(body_limit_bytes)` rejects oversized
    //   request bodies with `413 Payload Too Large` before they reach
    //   a handler. Applied to the whole subtree so every `/v1/*` and
    //   `/api/*` POST inherits it; `mount_documents` then installs an
    //   INNER `DefaultBodyLimit::max(documents.max_file_size_bytes)`
    //   on the documents subtree so PDF uploads up to the
    //   documents cap reach the handler instead of being chopped at
    //   the transport layer with an opaque axum Multipart parse
    //   error. The handler enforces the documents cap precisely
    //   and surfaces a `FileTooLarge { got, max }` 413 with a
    //   user-friendly message.
    // - `TimeoutLayer::new(request_timeout_ms)` cancels non-streaming
    //   requests that exceed the configured timeout. SSE
    //   (`/v1/chat/completions`) stays exempt — the LLM client
    //   already bounds the SSE stream.
    let body_limit_bytes = state.config.limits.body_limit_bytes;
    let request_timeout = Duration::from_millis(state.config.limits.request_timeout_ms);
    let s1_layers = (
        DefaultBodyLimit::max(body_limit_bytes),
        tower_http::timeout::TimeoutLayer::new(request_timeout),
    );
    let protected = protected.layer(s1_layers);

    // The middleware validates `Origin` on every state-changing route
    // (POST/PUT/PATCH/DELETE) and `Host` on every request. GET /
    // HEAD / OPTIONS are exempt from the Origin check (the browser
    // fetches those without an Origin header).
    let protected = protected.layer(axum::middleware::from_fn_with_state(
        state.clone(),
        origin_guard::origin_guard_middleware,
    ));

    // When `auth.enabled = true`:
    // - login routes (`/api/auth/login/*`) live in `public` so they
    // are reachable without a session;
    // - protected identity routes (`/api/me`, `/api/auth/logout`,
    // passkey register start/finish) live in `protected`;
    // - `protected` is wrapped with `RequireAuth` so anonymous
    // requests get `401 authentication required`.
    // When `auth.enabled = false`: nothing is mounted; the server
    // keeps the single-user trust boundary.
    if state.config.auth.enabled {
        let auth_state = state
            .auth
            .clone()
            .expect("auth must be Some when auth is enabled");
        let auth_layer = axum::middleware::from_fn_with_state(
            auth_state.clone(),
            crate::auth::middleware::require_auth_middleware,
        );
        let login = crate::auth::router::build_public_auth_router(state.clone());
        let identity = crate::auth::router::build_protected_auth_router(state.clone());
        let credentials_routes =
            crate::credentials::routes::build_protected_credentials_router(state.clone());
        // the CalDAV setup-only probe
        // endpoint is mounted in its own router so the
        // generic `ProbeState<CalDavAgentConfig>` newtype does
        // not have to live inside the credentials router's
        // `CredentialState` (a per-feature field on a
        // shared struct would be a code smell — see
        // `crate::probe` for the abstraction). The probe
        // router is feature-gated on `caldav-agent`.
        feature_gated_router!(
            "caldav-agent",
            caldav_probe_routes,
            crate::credentials::caldav_probe::build_caldav_probe_router,
            state
        );
        feature_gated_router!(
            "email-agent",
            email_probe_routes,
            crate::credentials::email_probe::build_email_probe_router,
            state
        );
        // the GitHub setup-only probe endpoint
        // is mounted the same way as the CalDAV / email probes —
        // feature-gated on `github-agent`, empty router otherwise.
        feature_gated_router!(
            "github-agent",
            github_probe_routes,
            crate::credentials::github_probe::build_github_probe_router,
            state
        );
        // the repo-access probe
        // (`POST /api/integrations/github/probe-repo`, reads the
        // vault PAT) and the pure-API PR dashboard
        // (`GET /api/integrations/github/prs…`) — same
        // `github-agent` gate as the token probe.
        feature_gated_router!(
            "github-agent",
            github_probe_repo_routes,
            crate::credentials::github_probe_repo::build_github_probe_repo_router,
            state
        );
        feature_gated_router!(
            "github-agent",
            github_api_routes,
            crate::credentials::github_api::build_github_api_router,
            state
        );
        // named GitHub accounts CRUD
        // (`GET/POST /api/integrations/github/accounts`,
        // `DELETE …/accounts/{name}`) — the `github.accounts`
        // multi-token vault blob is managed only through these
        // endpoints, never echoed back (AGENTS.md §6).
        feature_gated_router!(
            "github-agent",
            github_accounts_routes,
            crate::credentials::github_accounts::build_github_accounts_router,
            state
        );
        // named metrics endpoints CRUD (HL13) — the
        // `metrics.endpoints` vault blob (mTLS PEM material) is
        // managed only through these endpoints, never echoed back
        // (AGENTS.md §6).
        feature_gated_router!(
            "metrics-agent",
            metrics_endpoints_routes,
            crate::credentials::metrics_endpoints::build_metrics_endpoints_router,
            state
        );
        // the Shortcut setup-only probe endpoint
        // is mounted the same way as the GitHub probe —
        // feature-gated on `shortcut-api`, empty router otherwise.
        feature_gated_router!(
            "shortcut-api",
            shortcut_probe_routes,
            crate::credentials::shortcut_probe::build_shortcut_probe_router,
            state
        );
        // Teams probe (`POST /api/integrations/shortcut/probe-teams`,
        // token in the request body) — feeds the integrations UI's
        // "Default team" dropdown before the token is saved to the
        // vault. Same `shortcut-api` gate as the token probe.
        feature_gated_router!(
            "shortcut-api",
            shortcut_probe_teams_routes,
            crate::credentials::shortcut_probe::build_shortcut_probe_teams_router,
            state
        );
        // Workflows probe (`POST /api/integrations/shortcut/probe-workflows`,
        // token in the request body) — feeds the integrations UI's
        // "Default workflow state" dropdown before the token is saved
        // to the vault. Same `shortcut-api` gate as the token probe.
        feature_gated_router!(
            "shortcut-api",
            shortcut_probe_workflows_routes,
            crate::credentials::shortcut_probe::build_shortcut_probe_workflows_router,
            state
        );
        // Pure-API dashboard endpoints for the "Stories" tab
        // (`GET /api/integrations/shortcut/stories…`) — same
        // `shortcut-api` gate as the probe: they read the
        // caller's vault token and call the Shortcut API
        // directly, never through the LLM.
        feature_gated_router!(
            "shortcut-api",
            shortcut_api_routes,
            crate::credentials::shortcut_api::build_shortcut_api_router,
            state
        );
        let protected_with_auth = protected
            .merge(identity)
            .merge(credentials_routes)
            .merge(caldav_probe_routes)
            .merge(email_probe_routes)
            .merge(github_probe_routes)
            .merge(github_probe_repo_routes)
            .merge(github_api_routes)
            .merge(github_accounts_routes)
            .merge(metrics_endpoints_routes)
            .merge(shortcut_probe_routes)
            .merge(shortcut_probe_teams_routes)
            .merge(shortcut_probe_workflows_routes)
            .merge(shortcut_api_routes)
            .merge(mount_memories(state.clone()))
            .merge(mount_project_memories(state.clone()))
            .merge(mount_skills(state.clone()))
            .merge(mount_notifications(state.clone()))
            .merge(mount_link_preview(state.clone()))
            .merge(mount_tool_permissions(state.clone()))
            .merge(mount_audit())
            .merge(mount_prompt_presets())
            .merge(mount_blueprints(state.clone()))
            .merge(mount_scheduler(state.clone()))
            .merge(mount_webhook_bindings(state.clone()))
            .merge(mount_outbound_webhooks(state.clone()))
            .merge(mount_monitors(state.clone()))
            .merge(mount_specs(state.clone()))
            .merge(mount_sandboxes(state.clone()))
            .merge(mount_llm_providers())
            .layer(auth_layer);
        // Layer order is applied bottom-up; the LAST `.layer()`
        // becomes the OUTERMOST. The access log is the outermost
        // so it sees the final response status (after `RequireAuth`
        // and the security-header layers have run) and the
        // `ConnectInfo` IP from the axum server. Security headers
        // are second-outermost so they can mutate the response
        // before the access log snapshots the status.
        public
            .merge(login)
            .merge(protected_with_auth)
            .layer(security_layers)
            .layer(axum::middleware::from_fn(
                security_headers::access_log_middleware,
            ))
            .with_state(state)
    } else {
        public
            .merge(protected)
            .layer(security_layers)
            .layer(axum::middleware::from_fn(
                security_headers::access_log_middleware,
            ))
            .with_state(state)
    }
}

/// Wrap a Router with the shared `/v1/*` envelope: bearer-auth gate
/// (driven by the operator-configured `[llm]` block), per-IP rate
/// limit (shared across every `/v1/*` subtree), and CORS layer.
fn v1_envelope(state: &Arc<AppState>, router: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    let cors_origins = state
        .llm
        .as_ref()
        .map(|l| l.client.cfg().cors_allow_origins.clone())
        .unwrap_or_default();
    let cors = security_headers::cors_layer(&cors_origins);
    let llm_limiter = state
        .llm
        .as_ref()
        .map(|l| l.rate_limiter.clone())
        .unwrap_or_else(|| {
            // No LLM proxy wired — the envelope is unused, so any
            // limiter would do; build a permissive default so a
            // future code path that mounts the envelope without an
            // LLM still works (the auth middleware will gate before
            // it).
            crate::rate_limit::RateLimiter::new(crate::rate_limit::RateLimitPolicy::llm(0))
        });
    // Auth always reads from the global `LlmConfig` so operators can
    // gate `/v1/*` without enabling the LLM proxy — the two
    // subsystems share the `[llm]` table on purpose so there is one
    // source of truth for "is this server public?".
    let llm_cfg = Arc::new(state.config.llm.clone());
    router
        .layer(axum::middleware::from_fn(move |req, next| {
            let cfg = llm_cfg.clone();
            async move { llm_auth_middleware(Some(cfg), req, next).await }
        }))
        .layer(axum::middleware::from_fn(move |req, next| {
            let limiter = llm_limiter.clone();
            async move { llm_rate_limit_middleware(limiter, req, next).await }
        }))
        .layer(cors)
}

/// `GET /api/features` — feature discovery for the frontend. Mounted at
/// the protected subtree level so it benefits from `RequireAuth` when
/// auth is enabled. The handler is cheap and stateless, so it does not
/// need its own rate limit / CORS envelope.
fn mount_features(state: Arc<AppState>) -> Router<Arc<AppState>> {
    features::build_features_router(state)
}

/// System prompt preset library (plan P2-1 A3): `GET /api/prompt-presets`
/// and `GET /api/prompt-presets/{name}`. Mounted on the protected
/// subtree like `mount_features`: the catalogue is never sensitive, but
/// it is operator-configured content, so it stays behind the auth
/// boundary when auth is on.
fn mount_prompt_presets() -> Router<Arc<AppState>> {
    crate::prompt_presets::build_prompt_presets_router()
}

/// Agents routes — `GET /v1/agents` and `GET /v1/agents/{name}/schema`
/// (read-only catalog; no invoke route in any build, AGENTS.md §9).
///
/// Gated independently from the LLM proxy so disabling the LLM proxy
/// leaves no trace of the agent HTTP routes when both are off.
fn mount_agents(state: Arc<AppState>) -> Router<Arc<AppState>> {
    // AGENTS.md §9: read-only agent surface only — no route dispatches
    // to an agent by name in any build; agents run in-process inside
    // the tool loop / blueprint runtime.
    let agents_app = Router::new()
        .route("/v1/agents", get(crate::llm::agents_list))
        .route(
            "/v1/agents/{name}/schema",
            get(crate::agents::routes::agent_schema),
        );
    v1_envelope(&state, agents_app)
}

/// Link preview — `POST /api/chat/link-preview` (AGENTS.md §9:
/// dedicated endpoint with a fixed `link_preview` agent, no
/// name-from-URL dispatch). Same mounting contract as
/// `mount_memories`: only fires inside the `auth.enabled` block.
fn mount_link_preview(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::link_preview::build_link_preview_router(state)
}

/// MCP server registry routes — `/v1/mcp/servers*` (plan
/// 1796030114001 phase 2).
#[cfg(feature = "mcp-agent")]
fn mount_mcp(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let app = crate::mcp::routes::build_mcp_router(state.clone());
    v1_envelope(&state, app)
}

/// LLM proxy — `POST /v1/chat/completions` and `GET /v1/models`.
fn mount_llm_proxy(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let llm_app = Router::new()
        .route("/v1/chat/completions", post(crate::llm::chat_completions))
        .route("/v1/models", get(crate::llm::models_list));
    v1_envelope(&state, llm_app)
}

/// Document uploads + downloads — share the LLM proxy's CORS /
/// rate-limit envelope. Mounted only when the `documents` cargo
/// feature is on AND the runtime flag is on AND the auth DB is
/// reachable (so the table exists). `state.documents` is `Some` iff
/// all three are true.
///
/// ## Plan S-1b: body-limit override on the documents subtree
///
/// The protected subtree installs `DefaultBodyLimit::max(
/// [server.limits].body_limit_bytes)` (2 MiB default) on every
/// `/v1/*` and `/api/*` POST to keep oversized payloads from
/// reaching a handler. That cap is the right knob for the LLM
/// proxy and the agents endpoints — but `/v1/documents` needs to
/// accept uploads up to `[documents].max_file_size_bytes` (20 MiB
/// default), and rejecting a 3 MiB PDF at the transport layer
/// surfaces an opaque `400 Bad Request — "Error parsing
/// multipart/form-data request"` (axum's `MultipartError` body)
/// that hides the actionable size limit.
///
/// We override the limit INSIDE `mount_documents` so the
/// inner-most `DefaultBodyLimit::max(documents_max_file_size_bytes)`
/// runs AFTER the outer `DefaultBodyLimit::max(body_limit_bytes)`
/// during request processing. Layers mutate the
/// `RequestBodyLimit` extension via `insert` (last-writer-wins);
/// the inner layer therefore wins for documents routes while the
/// outer layer still caps the rest of the protected subtree. The
/// handler in `documents::routes::upload_handler` then enforces
/// `max_file_size_bytes` precisely with a structured
/// `FileTooLarge { got, max }` response that the frontend can
/// surface verbatim.
fn mount_documents(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let documents_app = crate::documents::routes::build_documents_router(state.clone());
    let documents_body_cap = state.config.documents.max_file_size_bytes;
    v1_envelope(
        &state,
        documents_app.layer(DefaultBodyLimit::max(documents_body_cap)),
    )
}

/// `POST /v1/chat/session` — server-bound chat-session id mint. Mounted
/// independently of `[documents].enabled` because the SEV 2 binding is a
/// general-purpose feature (chat-history scoping may use it later).
/// Reachable only when `state.chat_sessions.is_some()`, which is true
/// iff auth is enabled.
fn mount_chat_sessions(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let chat_session_app = crate::documents::routes::build_chat_session_router(state.clone());
    v1_envelope(&state, chat_session_app)
}

/// Memory audit / forget routes — `GET /api/memories` and
/// `DELETE /api/memories/{id}`. Mounted
/// under the auth-protected subtree (`RequireAuth` + CSRF
/// middleware) so the SPA can list + forget without a separate
/// envelope. The router is a no-op when `auth.enabled = false`
/// because the call site only fires in the `if
/// state.config.auth.enabled { ... }` block.
fn mount_memories(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::memories::routes::build_memories_router(state)
}

/// Per-project learned-memory browser (X5, plan 1797586592010
/// §5.4): `GET /api/project-memories*` (list / search / summaries /
/// export) + `GET/PATCH/DELETE /api/project-memories/{id}`. Same
/// mounting contract as `mount_memories`: only fires inside the
/// `auth.enabled` block, so the protected subtree's `RequireAuth` +
/// CSRF middleware applies automatically.
fn mount_project_memories(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::project_memories::routes::build_project_memories_router(state)
}

/// Per-user skills CRUD — `GET/POST /api/skills`,
/// `PUT/DELETE /api/skills/{name}`. Same mounting contract as `mount_memories`:
/// only fires inside the `auth.enabled` block, so the protected subtree's
/// `RequireAuth` + CSRF middleware applies automatically.
fn mount_skills(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::skills::routes::build_skills_router(state)
}

/// Unified notification center (N7) — `GET /api/notifications`,
/// `POST /api/notifications/{id}/read`,
/// `POST /api/notifications/read-all`. Same mounting contract as
/// `mount_skills`: only fires inside the `auth.enabled` block, so the
/// protected subtree's `RequireAuth` + CSRF middleware applies
/// automatically. Mounts nothing when there is no auth DB (no
/// `NotificationsState`).
fn mount_notifications(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.notifications.is_none() {
        return Router::new();
    }
    crate::notifications::routes::build_notifications_router(state)
}

/// Permanent tool permissions — `GET /api/tool-permissions` and
/// `DELETE /api/tool-permissions/{tool_name}`.
/// Same mounting contract as `mount_memories`: only fires inside the
/// `auth.enabled` block, so the protected subtree's `RequireAuth` +
/// CSRF middleware applies automatically. Mounts nothing when the
/// operator kill-switch `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false`
/// is set.
fn mount_tool_permissions(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::tool_permissions::routes::build_tool_permissions_router(state)
}

/// Unified audit center (X12) — `GET /api/audit*` read-only
/// observability over auth events, webhook deliveries, runs,
/// approvals and tool grants. Same mounting contract as
/// `mount_tool_permissions`: only fires inside the `auth.enabled`
/// block, so the protected subtree's `RequireAuth` + CSRF middleware
/// applies automatically.
fn mount_audit() -> Router<Arc<AppState>> {
    crate::audit::routes::build_audit_router()
}

/// Blueprints + tasks — `/api/blueprints*`, `/api/tasks*` (plan
/// 1796228370881). Same mounting contract as `mount_memories`: only
/// fires inside the `auth.enabled` block, so the protected subtree's
/// `RequireAuth` + CSRF middleware applies automatically. Mounts
/// nothing when `[blueprints].enabled = false` (no `BlueprintsState`).
fn mount_blueprints(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.blueprints.is_none() {
        return Router::new();
    }
    crate::blueprints::routes::build_blueprints_router(state)
}

/// Cron scheduler over tasks — `/api/schedules`,
/// `/api/tasks/{name}/schedule*`. Same
/// mounting contract as `mount_blueprints`: only fires inside the
/// `auth.enabled` block, so the protected subtree's `RequireAuth` +
/// CSRF middleware applies automatically. Mounts nothing when
/// `[scheduler].enabled = false` or blueprints are off (no
/// `SchedulerState`).
fn mount_scheduler(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.scheduler.is_none() {
        return Router::new();
    }
    crate::scheduler::routes::build_scheduler_router(state)
}

/// Webhook bindings — `/api/webhook-bindings*`. Same mounting contract as `mount_scheduler`: only fires inside
/// the `auth.enabled` block. Mounts nothing when the drain is off
/// (no `DrainState`: `[webhooks].drain_enabled = false` or blueprints
/// off) — bindings are only actionable while the drain runs.
fn mount_webhook_bindings(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.webhook_drain.is_none() {
        return Router::new();
    }
    crate::webhooks::bindings::build_bindings_router(state)
}

/// Outbound webhook targets — `/api/outbound-webhooks*` (X13). Same
/// mounting contract as `mount_webhook_bindings`: only fires inside
/// the `auth.enabled` block. Mounts nothing when
/// `[outbound_webhooks].enabled = false` (the master switch — the
/// dispatcher is not built either, so there is nothing to manage).
fn mount_outbound_webhooks(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if !state.config.outbound_webhooks.enabled {
        return Router::new();
    }
    crate::webhooks::outbound_routes::build_outbound_webhooks_router(state)
}

/// Polling monitors — `/api/monitors*`. Same
/// mounting contract as `mount_scheduler`: only fires inside the
/// `auth.enabled` block. Mounts nothing when `[monitors].enabled =
/// false` or blueprints are off (no `MonitorsState`).
fn mount_monitors(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.monitors.is_none() {
        return Router::new();
    }
    crate::monitors::routes::build_monitors_router(state)
}

/// Specs — `/api/specs*`. Same mounting
/// contract as `mount_monitors`: only fires inside the `auth.enabled`
/// block. Mounts nothing when `[specs].enabled = false` or the
/// sandboxes subsystem is off (no `SpecsState`).
fn mount_specs(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.specs.is_none() {
        return Router::new();
    }
    crate::specs::routes::build_specs_router(state)
}

/// Per-user dev sandboxes — `/api/sandboxes*` plus the
/// `/v1/chat/session/{sid}` sandbox attach routes. Same mounting contract as `mount_blueprints`: only
/// fires inside the `auth.enabled` block, so the protected subtree's
/// `RequireAuth` + CSRF middleware applies automatically. Mounts
/// nothing when `[sandboxes].enabled = false` (no `SandboxesState`).
fn mount_sandboxes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    crate::sandboxes::routes::build_sandboxes_router(state)
}

/// Per-user LLM provider registry — `GET/POST /api/llm/providers`,
/// `PATCH/DELETE /api/llm/providers/{name}`. Same mounting contract as `mount_blueprints`: only fires inside
/// the `auth.enabled` block, so the protected subtree's `RequireAuth`
/// + CSRF middleware applies automatically.
fn mount_llm_providers() -> Router<Arc<AppState>> {
    crate::llm::providers::build_llm_providers_router()
}

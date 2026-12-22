//! `app::build_app` — composition root.
//!
//! Owns the boot wiring that used to live inline in `main.rs`:
//! auth store bootstrap, OIDC + passkey sub-states, the LLM client,
//! the agent registry, the documents store, and the per-IP rate
//! limiters. Returns `Arc<AppState>`; `main.rs` calls it after
//! CLI parsing and feeds the result to `http::build_router`.
//!
//! There is no STT/TTS wiring here: the voice pipeline runs only in
//! the standalone `nagent-voice-service` binary
//! and this server just mints the browser JWT (`GET
//! /api/voice/token`, see `[voice.external]`).
//!
//! `build_app` is `pub` so tests can drive the full boot path
//! (or short-circuit specific subsystems through
//! [`crate::testing`]).

use std::sync::Arc;

use tracing::{info, warn};

use crate::agents;
use crate::auth::login_rate_limit::LoginRateLimiter;
use crate::config::llm::validate_llm_config;
use crate::config::{AuthBackendKind, Config};
use crate::credentials::{CredentialResolver, CredentialsKey};
use crate::http::build_llm_rate_limiter;
use crate::llm::LlmClient;
use crate::llm::discovered_tools::DiscoveredTools;
use crate::state::{
    AppState, AuthState, ChatMessagesState, ChatSessionsState, DocumentsState, LlmState,
};
use nagent_agents::{ServiceDef, ServiceRegistry, ToolsRouter};

/// Build the full application state from a resolved `Config`.
///
/// All boot wiring — auth store bootstrap, OIDC + passkey
/// sub-states, the LLM client, the agent registry, the documents
/// store, the per-IP rate limiter — happens here in one place
/// so tests can swap pieces in/out through the [`crate::testing`]
/// builder instead of re-implementing the chain.
pub async fn build_app(cfg: &Config) -> anyhow::Result<Arc<AppState>> {
    let cfg = Arc::new(cfg.clone());

    // Fail-closed `[llm]` validation: a hosted provider without its
    // API key (or `openai-compatible` without `base_url` /
    // `default_model`) must refuse to boot rather than 401 on every
    // chat round. Skipped when `llm.enabled = false`.
    validate_llm_config(&cfg.llm).map_err(|e| anyhow::anyhow!("{e}"))?;

    // AR1: install the process-wide egress circuit breaker BEFORE any
    // `EgressClient` is built — the agent registry below and the
    // credential probes pick it up at construction. First install
    // wins (a second `build_app` in the same process keeps the first
    // registry); when disabled, no breaker is installed and every
    // client runs breaker-free.
    if cfg.egress.circuit_breaker_enabled {
        let installed = nagent_support::egress::install_shared_circuit_breaker(
            cfg.egress.circuit_breaker_failure_threshold,
            std::time::Duration::from_secs(cfg.egress.circuit_breaker_cooldown_secs),
        );
        if installed {
            info!(
                threshold = cfg.egress.circuit_breaker_failure_threshold,
                cooldown_secs = cfg.egress.circuit_breaker_cooldown_secs,
                "egress circuit breaker installed"
            );
        }
    }

    // `auto_bootstrap` runs the migrations and (when the auth
    // backend is sqlite) creates the first admin. Errors here are
    // fatal — a half-broken auth DB on a server that expects it
    // is the worst-case state (silent fallthrough to the pre-// trust boundary would be a security regression).
    let auth_store: Option<nagent_db::Db> = match crate::auth::boot::auto_bootstrap(&cfg).await {
        Ok(store) => store,
        Err(e) => {
            return Err(anyhow::anyhow!(
                "{}",
                crate::auth::boot::format_bootstrap_err(&e)
            ));
        }
    };

    // Build the OIDC + passkey sub-states when their respective
    // backends are enabled. Both are best-effort: a missing
    // configuration or a discovery failure only logs a warning so
    // the server still boots (the auth routes for that backend
    // simply 501 at request time).
    let oidc_enabled = cfg.auth.backends.contains(&AuthBackendKind::Oidc);
    let passkey_enabled = cfg.auth.backends.contains(&AuthBackendKind::Passkey);
    let auth_oidc = if oidc_enabled {
        match auth_store.clone() {
            Some(store) => crate::auth::oidc::build_state(store, cfg.clone())
                .await
                .ok(),
            None => None,
        }
    } else {
        None
    };
    let auth_passkey = if passkey_enabled && auth_store.is_some() {
        auth_store
            .clone()
            .and_then(|s| crate::auth::passkey::build_state(s, cfg.clone()).ok())
    } else {
        None
    };
    if let Some(ref s) = auth_oidc {
        tracing::info!(issuer = %s.cfg.issuer, "OIDC backend ready");
    }
    if auth_passkey.is_some() {
        tracing::info!("passkey backend ready");
    }

    // Build the `DocumentStore` whenever the cargo feature is on AND
    // `documents.enabled = true` AND the auth DB is reachable (the
    // documents table lives in the auth DB so `auth_store` must be
    // `Some`). The check runs early — a misconfigured server refuses
    // to boot with a clear error instead of 500-ing on every upload.
    let documents_state = if cfg.documents.enabled {
        let store = match auth_store.clone() {
            Some(s) => s,
            None => {
                return Err(anyhow::anyhow!(
                    "[documents].enabled = true requires auth.enabled = true; \
                     the documents table lives in the auth DB."
                ));
            }
        };
        if let Err(e) = crate::documents::storage::check_writable(&cfg.documents.cache_dir) {
            return Err(anyhow::anyhow!(
                "[documents].cache_dir {} is not writable: {e}",
                cfg.documents.cache_dir.display()
            ));
        }
        let store = DocumentsState {
            store: crate::documents::DocumentStore::new(
                store,
                cfg.documents.max_extracted_chars,
                cfg.documents.max_pages_per_call,
                cfg.documents.max_page_chars_per_call,
                cfg.documents.cache_dir.clone(),
                cfg.documents.pdf_extract_concurrency,
                cfg.documents.pdf_extract_timeout_secs,
            ),
        };
        match crate::documents::purge::purge_older_than(
            &store.store,
            &cfg.documents.cache_dir,
            std::time::Duration::from_secs(cfg.documents.default_ttl_days as u64 * 86_400),
        )
        .await
        {
            Ok(0) => {}
            Ok(n) => tracing::info!(purged = n, "documents: boot sweep removed {n} row(s)"),
            Err(e) => tracing::warn!(error = %e, "documents: boot sweep failed"),
        }
        if cfg.documents.purge_interval_hours > 0 {
            let interval =
                std::time::Duration::from_secs(cfg.documents.purge_interval_hours * 3_600);
            let ttl =
                std::time::Duration::from_secs(cfg.documents.default_ttl_days as u64 * 86_400);
            let store_for_task = store.store.clone();
            let cache_dir = cfg.documents.cache_dir.clone();
            tokio::spawn(async move {
                crate::documents::purge::run_periodic_purge(
                    store_for_task,
                    cache_dir,
                    interval,
                    ttl,
                )
                .await;
            });
        }
        Some(store)
    } else {
        None
    };

    // This binary has no in-process STT/TTS pipeline at all: the `/ws`
    // and `/v1/audio/*` routes are served by the standalone
    // `nagent-voice-service`, and this server only mints the browser
    // JWT (`GET /api/voice/token`).
    if let Some(ext) = cfg.voice.external.as_ref() {
        info!(url = %ext.url, "external voice service configured ([voice.external])");
    }

    if !cfg.bind_addr.ip().is_loopback() && cfg.trusted_proxies.cidrs.is_empty() {
        warn!(
            bind_addr = %cfg.bind_addr,
            "server is bound to a non-loopback address with no `trusted_proxies.cidr` \
             configured — X-Forwarded-For is ignored, so every client behind a reverse \
             proxy shares one rate-limit bucket. Set NAGENT_TRUSTED_PROXIES (or \
             [server].trusted_proxies.cidr) to the proxy's IP range."
        );
    }
    if cfg.llm.auth_mode == crate::config::LlmAuthMode::Disabled
        && !cfg.bind_addr.ip().is_loopback()
    {
        warn!(
            bind_addr = %cfg.bind_addr,
            "LLM_AUTH_MODE=disabled while binding a non-loopback address; \
             /v1/* is fully public. Set LLM_AUTH_MODE=bearer and LLM_API_KEY \
             to require an Authorization header."
        );
    }
    if cfg.llm.auth_mode == crate::config::LlmAuthMode::Bearer && cfg.llm.inbound_auth_key.is_none()
    {
        warn!(
            "LLM_AUTH_MODE=bearer but LLM_API_KEY is unset; the /v1/* \
             auth gate is effectively disabled. Set LLM_API_KEY to enforce it."
        );
    }

    // The proxy is always wired: `llm.enabled = false` only disables
    // the instance-wide `internal` provider (resolve_upstream rejects
    // it); per-user providers registered through /api/llm/providers
    // keep working, so the chat stays usable with them.
    //
    // the process-shared
    // in-memory per-session todo store. Built unconditionally (the
    // type is ungated so `LlmState` + `build_registry` reference it in
    // every feature configuration); the `todo-write-agent` feature
    // gates only the agent registration. The same `Arc` is threaded
    // into the registry (agent) and `LlmState` (tool-loop compaction
    // re-injection).
    let todo_store = Arc::new(nagent_agents::agents::todo_store::TodoStore::new());
    let mut llm = {
        if cfg.llm.enabled {
            info!(
                base_url = %cfg.llm.base_url,
                default_model = %cfg.llm.default_model,
                "internal LLM provider enabled"
            );
        } else {
            info!("internal LLM provider disabled (LLM_ENABLED=false); user providers still work");
        }
        let llm_cfg = Arc::new(cfg.llm.clone());
        let client = LlmClient::new(llm_cfg).map_err(|e| anyhow::anyhow!("{e}"))?;
        let llm_limiter = build_llm_rate_limiter(&cfg);
        // optional JSONL tool-call debug log.
        // Enabled iff a path is configured; a failure to open the
        // file must never block boot, so it degrades to a `warn!` +
        // `None` (log off).
        let tool_debug_log = cfg.llm.tool_debug_log_path.as_ref().and_then(|p| {
            match crate::llm::debug_log::ToolDebugLog::new(
                std::path::Path::new(p),
                cfg.llm.tool_debug_max_field_bytes,
            ) {
                Ok(log) => {
                    info!(path = %p, "tool-call debug log enabled");
                    Some(Arc::new(log))
                }
                Err(e) => {
                    warn!(path = %p, error = %e, "tool-call debug log disabled: cannot open file");
                    None
                }
            }
        });
        Some(LlmState {
            client,
            rate_limiter: llm_limiter,
            cfg: cfg.llm.clone(),
            // filled in by the post-boot
            // patch below (the credentials key + DB clone are not
            // in scope yet at this point — they live behind the
            // `has_credentials` gate a few lines below).
            memory_source: None,
            // per-project learned memory,
            // filled in by the same post-boot patch (shares the
            // credentials key + DB with the per-user memory source).
            project_memory_source: None,
            // PM2 session-digest writer port
            // (plan 1797586592010 §5.1), filled in by the same
            // post-boot patch (same credentials key + DB gating).
            session_digest_writer: None,
            skill_source: None,
            // the `@doc` mention resolver's
            // document source, filled in by the post-boot patch below
            // (same `StoreDocumentSource` wiring as the registry).
            document_source: None,
            // reminder / timer agent
            // sources, filled in by the post-boot patch from
            // `reminders_state`.
            reminder_source: None,
            timer_source: None,
            // the shared todo store (built
            // above; the agent registration happens in
            // `build_registry`).
            todo_store: Some(todo_store.clone()),
            // filled in after the agent
            // registry is built (the router needs the registry's
            // agents to index). `None` until that patch runs.
            tools_router: None,
            tool_debug_log,
            compact_requests: Default::default(),
        })
    };
    // Required when `auth.enabled` AND at least one agent is
    // registered — the boot fails loudly otherwise so a
    // misconfigured deployment does not silently lose the ability
    // to decrypt per-user credentials. The encryption key comes
    // from `[auth.credentials].key` in the resolved config
    // (TOML-only, no env-var indirection).
    //
    // the same key is also wired into the
    // `StoreDocumentSource` so the per-page encrypted store can
    // be decrypted at read time. The key is only resolved when
    // `auth.enabled` and a non-empty agent registry is in scope;
    // a slim build with documents-only auth receives `None`
    // here — the upload route then refuses PDFs and the read path
    // falls back to the legacy on-the-fly extraction.
    let has_credentials = auth_store.is_some() && documents_state.is_some();
    let (credentials_key, credentials_key_init_log) = if has_credentials {
        match CredentialsKey::from_hex(&cfg.auth.credentials.key) {
            Ok(k) => (Some(Arc::new(k)), "per-user credentials framework enabled"),
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "[auth.credentials].key is required when auth.enabled and \
                     documents.enabled (per-page encrypted store): {e}"
                ));
            }
        }
    } else {
        (
            None,
            "per-user credentials framework disabled (auth.enabled or documents.enabled is off)",
        )
    };
    info!("{credentials_key_init_log}");

    // Per-user subsystem (rows are scoped by user_id), so the state
    // needs the auth DB and is `None` (routes unmounted, feature flag
    // off) without it — same posture as blueprints / webhooks. Built
    // here (before the chat-session state) because the session-delete
    // cascade cleans chat worktrees up through this handle (plan
    // 1797899000000 W1 phase 1).
    let sandboxes_state = auth_store.clone().and_then(|store| {
        crate::sandboxes::build_sandboxes_state(
            &cfg.sandboxes,
            store,
            credentials_key.clone(),
            &cfg.agents.github,
        )
    });

    // PM2 session digest (plan 1797586592010 §5.1): the writer port
    // + the archive/manual service. Same gating as the project-memory
    // source (`LLM_ALLOW_USER_MEMORY` + credentials key + DB). Built
    // here — before `AuthState` consumes the credentials key — and
    // cloned into both the LLM post-boot patch (the compaction hook)
    // and the chat-session state (the archive hook + the manual
    // digest route).
    let digest_writer =
        build_session_digest_writer(&cfg, credentials_key.clone(), auth_store.clone());
    let session_digest_service = match (
        auth_store.clone(),
        credentials_key.clone(),
        digest_writer.clone(),
    ) {
        (Some(store), Some(key), Some(writer)) => {
            Some(Arc::new(crate::session_digests::SessionDigestService::new(
                store,
                key,
                writer as Arc<dyn crate::session_digests::SessionDigestWriter>,
                llm.clone(),
                sandboxes_state.clone(),
            )))
        }
        _ => None,
    };
    // X5 memory browser (plan 1797586592010 §5.4): the DB + vault key
    // behind the Settings → Memory HTTP surfaces. Built from the same
    // auth DB + key as the memory adapters; the key may be `None` (the
    // plaintext surfaces then refuse with 503, metadata stays up).
    let memory_browser_state =
        auth_store
            .clone()
            .map(|store| crate::memory_browser::MemoryBrowserState {
                db: store,
                key: credentials_key.clone(),
            });

    // The two in-memory session-scoped LLM stores are built here (not
    // at the AppState literal below) so the chat-session delete
    // cascade can clear them through the ChatSessionsState handle —
    // same instances, cloned into both places.
    let permission_store = crate::llm::permission::PermissionStore::new();
    let discovered_tools = DiscoveredTools::new();

    let chat_sessions_state = auth_store.clone().map(|s| ChatSessionsState {
        sessions: crate::chat::sessions::ChatSessions::new(s.admin().chat_sessions),
        sandboxes: sandboxes_state.clone(),
        permission_store: permission_store.clone(),
        discovered_tools: discovered_tools.clone(),
        session_digests: session_digest_service.clone(),
    });
    // The chat-messages handle is paired with the chat-sessions
    // handle so the per-row routes can re-verify the
    // `(user, session)` binding on every request. Built only
    // when both are available so a half-built state cannot
    // surface a route that 500s on the binding check.
    let chat_messages_state = match (auth_store.clone(), chat_sessions_state.clone()) {
        (Some(store), Some(sessions)) => Some(ChatMessagesState {
            messages: crate::chat::messages::ChatMessages::new(
                store.admin().chat_messages,
                sessions.sessions.clone(),
            ),
            tool_events: store.admin().chat_tool_events,
            compactions: store.admin().chat_compactions,
            blocks: store.admin().chat_message_blocks,
            todo_store: Some(todo_store.clone()),
            sessions: sessions.sessions,
        }),
        _ => None,
    };

    // When the auth DB is reachable, install the `github_cache`-backed
    // `GithubCacheStore` process-wide so every `GithubClient` (the
    // chat-tool clients built by the descriptor table AND the
    // dashboard client in `credentials::github_api`) uses the
    // two-tier cache with ETag revalidation. Without a DB
    // (`auth.enabled = false`) the clients keep L1-only behaviour.
    #[cfg(feature = "github-agent")]
    if let Some(db) = auth_store.clone() {
        agents::github_cache_store::install_global_cache_store(db);
    }

    let agents = agents::build_registry(
        &cfg.agents,
        documents_state.as_ref().map(|d| d.store.clone()),
        chat_sessions_state.as_ref().map(|c| c.sessions.clone()),
        credentials_key.clone(),
        Some(todo_store.clone()),
    );
    if !agents.is_empty() {
        info!(count = agents.len(), "agent registry built");
    } else {
        info!("agent registry empty (no agents compiled in or AGENTS_ENABLED=false)");
    }

    // Operator-level `[agents.mcp].servers[]` are discovered now, so
    // the empty→None conversion below sees the MCP agents and the
    // BM25 router built later indexes them. The registry handle is a
    // cheap clone sharing the inner list, so pushing through it lands
    // in the `agents` value consumed below.
    #[cfg(feature = "mcp-agent")]
    let mcp_state: Option<crate::mcp::McpState> = {
        let registry_handle = agents.clone();
        let mcp_cfg: nagent_agents::McpAgentConfig = cfg.agents.mcp.clone();
        let state = crate::mcp::build_mcp_state(&registry_handle, &mcp_cfg);
        if cfg.agents.enabled {
            crate::mcp::register_operator_servers(&state).await;
            // Re-register per-user servers from the DB too, so a
            // restart does not drop their `mcp_*` agents (the BM25
            // router is built later from the registry, so it indexes
            // them as well). Needs the auth DB + the vault key.
            if let (Some(store), Some(key)) = (auth_store.as_ref(), credentials_key.as_ref()) {
                crate::mcp::register_user_servers_at_boot(&state, store, key).await;
            }
        }
        // Process-wide per-user server source so `McpToolAgent` can
        // resolve `mcp_servers` rows at invoke time.
        if let Some(store) = auth_store.as_ref() {
            crate::mcp::DbMcpServerSource::install(store.clone());
        }
        // OAuth dance for per-user servers (`/api/auth/mcp/{name}/start`
        // + `/callback`): needs the auth DB + the vault key, same
        // prerequisites as the X / Shortcut OAuth flows.
        let public_url_ok = {
            let pu = cfg.auth.public_url.trim();
            !pu.is_empty()
                && reqwest::Url::parse(pu)
                    .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
                    .unwrap_or(false)
        };
        if !public_url_ok {
            tracing::warn!(
                "MCP OAuth: [auth].public_url is not an absolute http(s) URL; \
                 OAuth redirect URIs will be derived from request Host / X-Forwarded-* headers — \
                 set `public_url` / NAGENT_AUTH_PUBLIC_URL for reverse-proxy deployments"
            );
        }
        let state = match (auth_store.as_ref(), credentials_key.as_ref()) {
            (Some(store), Some(key)) => state.with_oauth(crate::mcp::oauth::McpOAuthState::new(
                store.clone(),
                key.clone(),
                cfg.auth.public_url.clone(),
                Arc::new(mcp_cfg.clone()),
            )),
            _ => state,
        };
        Some(state)
    };

    let agents = if agents.is_empty() {
        None
    } else {
        Some(agents)
    };

    // Build the static `ServiceRegistry` from the per-feature
    // service catalog. Each per-feature entry is gated on the
    // matching cargo feature so a build without the feature has
    // no surface to render. `#[cfg]` on the array elements keeps
    // the table one flat list — the previous one-cfg-arm-per-
    // feature-combination matrix did not scale past three
    // features.
    static SERVICES: &[ServiceDef] = &[
        #[cfg(feature = "caldav-agent")]
        nagent_agents::caldav_service::CALDAV_SERVICE,
        #[cfg(feature = "x-agent")]
        nagent_agents::x_account_service::X_ACCOUNT_SERVICE,
        #[cfg(feature = "email-agent")]
        nagent_agents::email_imap_service::EMAIL_IMAP_SERVICE,
        #[cfg(feature = "email-agent")]
        nagent_agents::email_smtp_service::EMAIL_SMTP_SERVICE,
        #[cfg(feature = "github-agent")]
        nagent_agents::github_service::GITHUB_SERVICE,
        #[cfg(feature = "metrics-agent")]
        nagent_agents::metrics_service::METRICS_SERVICE,
        #[cfg(feature = "shortcut-api")]
        nagent_agents::shortcut_service::SHORTCUT_SERVICE,
    ];
    let services = ServiceRegistry::new(SERVICES).into_arc();

    // build the X OAuth state when the cargo
    // feature is on AND the operator supplied a `client_id` (the
    // master switch is `x_oauth.enabled`, defaulted to `false`).
    // The encryption key is the same `[auth.credentials].key` the
    // per-user vault uses, so X OAuth tokens and CalDAV-style
    // credentials share the same audit row shape.
    #[cfg(feature = "x-agent")]
    let auth_x_opt = match (auth_store.clone(), credentials_key.clone()) {
        (Some(store), Some(key)) => crate::oauth::x::build_state(
            Arc::new(crate::oauth::x::XOAuthConfig {
                enabled: cfg.x_oauth.enabled,
                client_id: cfg.x_oauth.client_id.clone(),
                client_secret: cfg.x_oauth.client_secret.clone(),
                redirect_path: cfg.x_oauth.redirect_path.clone(),
                scopes: cfg.x_oauth.scopes.clone(),
                timeout_ms: cfg.x_oauth.timeout_ms,
            }),
            store,
            key,
            cfg.auth.public_url.clone(),
        ),
        _ => None,
    };
    #[cfg(feature = "x-agent")]
    if auth_x_opt.is_some() {
        tracing::info!("X OAuth backend ready");
    }

    // Shortcut OAuth (agent-app install flow). Same feature gate
    // as the X flow: `shortcut-api` cargo feature AND the
    // operator supplied a `client_id` (`shortcut_oauth.enabled`,
    // defaulted to `false`). Shares the vault encryption key and
    // the `shortcut` service id with the classic API-token path.
    #[cfg(feature = "shortcut-api")]
    let auth_shortcut_oauth_opt = match (auth_store.clone(), credentials_key.clone()) {
        (Some(store), Some(key)) => crate::oauth::shortcut::build_state(
            Arc::new(cfg.shortcut_oauth.clone()),
            store,
            key,
            cfg.auth.public_url.clone(),
        ),
        _ => None,
    };
    #[cfg(feature = "shortcut-api")]
    if auth_shortcut_oauth_opt.is_some() {
        tracing::info!("Shortcut OAuth backend ready");
    }

    // Build the per-user credential resolver against the same
    // encryption key. The resolver is mounted even when no
    // per-user agent (CalDAV / X) is enabled because the
    // `/api/integrations*` HTTP routes consult it directly.
    let credential_resolver = match (auth_store.clone(), credentials_key.clone()) {
        (Some(store), Some(key)) => {
            let r = CredentialResolver::new(store, key, None, None);
            Some(Arc::new(r))
        }
        _ => None,
    };

    // Capture clones BEFORE the move so the LLM memory builder
    // (which runs after this closure) can share the key + DB.
    let auth_credentials_key_for_memory = credentials_key.clone();
    let auth_store_for_memory = auth_store.clone();
    // the per-project memory source shares
    // the same key + DB; captured as separate clones because
    // `build_memory_source` consumes its pair.
    let auth_credentials_key_for_project_memory = credentials_key.clone();
    let auth_store_for_project_memory = auth_store.clone();
    // the memory consolidation supervisor
    // decrypts memory values, so it needs the same key — captured
    // before `AuthState` consumes the original.
    let auth_credentials_key_for_consolidation = credentials_key.clone();
    let auth = auth_store.clone().map(|store: nagent_db::Db| {
        let hash_concurrency = cfg.auth.password.hash_concurrency.max(1);
        AuthState {
            store,
            cfg: Arc::new(cfg.auth.clone()),
            oidc: auth_oidc,
            passkey: auth_passkey,
            #[cfg(feature = "x-agent")]
            x: auth_x_opt.map(Arc::new),
            #[cfg(feature = "shortcut-api")]
            shortcut_oauth: auth_shortcut_oauth_opt.map(Arc::new),
            login_rate_limiter: LoginRateLimiter::new(),
            services: services.clone(),
            credential_resolver,
            credentials_key,
            totp_challenges: Arc::new(crate::auth::totp::TotpChallenges::new()),
            password_semaphore: Arc::new(tokio::sync::Semaphore::new(hash_concurrency)),
        }
    });

    // Built before the LLM source patch below so the `reminder_*` /
    // `timer_*` agent sources can be threaded into `LlmState`. The
    // state needs the auth DB (reminders are per-user rows);
    // `[reminders].enabled = false` leaves it `None` — routes
    // unmounted, no supervisor, agents fail closed.
    let reminders_state = auth_store
        .clone()
        .and_then(|store| crate::reminders::build_reminders_state(&cfg.reminders, store));

    // Notification center (N7): the rows are per-user, so the state
    // needs the auth DB. No config gate — the bell is part of the
    // shell whenever a user can be identified.
    let notifications_state = auth_store
        .clone()
        .map(|store| crate::notifications::NotificationsState { store });

    // the source is built AFTER
    // `credentials_key` so it can share the encryption key with
    // the per-user vault. The `disable_key` sentinel leaves the
    // source as `None` so the LLM proxy threads a None
    // `MemorySource` into every chat-session `UserContext` —
    // the four `memory_*` agents then fail closed with a clean
    // error instead of attempting to encrypt.
    if let Some(llm_ref) = llm.as_mut() {
        llm_ref.memory_source =
            build_memory_source(&cfg, auth_credentials_key_for_memory, auth_store_for_memory);
        // the per-project learned-memory
        // source, killed by the same `LLM_ALLOW_USER_MEMORY` switch
        // (one user opt-in for both memory surfaces, no new knob).
        llm_ref.project_memory_source = build_project_memory_source(
            &cfg,
            auth_credentials_key_for_project_memory,
            auth_store_for_project_memory,
        );
        // PM2 session-digest writer port
        // (plan 1797586592010 §5.1): the compaction funnels upsert
        // the automatic digest through it. Same Arc as the chat-session
        // state's digest service — one writer, one vault key.
        llm_ref.session_digest_writer =
            digest_writer.map(|w| w as Arc<dyn crate::session_digests::SessionDigestWriter>);
        // the skills source needs no
        // credentials key (skills are plaintext), only the auth DB —
        // and it is killed by `LLM_ALLOW_USER_SKILLS=false` OR
        // `[skills].enabled = false`.
        llm_ref.skill_source = build_skill_source(&cfg, auth_store.clone());
        // the `@doc` mention resolver's
        // document source. Same wiring as the `read_document` agent's
        // `StoreDocumentSource` in `build_registry` (document store +
        // chat-session binding + credentials key); `None` when the
        // documents subsystem is off, so the resolver surfaces an
        // error note instead of failing the turn.
        llm_ref.document_source = documents_state.as_ref().map(|d| {
            Arc::new(crate::agents::StoreDocumentSource::new(
                d.store.clone(),
                chat_sessions_state.as_ref().map(|c| c.sessions.clone()),
                // The credentials key moved into `AuthState` above;
                // clone it back out for the document source.
                auth.as_ref().and_then(|a| a.credentials_key.clone()),
            )) as Arc<dyn nagent_agents::agents::DocumentSource>
        });
        // the reminder / timer agent
        // sources. `RemindersState` implements both capability
        // traits and is cheap to clone (the DB pool, the timer store
        // and the event hub are shared `Arc`s), so the clone threaded
        // into `LlmState` observes exactly the same state as the
        // supervisor + routes. `None` when the subsystem is off or
        // there is no auth DB — the six agents then fail closed.
        if let Some(reminders) = reminders_state.clone() {
            let reminders = Arc::new(reminders);
            llm_ref.reminder_source = Some(reminders.clone());
            llm_ref.timer_source = Some(reminders);
        }
        // build the BM25 router from the
        // final registry (the agents we just built, including
        // any server-side extras like `read_document`) and
        // hand it to every agent that wants it (today:
        // `search_tools`). Wired in one place so future
        // contributors cannot accidentally skip the step.
        if let Some(registry) = agents.as_ref() {
            let router = Arc::new(ToolsRouter::from_registry(registry));
            registry.wire_router(router.clone());
            llm_ref.tools_router = Some(router);
            info!(
                indexed = registry.len(),
                "tools_router (BM25) built and wired into the agent registry"
            );
        }
    }

    // Built after `auth` / `credentials_key` so the runtime can read
    // the per-user vault; `None` when `[blueprints].enabled = false`
    // or there is no credentials key (no vault → no input providers).
    let blueprints_state = crate::blueprints::build_blueprints_state(
        &cfg.blueprints,
        llm.as_ref(),
        auth.as_ref(),
        &cfg,
        auth.as_ref().and_then(|a| a.credentials_key.clone()),
        agents.clone(),
        // L2 daily brief: share the reminders
        // push hub so scheduled reports broadcast `schedule_report`
        // through the same `/api/events` WebSocket. `None` when
        // reminders are off (the WS transport lives in that router).
        reminders_state.as_ref().map(|r| r.hub.clone()),
    );

    // Built after blueprints (a schedule runs a task, so the blueprints
    // runtime must exist). The boot supervisor is spawned here, same
    // pattern as the documents purge job: one loop, DB as the source of
    // truth, no catch-up of missed runs.
    let scheduler_state = auth_store.clone().and_then(|store| {
        crate::scheduler::build_scheduler_state(&cfg.scheduler, blueprints_state.clone(), store)
    });
    if let Some(s) = scheduler_state.clone() {
        crate::scheduler::start_supervisor(s);
    }

    // One loop ticking every `[reminders].tick_secs`: claims due
    // reminders (atomic pending → fired) + sweeps due in-memory
    // timers, broadcasting both through the `/api/events` hub. Spawned
    // here, same pattern as the scheduler supervisor.
    if let Some(rs) = reminders_state.clone() {
        crate::reminders::start_supervisor(rs);
    }

    // One loop ticking every `[consolidation].interval_hours`: per
    // user, decay stale memory confidence and (opt-in) adjudicate
    // duplicate / contradictory memories through the instance LLM.
    // Spawned here, same pattern as the scheduler / reminders
    // supervisors. Opt-in (`[consolidation].enabled`, default false —
    // the LLM step sends decrypted memory content to the provider),
    // and dead when the memory kill switch or the credentials key is
    // off.
    if let (Some(store), Some(key)) = (auth_store.as_ref(), auth_credentials_key_for_consolidation)
        && let Some(cs) = crate::consolidation::build_consolidation_state(
            &cfg.consolidation,
            &cfg.llm,
            store,
            Some(key),
            llm.clone(),
        )
    {
        crate::consolidation::start_supervisor(cs);
    }

    // Public route (the HMAC signature is the credential), but the
    // repo → owner mapping reads the per-user vault, so the state needs
    // the auth DB and is `None` (route unmounted) without it.
    let webhooks_state = auth_store.clone().and_then(|store| {
        crate::webhooks::build_webhooks_state(&cfg.webhooks, store, &cfg.rate_limit)
    });

    // Built after blueprints (a binding runs a task). The drain
    // supervisor claims pending `webhook_events` rows and launches their
    // headless runs; same pattern as the scheduler supervisor.
    let webhook_drain_state = auth_store.clone().and_then(|store| {
        crate::webhooks::drain::build_drain_state(&cfg.webhooks, blueprints_state.clone(), store)
    });
    if let Some(s) = webhook_drain_state.clone() {
        crate::webhooks::drain::start_drain_supervisor(s);
    }

    // Built after blueprints + the credentials key (a monitor polls
    // GitHub with the user's vault token). Same supervisor pattern.
    let monitors_state = auth_store.clone().and_then(|store| {
        crate::monitors::build_monitors_state(
            &cfg.monitors,
            blueprints_state.clone(),
            store,
            auth.as_ref().and_then(|a| a.credentials_key.clone()),
            cfg.agents.github.clone(),
        )
    });
    if let Some(ms) = monitors_state.clone() {
        crate::monitors::start_supervisor(ms);
    }

    // Requires the sandboxes subsystem (the spec documents live in the
    // chat sessions' worktrees). Shares the reminders push hub for the
    // `SpecStage` gate events; no supervisor of its own — the loop is
    // driven by the chat tool + the human gate decisions.
    let specs_state = auth_store.clone().and_then(|store| {
        crate::specs::build_specs_state(
            &cfg.specs,
            store,
            sandboxes_state.clone(),
            reminders_state.as_ref().map(|r| r.hub.clone()),
        )
    });

    Ok(Arc::new(AppState {
        llm,
        agents,
        auth,
        documents: documents_state,
        chat_sessions: chat_sessions_state,
        chat_messages: chat_messages_state,
        #[cfg(feature = "mcp-agent")]
        mcp: mcp_state,
        permission_store,
        discovered_tools,
        blueprints: blueprints_state,
        scheduler: scheduler_state,
        webhooks: webhooks_state,
        webhook_drain: webhook_drain_state,
        monitors: monitors_state,
        specs: specs_state,
        sandboxes: sandboxes_state,
        reminders: reminders_state,
        notifications: notifications_state,
        memory_browser: memory_browser_state,
        config: cfg,
    }))
}

/// Build the per-user long-term memory source. `Some(_)` when:
/// - `[auth.credentials].key` was successfully parsed (so we can
///   encrypt / decrypt the value / notes columns), AND
/// - `LLM_ALLOW_USER_MEMORY` is not explicitly `false`
///   (`LLM_ALLOW_USER_MEMORY=false` is the operator kill switch;
///   default is `true`), AND
/// - the auth DB connection succeeded (the `memories` table lives
///   on the auth DB, so without one there is nothing to read /
///   write from).
///
/// Returning `None` is the safe degraded mode: the proxy threads
/// a `None` into every chat-session `UserContext`, and the four
/// `memory_*` agents surface a clean
/// `AgentError::AgentFailed("memory: source not wired in this
/// context")` instead of attempting to encrypt.
fn build_memory_source(
    cfg: &Config,
    credentials_key: Option<Arc<crate::credentials::CredentialsKey>>,
    db: Option<nagent_db::Db>,
) -> Option<Arc<dyn nagent_agents::agents::MemorySource>> {
    if !cfg.llm.allow_user_memory {
        info!("memory subsystem killed by LLM_ALLOW_USER_MEMORY=false");
        return None;
    }
    let (Some(key), Some(db)) = (credentials_key, db) else {
        info!("memory subsystem disabled (no credentials key or DB)");
        return None;
    };
    let source = crate::memories::adapter::UserDbMemorySource::new(db, key.clone());
    Some(Arc::new(source))
}

/// Build the per-project learned-memory source. Mirrors [`build_memory_source`]: killed by the same
/// `LLM_ALLOW_USER_MEMORY` operator switch (one user opt-in covers both
/// the per-user and per-project memory surfaces — no new knob), and
/// `None` without a credentials key or DB. Returning `None` is the safe
/// degraded mode: the proxy threads a `None` into every chat-session
/// `UserContext` and the `project_memory_*` / `project_recall` agents
/// surface a clean `AgentFailed` instead of attempting to encrypt.
fn build_project_memory_source(
    cfg: &Config,
    credentials_key: Option<Arc<crate::credentials::CredentialsKey>>,
    db: Option<nagent_db::Db>,
) -> Option<Arc<dyn nagent_agents::agents::ProjectMemorySource>> {
    if !cfg.llm.allow_user_memory {
        info!("project memory subsystem killed by LLM_ALLOW_USER_MEMORY=false");
        return None;
    }
    let (Some(key), Some(db)) = (credentials_key, db) else {
        info!("project memory subsystem disabled (no credentials key or DB)");
        return None;
    };
    let source = crate::project_memories::adapter::UserDbProjectMemorySource::new(db, key.clone());
    Some(Arc::new(source))
}

/// Build the PM2 session-digest writer (plan 1797586592010 §5.1).
/// Mirrors [`build_project_memory_source`]: killed by the same
/// `LLM_ALLOW_USER_MEMORY` switch (automatic digest creation honors
/// the operator kill switch — plan §3.2), `None` without a
/// credentials key or DB. The writer is the project-memory adapter
/// itself: it owns the vault key and implements the
/// `SessionDigestWriter` port (scan + encrypt + upsert + audit).
fn build_session_digest_writer(
    cfg: &Config,
    credentials_key: Option<Arc<crate::credentials::CredentialsKey>>,
    db: Option<nagent_db::Db>,
) -> Option<Arc<crate::project_memories::adapter::UserDbProjectMemorySource>> {
    if !cfg.llm.allow_user_memory {
        info!("session digest subsystem killed by LLM_ALLOW_USER_MEMORY=false");
        return None;
    }
    let (Some(key), Some(db)) = (credentials_key, db) else {
        info!("session digest subsystem disabled (no credentials key or DB)");
        return None;
    };
    Some(Arc::new(
        crate::project_memories::adapter::UserDbProjectMemorySource::new(db, key),
    ))
}

/// Build the per-user skills source.
/// Skills are plaintext user content, so unlike the memory source no
/// credentials key is needed — only the auth DB. `None` when the
/// operator killed the subsystem (`LLM_ALLOW_USER_SKILLS=false` or
/// `[skills].enabled = false`) or auth is off; the proxy then skips
/// the block injection and the agents fail closed.
fn build_skill_source(
    cfg: &Config,
    db: Option<nagent_db::Db>,
) -> Option<Arc<dyn nagent_agents::agents::SkillSource>> {
    if !cfg.llm.allow_user_skills {
        info!("skills subsystem killed by LLM_ALLOW_USER_SKILLS=false");
        return None;
    }
    if !cfg.agents.skills.enabled {
        info!("skills subsystem killed by SKILLS_ENABLED=false");
        return None;
    }
    let db = db?;
    Some(Arc::new(crate::skills::adapter::UserDbSkillSource::new(db)))
}

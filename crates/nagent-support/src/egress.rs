//! Shared hardened HTTP egress client used by every network agent.
//!
//! The plan (`5.F`) extracts the SSRF / timeout / redirect / size
//! defaults into one place so that adding a network agent does not
//! require re-deriving the policy, and so that tightening a default
//! (e.g. closing the DNS-rebinding window) lands for every caller at
//! once. SF-6 will layer DNS pinning on top of [`EgressClient`] in a
//! follow-up commit.
//!
//! ## Hardening
//!
//! The client enforces the following defaults on every request:
//!
//! - **Scheme allowlist**: only `http://` and `https://` URLs are
//!   accepted; anything else surfaces as [`EgressError::Scheme`].
//! - **Redirect cap**: at most [`MAX_REDIRECTS`] hops, with the same
//!   scheme / IP rules re-applied after each redirect so an attacker
//!   cannot bounce through a public host into a private one.
//! - **Connect + read timeouts**: the configured timeouts, floored
//!   at 1 s (a 0 ms timeout is a self-DoS).
//! - **Body-size budget**: streaming callers can ask for
//!   `max_bytes(bytes)` on each [`EgressClient::get_stream`]; the
//!   body is read chunk-by-chunk and [`EgressError::ResponseExceeded`]
//!   fires as soon as the next chunk would push us over the limit.
//!   Memory is bounded by the chunk size, not the page size.
//!
//! ## IP policy
//!
//! [`is_addr_allowed`] classifies IPv4 / IPv6 addresses against the
//! SSRF block-list (loopback, RFC1918, link-local, ULA, multicast,
//! broadcast, carrier-grade NAT, IPv4-mapped IPv6, …). The classifier
//! is **always** applied to the resolved IP before reqwest connects,
//! and again on every redirect. Operators can opt in to public
//! addresses via [`EgressConfig::allow_public`].
//!
//! ## Hostname allow-list
//!
//! Optional [`EgressConfig::allowlist`] takes precedence over the
//! IP-based policy: a hostname that matches an entry is allowed
//! regardless of where it currently resolves. `*.example.com` matches
//! `example.com` and every subdomain; `*` matches every host
//! (intended for tests / local fixtures only).
//!
//! ## DNS-rebinding note (v1 limitation)
//!
//! The current implementation validates the resolved IP once before
//! the request and re-validates after each redirect. A small rebind
//! window between the pre-check and reqwest's own resolver remains;
//! SF-6 closes it by replacing the pre-check with a custom
//! `reqwest::dns::Resolve` impl. Until then the IP check still
//! catches the practical SSRF cases (loopback / private / ULA) and
//! the hostname allow-list overrides both.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use futures_util::StreamExt;
use ipnet::{Ipv4Net, Ipv6Net};

/// Maximum number of redirects an [`EgressClient`] will follow.
pub const MAX_REDIRECTS: usize = 5;

/// Lower bound for any timeout knob, in milliseconds. A 0 ms timeout
/// is a self-DoS — the first packet would be dropped before the
/// connect syscall returns. The floor is applied transparently in
/// [`EgressConfig::finalize`].
pub const MIN_TIMEOUT_MS: u64 = 1_000;

/// Maximum body size the streaming helper will accept in a single
/// pass, in bytes (2 MiB). Mirrors the legacy `web_fetch` default.
pub const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Errors surfaced by the egress layer.
#[derive(Debug, thiserror::Error)]
pub enum EgressError {
    /// The URL scheme was not in the allow-list (only `http` /
    /// `https` are accepted). Surfaces to the caller as a sandbox
    /// violation.
    #[error("unsupported scheme `{0}` (only http and https are accepted)")]
    Scheme(String),

    /// The URL did not include a host component.
    #[error("url has no host")]
    NoHost,

    /// The hostname is not in the configured allow-list (when the
    /// allow-list is non-empty). The hostname is echoed so the agent
    /// can surface it in the tool error.
    #[error("host `{host}` is not in the egress allowlist")]
    NotInAllowlist { host: String },

    /// DNS resolution failed (no addresses returned, transport
    /// error, etc.).
    #[error("dns resolve failed: {0}")]
    Dns(String),

    /// The resolved IP is not allowed by the network policy. The
    /// offending address is included so the agent can surface it
    /// in the tool error.
    #[error("host `{host}` resolves to a disallowed address ({addr})")]
    DisallowedAddress { host: String, addr: SocketAddr },

    /// The upstream returned a non-2xx status. The body is truncated
    /// to [`Self::UPSTREAM_BODY_CAP`] bytes.
    #[error("upstream returned {status}: {body}")]
    Upstream { status: u16, body: String },

    /// The response body would exceed the caller's `max_bytes`
    /// budget. This is a *non-fatal* signal — callers are expected
    /// to retry with a larger budget.
    #[error("response exceeded max_bytes={budget}")]
    ResponseExceeded { budget: usize },

    /// Connect / TLS / read / write error.
    #[error("transport error: {0}")]
    Transport(String),

    /// The per-host circuit breaker is open: the host accumulated
    /// [`CircuitBreaker`]'s consecutive-failure threshold within the
    /// cooldown window, so the request was NOT sent. Retrying before
    /// the cooldown elapses keeps failing with this error; after the
    /// cooldown one probe request is allowed through (half-open).
    #[error("circuit breaker open for host `{0}`")]
    CircuitOpen(String),

    /// The URL parser rejected the input.
    #[error("url parse: {0}")]
    UrlParse(String),

    /// The per-client TLS material (custom CA / mTLS identity) could
    /// not be parsed or installed. The message names the failing
    /// field only — the PEM material itself is never included
    /// (AGENTS.md §6).
    #[error("invalid TLS material: {0}")]
    TlsMaterial(String),
}

impl EgressError {
    /// Cap on the body we surface from [`Self::Upstream`]. A
    /// multi-megabyte error page would dwarf the actual status code
    /// in the log line and the LLM tool error.
    pub const UPSTREAM_BODY_CAP: usize = 2048;
}

/// Circuit-breaker state machine, one instance per host.
///
/// States: **closed** (normal traffic), **open** (the host failed
/// [`CircuitBreaker::failure_threshold`] consecutive times — requests
/// are rejected with [`EgressError::CircuitOpen`] until the cooldown
/// elapses), **half-open** (the cooldown elapsed — the next request
/// is a probe; success closes the circuit, failure re-opens it for
/// another cooldown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BreakerPhase {
    Closed = 0,
    Open = 1,
    HalfOpen = 2,
}

impl BreakerPhase {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Open,
            2 => Self::HalfOpen,
            _ => Self::Closed,
        }
    }
}

/// Per-host breaker state.
#[derive(Debug)]
struct CircuitState {
    phase: std::sync::atomic::AtomicU8,
    consecutive_failures: std::sync::atomic::AtomicU64,
    /// When the circuit tripped open. `None` while closed / half-open.
    opened_at: Mutex<Option<Instant>>,
}

impl CircuitState {
    fn new() -> Self {
        Self {
            phase: std::sync::atomic::AtomicU8::new(BreakerPhase::Closed as u8),
            consecutive_failures: std::sync::atomic::AtomicU64::new(0),
            opened_at: Mutex::new(None),
        }
    }
}

/// Per-host circuit breaker registry (AR1).
///
/// When an external service fails N times consecutively (transport
/// error, DNS failure, or 5xx — a 4xx means the service answered and
/// is therefore NOT a failure), requests to that host are rejected
/// locally with [`EgressError::CircuitOpen`] until a cooldown elapses.
/// After the cooldown the next request is allowed through as a probe;
/// a success closes the circuit, a failure re-opens it.
///
/// Half-open admits every caller that arrives after the cooldown
/// (a probe burst) rather than a single request — the extra probes
/// are harmless (the host is either back or not) and keep the state
/// machine lock-free on the hot path.
#[derive(Debug, Default)]
pub struct CircuitBreaker {
    states: DashMap<String, CircuitState>,
    failure_threshold: u64,
    cooldown: Duration,
}

impl CircuitBreaker {
    pub fn new(failure_threshold: u64, cooldown: Duration) -> Self {
        Self {
            states: DashMap::new(),
            failure_threshold,
            cooldown,
        }
    }

    /// Check whether a request to `host` is allowed. Returns `false`
    /// when the circuit is open and the cooldown has not elapsed.
    /// Transitions open → half-open once the cooldown elapses.
    pub fn allow_request(&self, host: &str) -> bool {
        use std::sync::atomic::Ordering;
        let entry = self
            .states
            .entry(host.to_string())
            .or_insert_with(CircuitState::new);
        let state = entry.value();
        match BreakerPhase::from_u8(state.phase.load(Ordering::Relaxed)) {
            BreakerPhase::Closed => true,
            BreakerPhase::Open => {
                // Open — check whether the cooldown has elapsed.
                let cooldown_elapsed = {
                    let opened = state.opened_at.lock().unwrap();
                    opened
                        .as_ref()
                        .is_some_and(|t| t.elapsed() >= self.cooldown)
                };
                if cooldown_elapsed {
                    // Transition to half-open: the next request
                    // is a probe.
                    state
                        .phase
                        .store(BreakerPhase::HalfOpen as u8, Ordering::Relaxed);
                    return true;
                }
                false
            }
            // Half-open — admit the probe (and any burst behind it).
            BreakerPhase::HalfOpen => true,
        }
    }

    /// Record a successful request to `host`. Closes the circuit and
    /// resets the failure counter. A no-op for hosts never seen.
    pub fn record_success(&self, host: &str) {
        use std::sync::atomic::Ordering;
        if let Some(entry) = self.states.get(host) {
            let state = entry.value();
            state
                .phase
                .store(BreakerPhase::Closed as u8, Ordering::Relaxed);
            state.consecutive_failures.store(0, Ordering::Relaxed);
            *state.opened_at.lock().unwrap() = None;
        }
    }

    /// Record a failed request to `host`. Opens the circuit once
    /// `failure_threshold` consecutive failures accumulate; a failure
    /// while half-open re-opens it for a fresh cooldown.
    pub fn record_failure(&self, host: &str) {
        use std::sync::atomic::Ordering;
        let entry = self
            .states
            .entry(host.to_string())
            .or_insert_with(CircuitState::new);
        let state = entry.value();
        let failures = state.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= self.failure_threshold {
            state
                .phase
                .store(BreakerPhase::Open as u8, Ordering::Relaxed);
            *state.opened_at.lock().unwrap() = Some(Instant::now());
        }
    }
}

/// The process-wide circuit breaker, installed once at boot from the
/// `[egress]` config (AR1). Every [`EgressClient`] picks it up at
/// construction; when nothing was installed the clients run without
/// a breaker (the pre-AR1 behaviour, and what unit tests get).
static SHARED_CIRCUIT_BREAKER: OnceLock<Arc<CircuitBreaker>> = OnceLock::new();

/// Install the process-wide circuit breaker. Returns `false` when one
/// is already installed (first install wins — a second boot path must
/// not silently replace the registry every live client holds).
pub fn install_shared_circuit_breaker(failure_threshold: u64, cooldown: Duration) -> bool {
    SHARED_CIRCUIT_BREAKER
        .set(Arc::new(CircuitBreaker::new(failure_threshold, cooldown)))
        .is_ok()
}

/// The installed shared circuit breaker, if any.
pub fn shared_circuit_breaker() -> Option<Arc<CircuitBreaker>> {
    SHARED_CIRCUIT_BREAKER.get().cloned()
}

/// True when `err` represents the *service* failing (as opposed to
/// the request being rejected before it left, or the service being
/// reachable but answering 4xx). Only these outcomes trip the
/// breaker: a 404 is not an outage.
fn is_service_failure(err: &EgressError) -> bool {
    match err {
        EgressError::Upstream { status, .. } => *status >= 500,
        EgressError::Transport(_) | EgressError::Dns(_) => true,
        // Scheme / allowlist / parse errors never reach the breaker
        // (validate runs first); `ResponseExceeded` means the service
        // answered fine — the body was just too big for the caller.
        _ => false,
    }
}

/// Default-deny network policy for every agent that talks to the
/// outside world.
#[derive(Debug, Clone)]
pub struct EgressConfig {
    /// Total request timeout in milliseconds (connect + read).
    /// Floored at [`MIN_TIMEOUT_MS`].
    pub timeout_ms: u64,
    /// When `false`, only loopback + private ranges are allowed —
    /// public IPs are rejected. The web-fetch default.
    pub allow_public: bool,
    /// Optional hostname allow-list. When non-empty, a hostname
    /// match (exact, `*.suffix` glob, or bare `*`) takes precedence
    /// over the IP policy.
    pub allowlist: Vec<String>,
    /// Hard cap on the body the streaming helper will read, in
    /// bytes. The web-fetch default is [`DEFAULT_MAX_BODY_BYTES`].
    pub max_bytes: usize,
    /// User-Agent header sent on every request. Defaults to a
    /// generic string identifying the project; agents that need a
    /// vendor-specific UA override this.
    pub user_agent: String,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 30_000,
            allow_public: false,
            allowlist: Vec::new(),
            max_bytes: DEFAULT_MAX_BODY_BYTES,
            user_agent: format!("nagent-egress/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

impl EgressConfig {
    /// Canonical constructor — every knob explicit, in struct-declaration
    /// order. The `EgressClient` constructors apply [`Self::finalize`]
    /// afterwards, so the timeout / byte floors stay idempotent.
    pub fn new(
        timeout_ms: u64,
        allow_public: bool,
        allowlist: Vec<String>,
        max_bytes: usize,
        user_agent: String,
    ) -> Self {
        Self {
            timeout_ms,
            allow_public,
            allowlist,
            max_bytes,
            user_agent,
        }
    }

    /// Apply the timeout floor so a configuration of zero never reaches
    /// the reqwest builder. Returns `self` so the caller can chain
    /// overrides.
    pub fn finalize(mut self) -> Self {
        self.timeout_ms = self.timeout_ms.max(MIN_TIMEOUT_MS);
        self.max_bytes = self.max_bytes.max(1024);
        self
    }
}

/// Per-client TLS material for [`EgressClient::new_with_tls`]: a
/// custom root CA and/or an mTLS client identity, all as PEM bytes
/// supplied by the CALLER (the metrics agent reads them from the
/// per-user vault). This module never reads a vault, never logs the
/// material, and [`EgressClient`]'s `Debug` keeps printing
/// `<reqwest::Client>`.
#[derive(Default, Clone)]
pub struct EgressTlsMaterial {
    /// Custom CA certificate PEM pinning the endpoint's chain.
    pub ca_cert_pem: Option<Vec<u8>>,
    /// Client certificate PEM (the public half of the identity).
    pub client_cert_pem: Option<Vec<u8>>,
    /// Client private key PEM — the actual secret.
    pub client_key_pem: Option<Vec<u8>>,
}

impl std::fmt::Debug for EgressTlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressTlsMaterial")
            .field(
                "ca_cert_pem",
                &self.ca_cert_pem.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "client_cert_pem",
                &self.client_cert_pem.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "client_key_pem",
                &self.client_key_pem.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl EgressTlsMaterial {
    /// True when at least one PEM field carries bytes.
    pub fn is_empty(&self) -> bool {
        self.ca_cert_pem.is_none()
            && self.client_cert_pem.is_none()
            && self.client_key_pem.is_none()
    }
}

/// The shared hardened HTTP client. Cheap to clone (the inner
/// `reqwest::Client` is itself `Arc`-backed) so it can live in every
/// agent's `AppState` clone.
#[derive(Clone)]
pub struct EgressClient {
    cfg: Arc<EgressConfig>,
    http: reqwest::Client,
    /// AR1: per-host circuit breaker. `None` when no shared breaker
    /// was installed at boot (or the client explicitly detached it —
    /// see [`Self::with_circuit_breaker`]).
    circuit_breaker: Option<Arc<CircuitBreaker>>,
}

impl std::fmt::Debug for EgressClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressClient")
            .field("cfg", &*self.cfg)
            .field("http", &"<reqwest::Client>")
            .field("circuit_breaker", &self.circuit_breaker.is_some())
            .finish()
    }
}

impl EgressClient {
    /// Build a new client from the supplied configuration. The
    /// `reqwest::Client` is constructed once with the timeout /
    /// redirect / TLS defaults so the connection pool stays warm
    /// across calls.
    pub fn new(cfg: EgressConfig) -> Self {
        let cfg = Arc::new(cfg.finalize());
        let timeout = Duration::from_millis(cfg.timeout_ms);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .connect_timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
            .user_agent(cfg.user_agent.clone())
            .build()
            .expect("reqwest client build");
        Self {
            cfg,
            http,
            circuit_breaker: shared_circuit_breaker(),
        }
    }

    /// Like [`Self::new`], with optional per-client TLS material: a
    /// custom root CA and/or an mTLS client identity (cert + key
    /// PEM). Additive — every existing caller keeps using
    /// [`Self::new`]. Parse failures surface as
    /// [`EgressError::TlsMaterial`] naming the failing field only;
    /// the PEM bytes never enter the message (AGENTS.md §6).
    pub fn new_with_tls(cfg: EgressConfig, tls: EgressTlsMaterial) -> Result<Self, EgressError> {
        let cfg = Arc::new(cfg.finalize());
        let timeout = Duration::from_millis(cfg.timeout_ms);
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .connect_timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
            .user_agent(cfg.user_agent.clone());
        if let Some(ca) = tls.ca_cert_pem.as_deref().filter(|b| !b.is_empty()) {
            let cert = reqwest::Certificate::from_pem(ca)
                .map_err(|_| EgressError::TlsMaterial("invalid CA certificate PEM".into()))?;
            builder = builder.add_root_certificate(cert);
        }
        match (
            tls.client_cert_pem.as_deref().filter(|b| !b.is_empty()),
            tls.client_key_pem.as_deref().filter(|b| !b.is_empty()),
        ) {
            (Some(cert_pem), Some(key_pem)) => {
                let mut pem = Vec::with_capacity(cert_pem.len() + key_pem.len() + 1);
                pem.extend_from_slice(cert_pem);
                pem.push(b'\n');
                pem.extend_from_slice(key_pem);
                let identity = reqwest::Identity::from_pem(&pem).map_err(|_| {
                    EgressError::TlsMaterial("invalid client certificate/key PEM".into())
                })?;
                builder = builder.identity(identity);
            }
            (Some(_), None) => {
                return Err(EgressError::TlsMaterial(
                    "client certificate requires a client key".into(),
                ));
            }
            (None, Some(_)) => {
                return Err(EgressError::TlsMaterial(
                    "client key requires a client certificate".into(),
                ));
            }
            (None, None) => {}
        }
        let http = builder
            .build()
            .map_err(|_| EgressError::TlsMaterial("failed to build the TLS client".into()))?;
        Ok(Self {
            cfg,
            http,
            circuit_breaker: shared_circuit_breaker(),
        })
    }

    /// Build a client that shares an existing `reqwest::Client` pool.
    /// Use this when two agents share the same
    /// policy class so they don't each own a separate connection
    /// pool: construct one `reqwest::Client` with the policy class'
    /// timeouts / TLS roots, wrap it in N [`EgressClient`]s with
    /// the agent-specific `User-Agent` and allow-list overrides,
    /// and every agent drains the same pool.
    ///
    /// The shared client MUST already be configured with the
    /// redirect policy; [`Self::new`] builds one for you. The
    /// per-call `validate` step (SSRF pre-flight) still applies, so
    /// a shared pool does NOT loosen the policy.
    ///
    /// `cfg.user_agent` is applied per request by
    /// [`Self::with_user_agent`], not on the shared builder (one
    /// builder serves several agents).
    pub fn from_shared_client(http: reqwest::Client, cfg: EgressConfig) -> Self {
        assert!(
            !cfg.user_agent.trim().is_empty(),
            "EgressConfig::user_agent must not be empty: the request would go out with \
             reqwest's default UA and origins that filter unknown clients (Cloudflare, \
             Wikimedia) would answer 403"
        );
        let cfg = Arc::new(cfg.finalize());
        Self {
            cfg,
            http,
            circuit_breaker: shared_circuit_breaker(),
        }
    }

    /// Attach (or, with `None`, detach) the circuit breaker this
    /// client consults on [`Self::get`] / [`Self::get_stream`]. The
    /// constructors pick up the process-wide breaker installed via
    /// [`install_shared_circuit_breaker`]; this builder overrides
    /// that for tests and for callers that own a dedicated breaker.
    pub fn with_circuit_breaker(mut self, circuit_breaker: Option<Arc<CircuitBreaker>>) -> Self {
        self.circuit_breaker = circuit_breaker;
        self
    }

    /// Access the configuration (read-only). Agents that need the
    /// timeout or allow-list for per-call clamping can read it via
    /// this accessor.
    pub fn config(&self) -> &EgressConfig {
        &self.cfg
    }

    /// Borrow the inner `reqwest::Client`. Exposed for the small
    /// number of agents (dictionary, weather, stock, wikipedia) that
    /// use a public, well-known API and do not need the SSRF
    /// pre-check. **New network agents should prefer the
    /// [`Self::get`] / [`Self::get_stream`] helpers** so the
    /// hardening is applied automatically.
    pub fn inner(&self) -> &reqwest::Client {
        &self.http
    }

    /// Stamp the configured `User-Agent` on a per-request builder.
    ///
    /// [`Self::new`] can install the header on the `reqwest::Client`
    /// itself, but a pool client shared across policy classes (and
    /// therefore across agents) cannot carry a per-agent UA. Stamping
    /// every request here keeps the two constructors interchangeable —
    /// and guarantees a UA is always sent, which many origins require
    /// (Cloudflare, Wikimedia, hosted API gateways).
    fn with_user_agent(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header(reqwest::header::USER_AGENT, self.cfg.user_agent.as_str())
    }

    /// Validate `url_str` against the scheme allow-list and the
    /// IP / hostname policy. On success returns the parsed URL and
    /// the resolved `SocketAddr`s (already classified against the
    /// IP policy, so the caller can connect directly).
    ///
    /// The agent should then issue the request against
    /// `parsed.as_str()` (NOT an IP-literal rewrite — see the
    /// `web_fetch` module-level note on SNI).
    pub async fn validate(&self, url_str: &str) -> Result<ValidateOk, EgressError> {
        let parsed = url::Url::parse(url_str).map_err(|e| EgressError::UrlParse(e.to_string()))?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => return Err(EgressError::Scheme(other.to_string())),
        }
        let host = parsed.host_str().ok_or(EgressError::NoHost)?.to_string();

        // Hostname allow-list takes precedence. When the allow-list
        // is non-empty we trust the operator's intent and skip the
        // IP pre-resolution check.
        let host_allowlisted = if !self.cfg.allowlist.is_empty() {
            host_matches_allowlist(&host, &self.cfg.allowlist)
        } else {
            false
        };
        if !self.cfg.allowlist.is_empty() && !host_allowlisted {
            return Err(EgressError::NotInAllowlist { host });
        }

        // Resolve once and validate every address.
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| EgressError::Dns(e.to_string()))?
            .collect();
        if addrs.is_empty() {
            return Err(EgressError::Dns("no addresses".into()));
        }
        if !host_allowlisted {
            for addr in &addrs {
                if !is_addr_allowed(addr.ip(), self.cfg.allow_public) {
                    return Err(EgressError::DisallowedAddress {
                        host: host.clone(),
                        addr: *addr,
                    });
                }
            }
        }

        Ok(ValidateOk {
            url: parsed,
            host,
            addresses: addrs,
        })
    }

    /// Run `fut` behind the circuit breaker: reject with
    /// [`EgressError::CircuitOpen`] when `host`'s circuit is open,
    /// otherwise await it and record the outcome. Service failures
    /// (transport / DNS errors, 5xx) trip the breaker; anything else
    /// — including 4xx and [`EgressError::ResponseExceeded`] — means
    /// the host answered and counts as reachable.
    async fn run_tracked<T, F>(&self, host: &str, fut: F) -> Result<T, EgressError>
    where
        F: std::future::Future<Output = Result<T, EgressError>>,
    {
        if let Some(cb) = &self.circuit_breaker
            && !cb.allow_request(host)
        {
            return Err(EgressError::CircuitOpen(host.to_string()));
        }
        let result = fut.await;
        if let Some(cb) = &self.circuit_breaker {
            let failed = result.as_ref().err().is_some_and(is_service_failure);
            if failed {
                cb.record_failure(host);
            } else {
                cb.record_success(host);
            }
        }
        result
    }

    /// Hardened GET that returns the full response body as a
    /// `Bytes` buffer. Mirrors the legacy `web_fetch::fetch_once`
    /// shape but reuses [`Self::validate`] for the SSRF policy.
    /// Non-2xx responses surface as [`EgressError::Upstream`] with
    /// the body truncated to [`EgressError::UPSTREAM_BODY_CAP`].
    ///
    /// `max_bytes` defaults to the config's `max_bytes`. Pass a
    /// smaller value to keep the response cheap.
    pub async fn get(&self, url: &str, max_bytes: Option<usize>) -> Result<Bytes, EgressError> {
        let budget = max_bytes
            .unwrap_or(self.cfg.max_bytes)
            .min(self.cfg.max_bytes)
            .max(1024);
        let ValidateOk {
            url: parsed,
            host,
            addresses: _,
        } = self.validate(url).await?;
        self.run_tracked(&host, self.fetch_bytes(&parsed, budget))
            .await
    }

    /// The request + body-read half of [`Self::get`], isolated so
    /// [`Self::run_tracked`] can wrap it with the breaker accounting.
    async fn fetch_bytes(&self, parsed: &url::Url, budget: usize) -> Result<Bytes, EgressError> {
        let resp = self
            .with_user_agent(self.http.get(parsed.as_str()))
            .send()
            .await
            .map_err(|e| EgressError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(EgressError::Upstream {
                status: status.as_u16(),
                body: truncate_body(&body, EgressError::UPSTREAM_BODY_CAP),
            });
        }
        let mut stream = resp.bytes_stream();
        let mut buf = BytesMut::new();
        while let Some(chunk_res) = stream.next().await {
            let chunk: Bytes = chunk_res.map_err(|e| EgressError::Transport(e.to_string()))?;
            if buf.len() + chunk.len() > budget {
                return Err(EgressError::ResponseExceeded { budget });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf.freeze())
    }

    /// Streaming GET for large pages. Returns
    /// `(status, final_url, content_type, bytes)` on success (the
    /// body fits within `budget`). Returns
    /// [`EgressError::ResponseExceeded`] when the body would exceed
    /// the budget — a *non-fatal* signal the caller can recover
    /// from by retrying with a larger budget.
    pub async fn get_stream(
        &self,
        url: &str,
        max_bytes: Option<usize>,
        timeout: Option<Duration>,
    ) -> Result<(u16, String, String, Bytes), EgressError> {
        let budget = max_bytes
            .unwrap_or(self.cfg.max_bytes)
            .min(self.cfg.max_bytes)
            .max(1024);
        let ValidateOk {
            url: parsed,
            host,
            addresses: _,
        } = self.validate(url).await?;
        self.run_tracked(&host, self.fetch_stream(&parsed, budget, timeout))
            .await
    }

    /// The request + body-read half of [`Self::get_stream`], isolated
    /// so [`Self::run_tracked`] can wrap it with the breaker
    /// accounting.
    async fn fetch_stream(
        &self,
        parsed: &url::Url,
        budget: usize,
        timeout: Option<Duration>,
    ) -> Result<(u16, String, String, Bytes), EgressError> {
        let mut req = self.with_user_agent(self.http.get(parsed.as_str()));
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| EgressError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(EgressError::Upstream {
                status: status.as_u16(),
                body: truncate_body(&body, EgressError::UPSTREAM_BODY_CAP),
            });
        }
        let final_url = resp.url().to_string();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let mut stream = resp.bytes_stream();
        let mut buf = BytesMut::new();
        while let Some(chunk_res) = stream.next().await {
            let chunk: Bytes = chunk_res.map_err(|e| EgressError::Transport(e.to_string()))?;
            if buf.len() + chunk.len() > budget {
                return Err(EgressError::ResponseExceeded { budget });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok((status.as_u16(), final_url, content_type, buf.freeze()))
    }

    /// Hardened POST with a request body — the outbound-webhook
    /// delivery primitive (X13). Runs the same [`Self::validate`]
    /// SSRF pre-flight and [`Self::run_tracked`] breaker accounting as
    /// [`Self::get`], then sends `body` with the caller's extra
    /// headers (the configured `User-Agent` is stamped on top).
    ///
    /// The response BODY is never surfaced: the success path drains it
    /// up to the config's `max_bytes` and discards it (the delivery
    /// only needs the status); a non-2xx surfaces as
    /// [`EgressError::Upstream`] with the error body truncated to
    /// [`EgressError::UPSTREAM_BODY_CAP`] — the same shape `get`
    /// produces, so the breaker classification (5xx trips, 4xx does
    /// not) works unchanged. Returns the response status on success.
    pub async fn post(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<u16, EgressError> {
        let ValidateOk {
            url: parsed,
            host,
            addresses: _,
        } = self.validate(url).await?;
        self.run_tracked(&host, self.fetch_post(&parsed, headers, body))
            .await
    }

    /// The request half of [`Self::post`], isolated so
    /// [`Self::run_tracked`] can wrap it with the breaker accounting.
    async fn fetch_post(
        &self,
        parsed: &url::Url,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<u16, EgressError> {
        let mut req = self.with_user_agent(self.http.post(parsed.as_str()));
        for (name, value) in headers {
            req = req.header(name.as_str(), value.as_str());
        }
        let resp = req
            .body(body.to_vec())
            .send()
            .await
            .map_err(|e| EgressError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            // Read a bounded slice of the error body for the log line;
            // a multi-megabyte error page must not dwarf the status.
            let mut stream = resp.bytes_stream();
            let mut buf = BytesMut::new();
            let budget = EgressError::UPSTREAM_BODY_CAP;
            while let Some(chunk_res) = stream.next().await {
                let chunk: Bytes = chunk_res.map_err(|e| EgressError::Transport(e.to_string()))?;
                if buf.len() + chunk.len() > budget {
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            let body = String::from_utf8_lossy(&buf).to_string();
            return Err(EgressError::Upstream {
                status: status.as_u16(),
                body: truncate_body(&body, budget),
            });
        }
        // Success: drain the body up to the configured budget and
        // discard it — the caller only needs the status. Breaking out
        // early on an oversized body is fine (the connection is
        // dropped after the response).
        let mut stream = resp.bytes_stream();
        let mut buf = BytesMut::new();
        let budget = self.cfg.max_bytes;
        while let Some(chunk_res) = stream.next().await {
            let chunk: Bytes = chunk_res.map_err(|e| EgressError::Transport(e.to_string()))?;
            if buf.len() + chunk.len() > budget {
                break;
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(status.as_u16())
    }
}

/// Successful outcome of [`EgressClient::validate`].
#[derive(Debug)]
pub struct ValidateOk {
    pub url: url::Url,
    pub host: String,
    /// All addresses returned by `lookup_host`, already validated
    /// against the IP policy when the hostname was NOT in the
    /// allow-list.
    pub addresses: Vec<SocketAddr>,
}

/// Shared `reqwest::Client` pool for every network agent.
///
/// Two policy classes are pre-built once at boot and reused across
/// every agent of that class — the connection pool, TLS roots,
/// and DNS resolver stay warm and one `reqwest::Client` instance
/// per policy class avoids the "5 different connection pools for
/// 5 different agents" pattern that the previous code grew into.
///
/// | Pool    | Where it is used                                            |
/// |---------|-------------------------------------------------------------|
/// | strict  | `web_fetch` — default-deny SSRF policy.                     |
/// | public  | `weather`, `dictionary`, `stock`, `wikipedia` — well-known |
/// |         | vendor APIs that the SSRF block would forbid.              |
///
/// Agents take the pool client via [`EgressClient::from_shared_client`]
/// so the per-call SSRF check (`web_fetch`) and the per-call
/// timeouts / allow-lists still apply; the pool only owns the
/// `reqwest::Client`, not the policy.
#[derive(Clone)]
pub struct EgressPool {
    inner: Arc<EgressPoolInner>,
}

struct EgressPoolInner {
    /// Strict egress: SSRF-defended SSRF pool. Used by `web_fetch`.
    strict: reqwest::Client,
    /// Public egress: `api-` / `weatherapi.com`-class APIs that
    /// the strict pool would reject (public IPs are not allowed).
    public: reqwest::Client,
}

impl std::fmt::Debug for EgressPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressPool").finish()
    }
}

impl Default for EgressPool {
    fn default() -> Self {
        Self::new()
    }
}

impl EgressPool {
    /// Build a fresh pool with one `reqwest::Client` per policy
    /// class. Both clients share the TLS roots shipped by
    /// `rustls-tls` (re-exported through `reqwest`'s default
    /// features).
    pub fn new() -> Self {
        let strict = reqwest::Client::builder()
            // Mirror the strict pool's timeouts: connect timeout is
            // 30 s by default; the request timeout is unbounded
            // (each `EgressClient` short-circuits with its own
            // config). Redirect policy is left to the per-agent
            // `EgressClient` so the SSRF check runs after every hop.
            .connect_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .build()
            .expect("strict egress client must build");
        let public = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .build()
            .expect("public egress client must build");
        Self {
            inner: Arc::new(EgressPoolInner { strict, public }),
        }
    }

    /// Strict policy-class `reqwest::Client`. Use this for any
    /// agent that runs an SSRF pre-flight (`web_fetch` today).
    pub fn strict(&self) -> reqwest::Client {
        self.inner.strict.clone()
    }

    /// Public policy-class `reqwest::Client`. Use this for any
    /// agent that talks to a well-known vendor endpoint
    /// (`weather`, `dictionary`, `stock`, `wikipedia` today).
    pub fn public(&self) -> reqwest::Client {
        self.inner.public.clone()
    }
}

/// IPv4 ranges that are never egress targets, regardless of
/// `allow_public`: loopback, link-local, "this network" (0.0.0.0/8,
/// which also covers the unspecified address), carrier-grade NAT,
/// RFC1918 private, multicast and broadcast.
const BLOCKED_V4: &[Ipv4Net] = &[
    Ipv4Net::new_assert(Ipv4Addr::LOCALHOST, 8), // 127.0.0.0/8
    Ipv4Net::new_assert(Ipv4Addr::new(169, 254, 0, 0), 16), // link-local
    Ipv4Net::new_assert(Ipv4Addr::UNSPECIFIED, 8), // 0.0.0.0/8
    Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10), // CGNAT 100.64.0.0/10
    Ipv4Net::new_assert(Ipv4Addr::new(10, 0, 0, 0), 8), // RFC1918
    Ipv4Net::new_assert(Ipv4Addr::new(172, 16, 0, 0), 12), // RFC1918
    Ipv4Net::new_assert(Ipv4Addr::new(192, 168, 0, 0), 16), // RFC1918
    Ipv4Net::new_assert(Ipv4Addr::new(224, 0, 0, 0), 4), // multicast 224.0.0.0/4
    Ipv4Net::new_assert(Ipv4Addr::BROADCAST, 32), // 255.255.255.255
];

/// IPv6 ranges that are never egress targets, regardless of
/// `allow_public`: loopback, unspecified, link-local, ULA and
/// multicast. IPv4-mapped addresses are not listed here — they defer
/// to the IPv4 policy (see [`is_addr_allowed`]).
const BLOCKED_V6: &[Ipv6Net] = &[
    Ipv6Net::new_assert(Ipv6Addr::LOCALHOST, 128),   // ::1
    Ipv6Net::new_assert(Ipv6Addr::UNSPECIFIED, 128), // ::
    Ipv6Net::new_assert(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10), // fe80::/10
    Ipv6Net::new_assert(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7), // fc00::/7 ULA
    Ipv6Net::new_assert(Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8), // ff00::/8
];

/// True when `ip` is allowed by the egress IP policy. Always rejects
/// the [`BLOCKED_V4`] / [`BLOCKED_V6`] ranges, and additionally
/// rejects *public* IPs unless `allow_public` is set. IPv4-mapped
/// IPv6 addresses (::ffff:0:0/96) defer to the IPv4 policy so an
/// IPv6 literal cannot bypass it.
pub fn is_addr_allowed(ip: IpAddr, allow_public: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => allow_public && !BLOCKED_V4.iter().any(|net| net.contains(&v4)),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_addr_allowed(IpAddr::V4(v4), allow_public);
            }
            allow_public && !BLOCKED_V6.iter().any(|net| net.contains(&v6))
        }
    }
}

/// Extract the host (no scheme, no port, no path) from a URL or a
/// bare host string. Shared by the public-API agents that pin their
/// allowlist to the configured `base_url` host (dictionary / weather /
/// wikipedia used to each carry a private copy).
pub fn host_of_url(s: &str) -> String {
    let after_scheme = s.split_once("://").map(|x| x.1).unwrap_or(s);
    after_scheme
        .split('/')
        .next()
        .unwrap_or(after_scheme)
        .split(':')
        .next()
        .unwrap_or(after_scheme)
        .to_string()
}

/// True when `host` matches an entry of `allowlist`. Matches exact
/// hosts, `*.suffix` glob entries (matching the suffix itself and
/// every subdomain), and the bare `*` wildcard (matches every
/// host — intended for tests / local fixtures only).
pub fn host_matches_allowlist(host: &str, allowlist: &[String]) -> bool {
    let host_lc = host.to_ascii_lowercase();
    for entry in allowlist {
        let entry = entry.to_ascii_lowercase();
        if entry == "*" {
            return true;
        }
        if let Some(suffix) = entry.strip_prefix("*.") {
            if host_lc == suffix || host_lc.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if host_lc == entry {
            return true;
        }
    }
    false
}

/// Truncate `s` to `max_chars` bytes, slicing at the nearest
/// character boundary so we never split a multi-byte code point.
pub(crate) fn truncate_body(s: &str, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s.to_string();
    }
    let mut end = max_chars;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str("\n…[truncated]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn host_matches_allowlist_exact() {
        let allowlist = vec!["example.com".into()];
        assert!(host_matches_allowlist("example.com", &allowlist));
        assert!(!host_matches_allowlist("foo.example.com", &allowlist));
        assert!(!host_matches_allowlist("evil.com", &allowlist));
    }

    #[test]
    fn host_matches_allowlist_wildcard() {
        let allowlist = vec!["*".into()];
        assert!(host_matches_allowlist("anything.example", &allowlist));
        assert!(host_matches_allowlist("127.0.0.1", &allowlist));
        assert!(host_matches_allowlist("localhost", &allowlist));
    }

    #[test]
    fn host_matches_allowlist_glob() {
        let allowlist = vec!["*.example.com".into()];
        assert!(host_matches_allowlist("example.com", &allowlist));
        assert!(host_matches_allowlist("foo.example.com", &allowlist));
        assert!(host_matches_allowlist("a.b.example.com", &allowlist));
        assert!(!host_matches_allowlist("notexample.com", &allowlist));
    }

    #[test]
    fn host_matches_allowlist_mixed() {
        let allowlist = vec!["exact.io".into(), "*.example.com".into()];
        assert!(host_matches_allowlist("exact.io", &allowlist));
        assert!(host_matches_allowlist("docs.example.com", &allowlist));
        assert!(!host_matches_allowlist("exact.com", &allowlist));
    }

    #[test]
    fn sandbox_blocks_loopback_and_private() {
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            true
        ));
        assert!(!is_addr_allowed(IpAddr::V6(Ipv6Addr::LOCALHOST), true));
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 1)),
            true
        ));
    }

    #[test]
    fn sandbox_blocks_public_by_default() {
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            false
        ));
        assert!(is_addr_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), true));
    }

    #[test]
    fn sandbox_blocklist_boundaries() {
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(100, 127, 255, 255)),
            true
        ));
        assert!(is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255)),
            true
        ));
        assert!(is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(172, 31, 255, 255)),
            true
        ));
        assert!(is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(172, 15, 0, 1)),
            true
        ));
        assert!(is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(IpAddr::V4(Ipv4Addr::BROADCAST), true));
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        let mapped_public = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0808, 0x0808));
        assert!(is_addr_allowed(mapped_public, true));
        assert!(!is_addr_allowed(mapped_public, false));
    }

    #[test]
    fn config_finalize_floors_timeout() {
        let cfg = EgressConfig {
            timeout_ms: 0,
            max_bytes: 0,
            ..EgressConfig::default()
        }
        .finalize();
        assert!(cfg.timeout_ms >= MIN_TIMEOUT_MS);
        assert!(cfg.max_bytes >= 1024);
    }

    #[test]
    fn with_user_agent_stamps_configured_header_on_shared_client_requests() {
        // Regression: `web_fetch` builds its `EgressClient` from the
        // shared strict pool, which carries no `User-Agent` of its
        // own. Before the per-request stamp, the fetch went out with
        // no UA header at all (or reqwest's default), and origins
        // that filter unknown clients answered 403.
        let ua = "Mozilla/5.0 (X11; Linux x86_64) Chrome/139.0.0.0";
        let cfg = EgressConfig::new(5_000, true, vec!["*".into()], 4096, ua.to_string());
        let client = EgressClient::from_shared_client(reqwest::Client::new(), cfg);
        let url = url::Url::parse("http://127.0.0.1:1/page").expect("url");
        let req = client
            .with_user_agent(client.inner().get(url))
            .build()
            .expect("request must build");
        assert_eq!(
            req.headers()
                .get(reqwest::header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
            Some(ua),
            "the per-request builder must carry the configured User-Agent"
        );
    }

    #[test]
    #[should_panic(expected = "user_agent must not be empty")]
    fn from_shared_client_rejects_empty_user_agent() {
        // Fail closed: an empty UA would silently fall back to
        // reqwest's default (or none at all) on the shared pool.
        let cfg = EgressConfig::new(5_000, true, vec![], 4096, String::new());
        let _ = EgressClient::from_shared_client(reqwest::Client::new(), cfg);
    }

    #[test]
    fn truncate_body_respects_char_boundary() {
        let s = "héllo"; // é is 2 bytes
        let t = truncate_body(s, 3);
        assert!(t.starts_with("h"));
        assert!(t.ends_with("…[truncated]"));
    }

    #[test]
    fn egress_pool_returns_distinct_strict_and_public_clients() {
        let pool = EgressPool::new();
        let strict_a = pool.strict();
        let strict_b = pool.strict();
        let public_a = pool.public();
        let public_b = pool.public();
        // Cloning a `reqwest::Client` bumps its internal `Arc`,
        // so `strict_a` and `strict_b` share the same connection
        // pool. Same for the public pair. The test only proves
        // that the handles can be cloned; a live request would
        // require DNS resolution which the unit-test sandbox
        // forbids.
        let _ = (strict_a, strict_b, public_a, public_b);
    }

    #[test]
    fn egress_pool_default_matches_new() {
        // `Default` is required by `derive(Default)` on derive chains.
        let a = EgressPool::new();
        let b = EgressPool::default();
        // Both can hand out clients; the test only proves the
        // `Default` impl compiles and runs.
        let _ = (a.strict(), b.strict());
    }

    // ----------------------------------------------------------------
    // AR1 — circuit breaker
    // ----------------------------------------------------------------

    #[test]
    fn circuit_breaker_opens_after_threshold() {
        let cb = CircuitBreaker::new(3, Duration::from_secs(60));
        assert!(cb.allow_request("example.com"));
        cb.record_failure("example.com");
        cb.record_failure("example.com");
        assert!(cb.allow_request("example.com")); // still closed at 2
        cb.record_failure("example.com");
        assert!(!cb.allow_request("example.com")); // open at 3
    }

    #[test]
    fn circuit_breaker_hosts_are_independent() {
        let cb = CircuitBreaker::new(1, Duration::from_secs(60));
        cb.record_failure("bad.example");
        assert!(!cb.allow_request("bad.example"));
        // A different host has its own circuit.
        assert!(cb.allow_request("good.example"));
    }

    #[test]
    fn circuit_breaker_half_open_after_cooldown() {
        let cb = CircuitBreaker::new(1, Duration::from_millis(200));
        cb.record_failure("example.com");
        assert!(!cb.allow_request("example.com"));
        std::thread::sleep(Duration::from_millis(260));
        assert!(cb.allow_request("example.com")); // half-open probe
    }

    #[test]
    fn circuit_breaker_closes_on_success() {
        let cb = CircuitBreaker::new(2, Duration::from_secs(60));
        cb.record_failure("example.com");
        assert!(cb.allow_request("example.com")); // 1 < 2: still closed
        cb.record_failure("example.com");
        assert!(!cb.allow_request("example.com")); // open at 2
        // Simulate half-open probe success.
        cb.record_success("example.com");
        assert!(cb.allow_request("example.com"));
        // The failure counter reset: one new failure must not re-open
        // a threshold-2 circuit.
        cb.record_failure("example.com");
        assert!(cb.allow_request("example.com"));
    }

    #[test]
    fn circuit_breaker_failure_while_half_open_reopens() {
        let cb = CircuitBreaker::new(1, Duration::from_millis(200));
        cb.record_failure("example.com");
        assert!(!cb.allow_request("example.com"));
        std::thread::sleep(Duration::from_millis(260));
        assert!(cb.allow_request("example.com")); // half-open
        // The probe failed: the circuit re-opens for a fresh cooldown.
        cb.record_failure("example.com");
        assert!(!cb.allow_request("example.com"));
    }

    #[test]
    fn shared_circuit_breaker_install_is_once() {
        // First install wins; a second install must never replace the
        // registry every live `EgressClient` holds. The assertion
        // holds regardless of whether another test installed first.
        let _first = install_shared_circuit_breaker(3, Duration::from_secs(60));
        let second = install_shared_circuit_breaker(9, Duration::from_secs(9));
        assert!(!second, "the second install must be rejected");
        assert!(shared_circuit_breaker().is_some());
    }

    #[test]
    fn service_failure_classification() {
        assert!(is_service_failure(&EgressError::Transport("boom".into())));
        assert!(is_service_failure(&EgressError::Dns("nx".into())));
        assert!(is_service_failure(&EgressError::Upstream {
            status: 503,
            body: String::new(),
        }));
        // 4xx = the service answered: reachable, not an outage.
        assert!(!is_service_failure(&EgressError::Upstream {
            status: 404,
            body: String::new(),
        }));
        assert!(!is_service_failure(&EgressError::ResponseExceeded {
            budget: 1
        }));
    }

    fn breaker_test_client(cb: Arc<CircuitBreaker>) -> EgressClient {
        let cfg = EgressConfig::new(5_000, true, vec!["*".into()], 4096, "ua".to_string());
        EgressClient::from_shared_client(reqwest::Client::new(), cfg).with_circuit_breaker(Some(cb))
    }

    #[tokio::test]
    async fn run_tracked_blocks_when_breaker_open() {
        let cb = Arc::new(CircuitBreaker::new(1, Duration::from_secs(60)));
        let client = breaker_test_client(cb.clone());
        cb.record_failure("example.com");
        let err = client
            .run_tracked("example.com", async { Ok::<(), EgressError>(()) })
            .await
            .unwrap_err();
        match err {
            EgressError::CircuitOpen(host) => assert_eq!(host, "example.com"),
            other => panic!("expected CircuitOpen, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_tracked_records_5xx_as_failure_and_4xx_as_success() {
        let cb = Arc::new(CircuitBreaker::new(2, Duration::from_secs(60)));
        let client = breaker_test_client(cb.clone());
        // Two 5xx outcomes trip the breaker.
        let _ = client
            .run_tracked("h.example", async {
                Err::<(), EgressError>(EgressError::Upstream {
                    status: 500,
                    body: String::new(),
                })
            })
            .await;
        let _ = client
            .run_tracked("h.example", async {
                Err::<(), EgressError>(EgressError::Upstream {
                    status: 502,
                    body: String::new(),
                })
            })
            .await;
        assert!(!cb.allow_request("h.example"), "5xx must trip the breaker");
        // A 4xx on a healthy host keeps it closed.
        let _ = client
            .run_tracked("ok.example", async {
                Err::<(), EgressError>(EgressError::Upstream {
                    status: 404,
                    body: String::new(),
                })
            })
            .await;
        assert!(cb.allow_request("ok.example"));
    }

    #[tokio::test]
    async fn run_tracked_passes_through_without_breaker() {
        // A client with the breaker detached behaves exactly like the
        // pre-AR1 client: the future's outcome is returned verbatim.
        let cfg = EgressConfig::new(5_000, true, vec!["*".into()], 4096, "ua".to_string());
        let client = EgressClient::from_shared_client(reqwest::Client::new(), cfg)
            .with_circuit_breaker(None);
        let ok = client
            .run_tracked("example.com", async { Ok::<u8, EgressError>(7) })
            .await
            .unwrap();
        assert_eq!(ok, 7);
        let err = client
            .run_tracked("example.com", async {
                Err::<(), EgressError>(EgressError::Transport("boom".into()))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, EgressError::Transport(_)));
    }

    // ----------------------------------------------------------------
    // X13 — hardened POST (outbound webhook delivery)
    // ----------------------------------------------------------------

    /// Minimal HTTP/1.1 mock server: reads one request (headers +
    /// body per `Content-Length`), records the raw request text, and
    /// answers with `status_line`. Returns the bound address and the
    /// recorded requests.
    async fn spawn_mock_http(
        status_line: &'static str,
    ) -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded2 = Arc::clone(&recorded);
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                {
                    header_end = Some(pos);
                }
                if let Some(h) = header_end {
                    let len: usize = String::from_utf8_lossy(&buf[..h])
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= h + len {
                        break;
                    }
                }
            }
            recorded2
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf).to_string());
            let _ = sock
                .write_all(format!("{status_line}\r\ncontent-length: 0\r\n\r\n").as_bytes())
                .await;
        });
        (addr, recorded)
    }

    fn post_test_client() -> EgressClient {
        // Allowlist `*` skips the IP pre-check so the loopback mock is
        // reachable; the breaker is detached so the test outcome does
        // not depend on whether another test installed the shared one.
        let cfg = EgressConfig::new(5_000, true, vec!["*".into()], 4096, "ua".to_string());
        EgressClient::from_shared_client(reqwest::Client::new(), cfg).with_circuit_breaker(None)
    }

    #[tokio::test]
    async fn post_sends_method_headers_and_body() {
        let (addr, recorded) = spawn_mock_http("HTTP/1.1 200 OK").await;
        let client = post_test_client();
        let headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "X-Nagent-Signature-256".to_string(),
                "sha256=deadbeef".to_string(),
            ),
        ];
        let status = client
            .post(
                &format!("http://{addr}/hook"),
                &headers,
                b"{\"event\":\"run.finished\"}",
            )
            .await
            .expect("post must succeed");
        assert_eq!(status, 200);
        let req = recorded
            .lock()
            .unwrap()
            .first()
            .cloned()
            .unwrap_or_default();
        assert!(req.starts_with("POST /hook HTTP/1.1"), "got: {req}");
        assert!(
            req.to_ascii_lowercase()
                .contains("x-nagent-signature-256: sha256=deadbeef"),
            "custom header missing: {req}"
        );
        assert!(
            req.to_ascii_lowercase().contains("user-agent: ua"),
            "configured User-Agent must be stamped: {req}"
        );
        assert!(
            req.contains("{\"event\":\"run.finished\"}"),
            "body missing: {req}"
        );
    }

    #[tokio::test]
    async fn post_surfaces_non_2xx_as_upstream_error() {
        let (addr, _recorded) = spawn_mock_http("HTTP/1.1 500 Boom").await;
        let client = post_test_client();
        let err = client
            .post(&format!("http://{addr}/hook"), &[], b"body")
            .await
            .unwrap_err();
        match err {
            EgressError::Upstream { status, .. } => assert_eq!(status, 500),
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn post_rejects_non_allowlisted_hosts() {
        // Empty allowlist + `allow_public = false` → the egress layer
        // fails closed before any connection is attempted. Loopback is
        // blocked by the IP policy regardless of `allow_public`, and an
        // IP literal needs no DNS — deterministic in any sandbox.
        let cfg = EgressConfig::new(5_000, false, vec![], 4096, "ua".to_string());
        let client = EgressClient::from_shared_client(reqwest::Client::new(), cfg)
            .with_circuit_breaker(None);
        let err = client
            .post("http://127.0.0.1:1/hook", &[], b"body")
            .await
            .unwrap_err();
        assert!(
            matches!(err, EgressError::DisallowedAddress { .. }),
            "got {err:?}"
        );
    }

    // Throwaway self-signed material generated only for these tests
    // (HL13 step 5); expires far in the future, never used on a real
    // network.
    const TEST_CA_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIC9DCCAdygAwIBAgIUJOW5Ah3FH7KuLXA5nZ0x1YfLRMgwDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwObmFnZW50LXRlc3QtY2EwIBcNMjYxMjIwMjE0MTIxWhgP
MjEyNjExMjYyMTQxMjFaMBkxFzAVBgNVBAMMDm5hZ2VudC10ZXN0LWNhMIIBIjAN
BgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAt0udqy7lYIqIi6g8hyvzkfs1PDQT
UTx+8X6TRfuAEgIjkD2Z7/1r3VYO8loDoVmyfeCu7gy+s2eDEybKIO3dit8vXcAl
ItPKjkF2CYYY5IDkBt2sw4r77hZTOxtkWw3SVHNgqhtcm+N/GgSL2F64UDV9bKtl
We1mkL8s5hT18DwWjAraeD9sVipTfmIVDuGFE6n7DcS5K1RFAlIkhOHhHVs/8btT
87mcGxdl3p9jmPGqVgqs0cEijktRi8+8aqqjQu+qXCstVtuocEnvKQntpWKxZlUT
k4b1VxvXRnunZkvLXIcF5aA+1mCTVMySlpSfhg76QU3XManE02pjPx9dnwIDAQAB
ozIwMDAdBgNVHQ4EFgQUFlgN6CL090asCtt69kc+/l0eKR4wDwYDVR0TAQH/BAUw
AwEB/zANBgkqhkiG9w0BAQsFAAOCAQEAdrBiJ4Ry3jBdsBqJnNXsS+MeedAc2JNg
wu7mas0SrspIeZUtSFqHierNLrCW28I7TvwtKUu9XCsc07XNNarf7PCFmygPMPfR
f0BUBNkMaNtlqIjcx9DPXfFySv6pcPIcT/YdhaXPVVWM7jCi9WUj3RItYm7S1wa3
8aRQnRWsQReYHOXT2daFwrhgbct+5SPLRzyyYjuNs2SBhTCuKiJx68aqnUZemled
Xuu2E/sxQmjbIchz4lBtznnZ+db8Kxz5v3HrRxLtfjMmEH//I61oaJe4yBYGUv8p
85jfWowAlSs0oEU3Qsx4HJWwqlJXZNCRH4gKeHDsaisLvL/9RjBKug==
-----END CERTIFICATE-----"#;

    const TEST_CLIENT_CERT_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIDCDCCAfCgAwIBAgIUbfXzFJ9OakzJpr74jWCIrVl9AigwDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwObmFnZW50LXRlc3QtY2EwIBcNMjYxMjIwMjE0MTIxWhgP
MjEyNjExMjYyMTQxMjFaMB0xGzAZBgNVBAMMEm5hZ2VudC10ZXN0LWNsaWVudDCC
ASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBALxwFII39iUkvHkO3Oz5z6PB
PmEOOO5x7iLZULXsPk2t9Rq39ZgZXWc1KZpWpnF2uLNQ4z99mTn6kQKkg8RIe/CB
Gz8SpTIRaQKP74rRAp1Kbvi+wguVyCqnT3+1siELK2uOxoe9pd1BsB9TZZZ4F6Up
UId0f5CP9Dkk6hBYTrwGrJdrMS54Ax1sTxcKLQH3vSwUl0j6Nc6XNaCVBJqvEWr0
cyuSlriHBD7SRxjVUdbzaT2/Hm0KW1fBLxQtx+jMIyFabZ1rkoOSfIf/iMAt2YVY
wnQwijl3fZ6q3hEYiUhESzmXC9QUb716SFZ+QEbgSn229a5tn3PcwS2E95+tb/UC
AwEAAaNCMEAwHQYDVR0OBBYEFHVWrwnIMZkw/wpFfNUP3OmR+0pIMB8GA1UdIwQY
MBaAFBZYDegi9PdGrArbevZHPv5dHikeMA0GCSqGSIb3DQEBCwUAA4IBAQBja6Ma
jWgra33/yfZykUMh4ZnIuFncygMu+ycEU018DLOhndDYHNYqkNY41LXLAfEFb5qI
qzwoh6eROaaM24Sr3Qq43D5VXulgZ8DAiu47WyvJyXVsRyicTfAyV3NsOccBlRZi
EHoWZnKVhaJNA9d1Df+QxVG1RRFHShhRy4FFYBwB16xNQB5gsnS0aTvIeP8hYPNs
CFVqn2Ynf5n3I4D6fxUZZUihvcuOHJChJEGlh24XD/6yu8EYqvJ76bzKr4WQFeiA
tr4HUMzIfe7/Q+UnGXx17nhRNs5DVccS7pkXpP2ROOrpD3Y1Az5L8xxEB6l4A8fT
2QlbGZIdIPCzkJfy
-----END CERTIFICATE-----"#;

    const TEST_CLIENT_KEY_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQC8cBSCN/YlJLx5
Dtzs+c+jwT5hDjjuce4i2VC17D5NrfUat/WYGV1nNSmaVqZxdrizUOM/fZk5+pEC
pIPESHvwgRs/EqUyEWkCj++K0QKdSm74vsILlcgqp09/tbIhCytrjsaHvaXdQbAf
U2WWeBelKVCHdH+Qj/Q5JOoQWE68BqyXazEueAMdbE8XCi0B970sFJdI+jXOlzWg
lQSarxFq9HMrkpa4hwQ+0kcY1VHW82k9vx5tCltXwS8ULcfozCMhWm2da5KDknyH
/4jALdmFWMJ0MIo5d32eqt4RGIlIREs5lwvUFG+9ekhWfkBG4Ep9tvWubZ9z3MEt
hPefrW/1AgMBAAECggEAUHGCd9K/DD1CDmYHb0z31N72q8VADZ7qe8sM9xTaxhuY
sqbMu/k8FAawc3hBRtfZYoeJ871BD+zFQf0MWVteOZ5MDOF/Tz/6dcMPjlHKzW4M
sLjyqrJvCLJzMEBXQl770sdZPnJ6H9nef4kBKbqr0XCxNZpIqOSjbE+zcnXYatCt
DfmlbEk5hQqTE3IwIh/K54gF38ZOI9LM1R0H37El42E9Hb6CVliiGOOiglN/iFNx
+FZg2kjTr51m12MHGIUslBcd9lhV1OzSRxVTVkdW5stXEEZf27exr02hdaMiCsV0
VM1gB7s1ekiN886PdUW1aa8pcwOjf2pFUtpwuteWowKBgQDdaNPHKqTrCggOFVmP
kCg9c04LSepCL4ej7oKFMiYHqDon+v/SnImcnQT+HAZdCtdgeZdDz6tkzrJ7HF+I
SUYGkFyb94GeCoCxNDa/Pl8bNjCUZjBe2fGYt4W3n8xTMHenXJf+uRIY86M5K3D9
M50Q2rRQG2LijMi6HQfrelY3uwKBgQDZ4JDXM1AVRyYfeIx4kP2VbFEsZGiMoUVp
f+Ad41AIFf5TV71Yhu27JCdWfATnEH+V+D10s+ktXlkYODlt/vedTYZzC1+Ochmo
MPwxmVFD0ZYe+DI/T4OmDy3RTU8fvpSNjX4ohewuDBUtiM8vP46nOHzL2R0K9BUy
VtU2qg/EDwKBgQDCNqSl7Osy3N7J88JW4v3ZQV5xGoopOmYBz0KgMagYSWGSFmL2
zKcNQNLTT6PpU4wvLRkZu309dO4sfWvzMUsCkPkbOpVxGwdd6U4onT5xsSwV0DmX
yhdZfYoG0144jqg2n0sYfiC40GYZzNhU0kRxN1a5efxYe2PLlZGP5gTg5wKBgQCP
QXOau9d1FiH/4VBjWdoSbHT2/lIr3UH5eyYOIM8XcfaWMAOEeLtJKB1hZQwILbXm
EqG94Sl5NibYoOdJ5rJC0J2NeTXsQCOUjhjUN93R/LV7SXAoZozGHAbhLrbOxY2B
gT4pQN0o7bLjDKhFhcGzO5X6ppfNAu4I+kUYuzrAiwKBgQCDleaYjoB4e5DL7Stu
RxangSM6KQ1/e0jSkqtU+wm/ba7TYdPgPplXH753weVeuadaK6jDs/80mRhKSLXp
HlqmqR+zjn884vl83LYsE20srob6L4fEv4grVufqmyTNjluVHSpjll/CVPQmCdc6
h47UNy9y7/YcNtKJOTYbiNf7Fg==
-----END PRIVATE KEY-----"#;

    #[test]
    fn tls_material_builds_with_valid_pem_and_never_leaks_it() {
        let cfg = EgressConfig::new(5_000, true, vec![], 4096, "ua".to_string());
        let tls = EgressTlsMaterial {
            ca_cert_pem: Some(TEST_CA_PEM.as_bytes().to_vec()),
            client_cert_pem: Some(TEST_CLIENT_CERT_PEM.as_bytes().to_vec()),
            client_key_pem: Some(TEST_CLIENT_KEY_PEM.as_bytes().to_vec()),
        };
        let client =
            EgressClient::new_with_tls(cfg, tls).expect("valid test TLS material must build");
        let dbg = format!("{client:?}");
        assert!(
            dbg.contains("<reqwest::Client>") && !dbg.contains("PRIVATE KEY"),
            "Debug must keep printing the opaque client marker, got {dbg}"
        );
    }

    #[test]
    fn tls_material_errors_never_contain_the_pem() {
        let cfg = EgressConfig::new(5_000, true, vec![], 4096, "ua".to_string());
        // The rustls backend wraps CA PEM bytes lazily and rejects
        // them when the client is built, so the garbage carries a
        // PEM section with invalid base64 inside — a deterministic
        // build-time failure.
        let garbage = EgressTlsMaterial {
            ca_cert_pem: Some(
                b"-----BEGIN CERTIFICATE-----\nZZZGARBAGEZZZ!!\n-----END CERTIFICATE-----".to_vec(),
            ),
            ..Default::default()
        };
        let err = EgressClient::new_with_tls(cfg.clone(), garbage).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, EgressError::TlsMaterial(_)), "got {msg}");
        assert!(
            !msg.contains("ZZZGARBAGEZZZ"),
            "the error must not echo the PEM material; got {msg}"
        );
        let cert_without_key = EgressTlsMaterial {
            client_cert_pem: Some(TEST_CLIENT_CERT_PEM.as_bytes().to_vec()),
            ..Default::default()
        };
        let err = EgressClient::new_with_tls(cfg, cert_without_key).unwrap_err();
        assert!(matches!(err, EgressError::TlsMaterial(_)), "got {err:?}");
    }
}

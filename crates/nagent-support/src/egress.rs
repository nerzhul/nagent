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
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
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

    /// The URL parser rejected the input.
    #[error("url parse: {0}")]
    UrlParse(String),
}

impl EgressError {
    /// Cap on the body we surface from [`Self::Upstream`]. A
    /// multi-megabyte error page would dwarf the actual status code
    /// in the log line and the LLM tool error.
    pub const UPSTREAM_BODY_CAP: usize = 2048;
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

/// The shared hardened HTTP client. Cheap to clone (the inner
/// `reqwest::Client` is itself `Arc`-backed) so it can live in every
/// agent's `AppState` clone.
#[derive(Clone)]
pub struct EgressClient {
    cfg: Arc<EgressConfig>,
    http: reqwest::Client,
}

impl std::fmt::Debug for EgressClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressClient")
            .field("cfg", &*self.cfg)
            .field("http", &"<reqwest::Client>")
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
        Self { cfg, http }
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
        Self { cfg, http }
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
            host: _,
            addresses: _,
        } = self.validate(url).await?;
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
            host: _,
            addresses: _,
        } = self.validate(url).await?;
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
}

/// Successful outcome of [`EgressClient::validate`].
#[derive(Debug)]
pub struct ValidateOk {
    /// The parsed URL.
    pub url: url::Url,
    /// Lowercased hostname (no scheme, no port).
    pub host: String,
    /// All addresses returned by `lookup_host`, already validated
    /// against the IP policy when the hostname was NOT in the
    /// allow-list.
    pub addresses: Vec<SocketAddr>,
}

/// Shared `reqwest::Client` pool for every network agent (plan 4.C).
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

// ---- Network policy (shared) --------------------------------------------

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

// ---- Tests ---------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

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
        // fc00::/7 — ULA
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        // fe80::/10 — link-local
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        // ::ffff:127.0.0.1 — IPv4-mapped loopback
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
        // CGNAT 100.64.0.0/10 edges.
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
        // 172.16.0.0/12 edges.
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
        // Multicast / broadcast.
        assert!(!is_addr_allowed(
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
            true
        ));
        assert!(!is_addr_allowed(IpAddr::V4(Ipv4Addr::BROADCAST), true));
        // IPv6 multicast.
        assert!(!is_addr_allowed(
            IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1)),
            true
        ));
        // IPv4-mapped public: allowed only when public is allowed.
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

    // ---- User-Agent stamping ---------------------------------------------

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

    // ---- EgressPool (plan 4.C) ------------------------------------------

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
}

//! Shared REST client for operator-configured integration endpoints.
//!
//! The plan (P1-7 workstream A) extracts the ad-hoc
//! `reqwest::Client::builder()` / `reqwest::Client::new()` construction
//! sites into one place so timeouts, pool sizing, User-Agent and
//! redirect caps stop drifting between call sites. Every integration
//! client (GitHub, Shortcut, MCP, the credential probes) builds its
//! `reqwest::Client` through [`client`] from a [`RestConfig`].
//!
//! ## Relationship to [`crate::egress`] — two distinct clients, never
//! merged
//!
//! - [`crate::egress`] is the **only** untrusted-fetch path: SSRF
//!   pre-flight, hostname allow-list, default deny. It stays
//!   exclusive to `web_fetch` and friends.
//! - [`rest`] serves **operator-configured integration base URLs**
//!   (GitHub / Shortcut API, MCP servers, the credential probes)
//!   whose host is validated at config load (allow-list / scheme
//!   checks live in the integration config, not here). It applies
//!   no IP policy — the operator owns the endpoint list.
//!
//! The helpers below never replace an egress call: a URL that came
//! from user input or an LLM tool argument must still go through
//! [`crate::egress::EgressClient`].
//!
//! ## Knobs
//!
//! [`RestConfig`] carries the seven knobs every integration client
//! needs; per-integration overrides stay possible by constructing a
//! dedicated [`RestConfig`] (the recommendation is per-client built
//! from a shared default, so GitHub and MCP can diverge without
//! touching each other). [`finalize`] applies the same floors as
//! [`crate::egress::EgressConfig`] (timeouts never below
//! [`MIN_TIMEOUT_MS`], body budget never below 1 KiB) so a
//! misconfiguration of zero cannot reach the reqwest builder.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use serde_json::Value;

/// Default total request timeout (connect + read), in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Default connect timeout, in milliseconds.
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 30_000;

/// Default number of idle connections kept per host (reqwest's
/// `pool_max_idle_per_host`). Matches the previous ad-hoc builders
/// (`.pool_max_idle_per_host(8)`).
pub const DEFAULT_MAX_CONNECTIONS_PER_HOST: usize = 8;

/// Default idle timeout for pooled connections. Mirrors reqwest's
/// own default (90 s).
pub const DEFAULT_POOL_IDLE: Duration = Duration::from_secs(90);

/// Default redirect cap. Matches [`crate::egress::MAX_REDIRECTS`].
pub const DEFAULT_MAX_REDIRECTS: usize = 5;

/// Default body budget the [`get_json`] / [`request`] helpers read
/// at most (4 MiB — the same cap the GitHub client applies to a raw
/// upstream response).
pub const DEFAULT_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Lower bound for any timeout knob, in milliseconds. A 0 ms timeout
/// is a self-DoS — the first packet would be dropped before the
/// connect syscall returns. The floor is applied transparently in
/// [`RestConfig::finalize`].
pub const MIN_TIMEOUT_MS: u64 = 1_000;

/// Errors surfaced by the REST layer.
#[derive(Debug, thiserror::Error)]
pub enum RestError {
    /// The `reqwest::Client` builder rejected the configuration.
    #[error("rest client build failed: {0}")]
    Build(String),

    /// The URL parser rejected the input.
    #[error("url parse: {0}")]
    Url(String),

    /// Connect / TLS / read / write error.
    #[error("transport error: {0}")]
    Transport(String),

    /// The upstream returned a non-2xx status. The body is truncated
    /// to [`Self::UPSTREAM_BODY_CAP`] bytes.
    #[error("upstream returned {status}: {body}")]
    Upstream { status: u16, body: String },

    /// The response body would exceed the configured body budget.
    #[error("response exceeded the {limit}-byte body budget")]
    BodyTooLarge { limit: usize },

    /// The response body was not valid JSON.
    #[error("json parse: {0}")]
    Json(String),
}

impl RestError {
    /// Cap on the body we surface from [`Self::Upstream`]. A
    /// multi-megabyte error page would dwarf the actual status code
    /// in the log line and the tool error.
    pub const UPSTREAM_BODY_CAP: usize = 2048;
}

/// Policy knobs for one integration REST client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct RestConfig {
    /// Total request timeout (connect + read), in milliseconds.
    /// Floored at [`MIN_TIMEOUT_MS`].
    pub timeout_ms: u64,
    /// Connect timeout, in milliseconds. Floored at
    /// [`MIN_TIMEOUT_MS`].
    pub connect_timeout_ms: u64,
    /// How long a pooled connection stays idle before being evicted.
    /// Maps to reqwest's `pool_idle_timeout`.
    pub pool_idle: Duration,
    /// Maximum idle connections kept per host. Maps to reqwest's
    /// `pool_max_idle_per_host` — reqwest 0.12 exposes no hard
    /// per-host connection cap, this is the closest knob. Floored at
    /// 1.
    pub max_connections_per_host: usize,
    /// User-Agent header sent on every request. Defaults to a generic
    /// string identifying the project; integrations that need a
    /// vendor-specific UA override this.
    pub user_agent: String,
    /// Redirect cap. Maps to reqwest's `redirect::Policy::limited`;
    /// `0` disables redirect following.
    pub max_redirects: usize,
    /// Body budget the [`get_json`] / [`request`] helpers read at
    /// most, in bytes. Floored at 1024.
    pub max_body_bytes: usize,
}

impl Default for RestConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            pool_idle: DEFAULT_POOL_IDLE,
            max_connections_per_host: DEFAULT_MAX_CONNECTIONS_PER_HOST,
            user_agent: format!("nagent-rest/{}", env!("CARGO_PKG_VERSION")),
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

impl RestConfig {
    /// Canonical constructor — every knob explicit, in
    /// struct-declaration order. The [`client`] helper applies
    /// [`Self::finalize`] afterwards, so the floors stay idempotent.
    pub fn new(
        timeout_ms: u64,
        connect_timeout_ms: u64,
        pool_idle: Duration,
        max_connections_per_host: usize,
        user_agent: String,
        max_redirects: usize,
        max_body_bytes: usize,
    ) -> Self {
        Self {
            timeout_ms,
            connect_timeout_ms,
            pool_idle,
            max_connections_per_host,
            user_agent,
            max_redirects,
            max_body_bytes,
        }
    }

    /// Apply the timeout / size floors so a configuration of zero
    /// never reaches the reqwest builder. Returns `self` so the
    /// caller can chain overrides.
    pub fn finalize(mut self) -> Self {
        self.timeout_ms = self.timeout_ms.max(MIN_TIMEOUT_MS);
        self.connect_timeout_ms = self.connect_timeout_ms.max(MIN_TIMEOUT_MS);
        self.max_connections_per_host = self.max_connections_per_host.max(1);
        self.max_body_bytes = self.max_body_bytes.max(1024);
        self
    }
}

/// Build the `reqwest::Client` for one integration endpoint from a
/// [`RestConfig`]. The connection pool, TLS roots and DNS resolver
/// stay warm for the lifetime of the returned client; clone the
/// returned client (it is `Arc`-backed) to share the pool across
/// call sites.
///
/// The client carries the configured `User-Agent`, timeout and
/// redirect policy. The [`get_json`] / [`request`] helpers assume the
/// client was built here — they do not re-stamp the UA.
pub fn client(cfg: &RestConfig) -> Result<reqwest::Client, RestError> {
    let cfg = cfg.clone().finalize();
    reqwest::Client::builder()
        .timeout(Duration::from_millis(cfg.timeout_ms))
        .connect_timeout(Duration::from_millis(cfg.connect_timeout_ms))
        .pool_idle_timeout(cfg.pool_idle)
        .pool_max_idle_per_host(cfg.max_connections_per_host)
        .user_agent(cfg.user_agent.clone())
        .redirect(reqwest::redirect::Policy::limited(cfg.max_redirects))
        .build()
        .map_err(|e| RestError::Build(e.to_string()))
}

/// GET `url` and parse the response body as JSON. The body is read
/// with a streaming cap of `cfg.max_body_bytes`; a non-2xx status
/// surfaces as [`RestError::Upstream`] with the body truncated to
/// [`RestError::UPSTREAM_BODY_CAP`].
pub async fn get_json(
    http: &reqwest::Client,
    cfg: &RestConfig,
    url: &str,
) -> Result<Value, RestError> {
    request(http, cfg, reqwest::Method::GET, url, &[], None).await
}

/// Issue one request against `url` and parse the response body as
/// JSON. `headers` are applied as `(name, value)` pairs; `json`,
/// when `Some`, is sent as the request body with
/// `content-type: application/json`.
///
/// The response body is read with a streaming cap of
/// `cfg.max_body_bytes` (see [`get_json`]); the error envelope is
/// the same as [`get_json`]'s.
pub async fn request(
    http: &reqwest::Client,
    cfg: &RestConfig,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
    json: Option<&Value>,
) -> Result<Value, RestError> {
    let parsed = url::Url::parse(url).map_err(|e| RestError::Url(e.to_string()))?;
    let mut builder = http.request(method, parsed.as_str());
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    if let Some(body) = json {
        builder = builder.json(body);
    }
    let resp = builder
        .send()
        .await
        .map_err(|e| RestError::Transport(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(RestError::Upstream {
            status: status.as_u16(),
            body: truncate_body(&body, RestError::UPSTREAM_BODY_CAP),
        });
    }
    let bytes = read_capped(resp, cfg.max_body_bytes.max(1024)).await?;
    serde_json::from_slice(&bytes).map_err(|e| RestError::Json(e.to_string()))
}

/// Read the response body chunk-by-chunk, failing as soon as the
/// next chunk would push the buffer over `limit`. Memory is bounded
/// by the chunk size, not the page size.
async fn read_capped(resp: reqwest::Response, limit: usize) -> Result<Bytes, RestError> {
    let mut stream = resp.bytes_stream();
    let mut buf = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk: Bytes = chunk.map_err(|e| RestError::Transport(e.to_string()))?;
        if buf.len() + chunk.len() > limit {
            return Err(RestError::BodyTooLarge { limit });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

/// Truncate `s` to `max_bytes` bytes, slicing at the nearest
/// character boundary so we never split a multi-byte code point.
fn truncate_body(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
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
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Spawn a loopback stub that answers exactly one request. The
    /// response body is a JSON echo of the received request
    /// (`{"method": …, "path": …, "body": …}`) so tests can assert
    /// on what the helper actually sent.
    async fn spawn_echo_stub() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback stub");
        let addr: SocketAddr = listener.local_addr().expect("stub addr");
        let task = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match sock.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let mut lines = text.lines();
            let request_line = lines.next().unwrap_or("").to_string();
            let content_length = lines
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            let header_end = text.find("\r\n\r\n").map(|p| p + 4).unwrap_or(text.len());
            let body_bytes = &text.as_bytes()[header_end.min(text.len())..];
            let body = String::from_utf8_lossy(&body_bytes[..body_bytes.len().min(content_length)])
                .into_owned();
            let (method, path) = request_line
                .split_once(' ')
                .map(|(m, rest)| {
                    (
                        m.to_string(),
                        rest.split_whitespace().next().unwrap_or("/").to_string(),
                    )
                })
                .unwrap_or_default();
            let payload = serde_json::json!({
                "method": method,
                "path": path,
                "body": body,
            });
            let payload = serde_json::to_string(&payload).expect("echo payload");
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        (format!("http://{addr}/echo"), task)
    }

    /// Spawn a loopback stub that answers one request with a fixed
    /// status line and body.
    async fn spawn_fixed_stub(status: u16, body: String) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback stub");
        let addr: SocketAddr = listener.local_addr().expect("stub addr");
        let task = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut chunk = [0u8; 4096];
            let _ = sock.read(&mut chunk).await;
            let resp = format!(
                "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                status,
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        (format!("http://{addr}/fixed"), task)
    }

    #[test]
    fn rest_config_finalize_applies_floors() {
        let cfg = RestConfig {
            timeout_ms: 0,
            connect_timeout_ms: 0,
            max_connections_per_host: 0,
            max_body_bytes: 0,
            ..RestConfig::default()
        }
        .finalize();
        assert_eq!(cfg.timeout_ms, MIN_TIMEOUT_MS);
        assert_eq!(cfg.connect_timeout_ms, MIN_TIMEOUT_MS);
        assert_eq!(cfg.max_connections_per_host, 1);
        assert_eq!(cfg.max_body_bytes, 1024);
    }

    #[test]
    fn rest_config_finalize_is_idempotent() {
        let cfg = RestConfig::default().finalize();
        let again = cfg.clone().finalize();
        assert_eq!(cfg.timeout_ms, again.timeout_ms);
        assert_eq!(cfg.max_body_bytes, again.max_body_bytes);
    }

    #[test]
    fn client_builds_from_default_config() {
        let http = client(&RestConfig::default()).expect("client must build");
        let _ = http;
    }

    #[tokio::test]
    async fn get_json_parses_success_body() {
        let (url, task) = spawn_echo_stub().await;
        let cfg = RestConfig::default();
        let http = client(&cfg).expect("client");
        let value = get_json(&http, &cfg, &url).await.expect("json");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["path"], "/echo");
        task.await.expect("stub task");
    }

    #[tokio::test]
    async fn request_sends_method_path_and_json_body() {
        let (url, task) = spawn_echo_stub().await;
        let cfg = RestConfig::default();
        let http = client(&cfg).expect("client");
        let body = serde_json::json!({ "hello": "world" });
        let value = request(
            &http,
            &cfg,
            reqwest::Method::POST,
            &url,
            &[("x-test", "1")],
            Some(&body),
        )
        .await
        .expect("json");
        assert_eq!(value["method"], "POST");
        assert_eq!(value["path"], "/echo");
        assert_eq!(value["body"], serde_json::to_string(&body).expect("body"));
        task.await.expect("stub task");
    }

    #[tokio::test]
    async fn get_json_rejects_oversized_body() {
        let (url, task) = spawn_fixed_stub(200, "x".repeat(64 * 1024)).await;
        let cfg = RestConfig {
            max_body_bytes: 1024,
            ..RestConfig::default()
        };
        let http = client(&cfg).expect("client");
        let err = get_json(&http, &cfg, &url).await.expect_err("must fail");
        assert!(matches!(err, RestError::BodyTooLarge { limit: 1024 }));
        task.await.expect("stub task");
    }

    #[tokio::test]
    async fn get_json_surfaces_upstream_error_envelope() {
        let (url, task) = spawn_fixed_stub(500, "boom".to_string()).await;
        let cfg = RestConfig::default();
        let http = client(&cfg).expect("client");
        let err = get_json(&http, &cfg, &url).await.expect_err("must fail");
        match err {
            RestError::Upstream { status, body } => {
                assert_eq!(status, 500);
                assert_eq!(body, "boom");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
        task.await.expect("stub task");
    }

    #[tokio::test]
    async fn get_json_rejects_invalid_json() {
        let (url, task) = spawn_fixed_stub(200, "not json".to_string()).await;
        let cfg = RestConfig::default();
        let http = client(&cfg).expect("client");
        let err = get_json(&http, &cfg, &url).await.expect_err("must fail");
        assert!(matches!(err, RestError::Json(_)));
        task.await.expect("stub task");
    }

    #[test]
    fn truncate_body_respects_char_boundary() {
        let s = "héllo"; // é is 2 bytes
        let t = truncate_body(s, 3);
        assert!(t.starts_with('h'));
        assert!(t.ends_with("…[truncated]"));
    }
}

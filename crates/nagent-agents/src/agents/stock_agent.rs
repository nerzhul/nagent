//! `get_stock_quote` agent: latest quote for a stock ticker or a
//! major index via Twelve Data.
//!
//! Consolidated plan §3.2 P2-3 replaces the Stooq backend: Stooq is
//! Cloudflare-gated from datacenter IPs and has no index support.
//! Twelve Data's `/quote` endpoint (free tier: 800 req/day,
//! 8 req/min) covers equities **and** the 11 major indices, and works
//! from datacenter IPs with an operator API key
//! (`STOCK_API_KEY` / `[agents.stock].api_key`). Without a key the
//! agent refuses to register at boot (the descriptor's build closure
//! returns `Err`; `AgentRegistry::from_config` logs the skip).
//!
//! ## Public JSON contract (unchanged from the Stooq backend)
//!
//! ```text
//! {ok, data:{ticker,exchange,price,open,high,low,close_prev,volume,
//!           as_of,as_of_time}, source, tried, fetched_at}
//! ```
//!
//! ## Ticker resolution pipeline
//!
//! 1. **Company-name shortcut** — a static table maps common company
//!    names to their tickers. Twelve Data's convention differs from
//!    Stooq's for US listings (bare `AAPL`, no auto-appended `.US`);
//!    the table is shared shape-wise and the `.US` suffix is stripped
//!    on lookup.
//! 2. **Index alias normalisation** — "CAC 40" / "cac40" → `^FCHI`,
//!    "S&P 500" → `^GSPC`, … (11 indices, [`KNOWN_INDICES`]).
//! 3. **Pass-through** — bare tickers (`AAPL`) and exchange-suffixed
//!    international tickers (`ATO.PA`) go through unchanged; Twelve
//!    Data resolves a bare ticker to its primary listing.
//!
//! ## Index fallbacks
//!
//! When the canonical index symbol returns no data,
//! [`INDEX_FALLBACKS`] alternate spellings are retried in order
//! (`^FCHI` → `CAC 40` → `CAC40`).
//!
//! ## Caching + rate limiting
//!
//! Responses cache for 60 s keyed on the normalised symbol (bounded
//! 256-entry FIFO); a client-side token bucket
//! (`requests_per_minute`, default 8 — the free tier's budget) turns
//! bursts into `AgentError::RateLimited` with a Retry-After hint
//! *before* they burn upstream quota. Upstream 429s map to the same
//! variant, echoing the server's `Retry-After` when present.
//!
//! ## Error mapping
//!
//! - Symbol not found (HTTP 400 with a symbol-shaped message, or a
//!   `status: "error"` body) → no-data; the fallback chain advances.
//!   When every symbol misses → `AgentFailed` listing what was tried.
//! - 401/403 → `Upstream` (bad operator key).
//! - 429 → `RateLimited` (+ upstream `Retry-After` when present).
//! - Other non-2xx / transport / non-JSON body → `Upstream` /
//!   `AgentFailed`.
//!
//! ## Legacy Stooq backend
//!
//! Preserved verbatim behind `stock-agent-stooq`
//! (`stock_agent_stooq.rs`); registration prefers Twelve Data when
//! both features are on (the two never share the agent id).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::agents::{Agent, AgentError, UserContext};
use crate::config::StockAgentConfig;
use crate::egress::{EgressClient, EgressConfig};

/// Hard cap on the response body. A `/quote` JSON is at most a few
/// KiB; 16 KiB leaves room for the `fifty_two_week` object and an
/// error payload while still bounding memory.
const MAX_UPSTREAM_BYTES: usize = 16 * 1024;

/// Floor for the per-request timeout clamp (same knob the weather
/// agent uses).
const HTTP_TIMEOUT_MS: u64 = 8_000;

/// Cache TTL: a quote is "live" data, but a chat conversation rarely
/// re-asks the same ticker within a minute — 60 s collapses the
/// duplicate asks without going stale for the user.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Bounded FIFO cache size. 256 distinct tickers is far beyond a
/// chat session's working set; the bound keeps memory flat.
const CACHE_MAX_ENTRIES: usize = 256;

/// The 11 major indices the agent covers (consolidated plan §3.2):
/// user-facing alias (lowercase, whitespace-collapsed) → canonical
/// Twelve Data symbol. Kept as a flat table so adding an index is a
/// one-line change.
const KNOWN_INDICES: &[(&str, &str)] = &[
    ("cac 40", "^FCHI"),
    ("cac40", "^FCHI"),
    ("cac", "^FCHI"),
    ("sp 500", "^GSPC"),
    ("sp500", "^GSPC"),
    ("s&p 500", "^GSPC"),
    ("spx", "^GSPC"),
    ("dax", "^GDAXI"),
    ("nasdaq", "^IXIC"),
    ("dow jones", "^DJI"),
    ("dji", "^DJI"),
    ("ftse 100", "^FTSE"),
    ("ftse", "^FTSE"),
    ("uk 100", "^FTSE"),
    ("nikkei 225", "^N225"),
    ("nikkei", "^N225"),
    ("stoxx 50", "^STOXX50E"),
    ("euro stoxx 50", "^STOXX50E"),
    ("sx5e", "^STOXX50E"),
    ("swiss market index", "^SSMI"),
    ("swiss market", "^SSMI"),
    ("smi", "^SSMI"),
    ("ibex 35", "^IBEX"),
    ("ibex", "^IBEX"),
    ("hang seng", "^HSI"),
];

/// Alternate spellings retried when the canonical index symbol
/// returns no data — some Twelve Data catalogue entries answer on the
/// plain name where the caret symbol misses (and vice versa). Data
/// layer: adjust without touching the fetch logic.
const INDEX_FALLBACKS: &[(&str, &[&str])] = &[
    ("^FCHI", &["CAC 40", "CAC40"]),
    ("^GSPC", &["SP 500", "SPX"]),
    ("^GDAXI", &["DAX"]),
    ("^IXIC", &["NASDAQ"]),
    ("^DJI", &["DOW JONES"]),
    ("^FTSE", &["FTSE 100", "UK100"]),
    ("^N225", &["NIKKEI 225"]),
    ("^STOXX50E", &["STOXX 50", "SX5E"]),
    ("^SSMI", &["SWISS MARKET"]),
    ("^IBEX", &["IBEX 35"]),
    ("^HSI", &["HANG SENG"]),
];

/// Static company-name → ticker shortcut (mirrors the legacy Stooq
/// table; `.US`-suffixed entries are stripped on lookup because
/// Twelve Data resolves US listings on the bare ticker). Matching is
/// case-insensitive and whitespace-insensitive.
const KNOWN_COMPANIES: &[(&str, &str)] = &[
    ("atos", "ATO.PA"),
    ("atos origin", "ATO.PA"),
    ("lvmh", "MC.PA"),
    ("lvmh moet hennessy", "MC.PA"),
    ("moet hennessy", "MC.PA"),
    ("airbus", "AIR.PA"),
    ("airbus group", "AIR.PA"),
    ("bnp", "BNP.PA"),
    ("bnp paribas", "BNP.PA"),
    ("sanofi", "SAN.PA"),
    ("orange", "ORA.PA"),
    ("capgemini", "CAP.PA"),
    ("societe generale", "GLE.PA"),
    ("société générale", "GLE.PA"),
    ("sg", "GLE.PA"),
    ("axa", "CS.PA"),
    ("total", "TTE.PA"),
    ("totalenergies", "TTE.PA"),
    ("renault", "RNO.PA"),
    ("stellantis", "STLA.PA"),
    ("thales", "HO.PA"),
    ("schneider", "SU.PA"),
    ("schneider electric", "SU.PA"),
    ("engie", "ENGI.PA"),
    ("vivendi", "VIE.PA"),
    ("danone", "BN.PA"),
    ("l'oreal", "OR.PA"),
    ("loreal", "OR.PA"),
    ("l'oréal", "OR.PA"),
    ("oreal", "OR.PA"),
    ("publicis", "PUB.PA"),
    ("pernod ricard", "RI.PA"),
    ("pernod-ricard", "RI.PA"),
    ("pernod", "RI.PA"),
    ("carrefour", "CA.PA"),
    ("credit agricole", "ACA.PA"),
    ("bouygues", "EN.PA"),
    ("michelin", "ML.PA"),
    ("kering", "KER.PA"),
    ("hermes", "RMS.PA"),
    ("hermès", "RMS.PA"),
    ("dassault systemes", "DSY.PA"),
    ("dassault systémes", "DSY.PA"),
    ("dassault", "AM.PA"),
    ("saint gobain", "SGO.PA"),
    ("saint-gobain", "SGO.PA"),
    ("veolia", "VIE.PA"),
    ("alstom", "ALO.PA"),
    ("edenred", "EDEN.PA"),
    ("siemens", "SIE.DE"),
    ("sap", "SAP.DE"),
    ("allianz", "ALV.DE"),
    ("volkswagen", "VOW3.DE"),
    ("vw", "VOW3.DE"),
    ("bmw", "BMW.DE"),
    ("basf", "BAS.DE"),
    ("shell", "SHEL.L"),
    ("bp", "BP.L"),
    ("astrazeneca", "AZN.L"),
    ("astra zeneca", "AZN.L"),
    ("unilever", "ULVR.L"),
    ("hsbc", "HSBA.L"),
    ("eni", "ENI.MI"),
    ("enel", "ENEL.MI"),
    ("intesa sanpaolo", "ISP.MI"),
    ("apple", "AAPL.US"),
    ("microsoft", "MSFT.US"),
    ("nvidia", "NVDA.US"),
    ("amazon", "AMZN.US"),
    ("google", "GOOGL.US"),
    ("alphabet", "GOOGL.US"),
    ("meta", "META.US"),
    ("tesla", "TSLA.US"),
    ("netflix", "NFLX.US"),
    ("ibm", "IBM.US"),
];

/// Per-agent runtime state: the 60 s response cache + the local
/// token bucket. Both live behind one `tokio::sync::Mutex` — the
/// critical sections are a few hundred nanoseconds and never await
/// across the lock.
#[derive(Debug)]
struct AgentState {
    /// FIFO of `(symbol, fetched_at, full payload JSON)`.
    cache: VecDeque<(String, tokio::time::Instant, String)>,
    /// Tokens currently in the bucket (fractional — refill is
    /// continuous, not per-tick).
    tokens: f64,
    /// Last refill moment.
    last_refill: tokio::time::Instant,
    /// Budget: tokens per minute (also the bucket capacity).
    rpm: u32,
}

impl AgentState {
    fn new(rpm: u32) -> Self {
        let rpm = rpm.max(1);
        Self {
            cache: VecDeque::new(),
            tokens: rpm as f64,
            last_refill: tokio::time::Instant::now(),
            rpm,
        }
    }

    /// Continuous top-up: `rpm / 60` tokens per second, capped at the
    /// bucket capacity.
    fn refill(&mut self) {
        let now = tokio::time::Instant::now();
        let elapsed = now.saturating_duration_since(self.last_refill);
        let per_sec = self.rpm as f64 / 60.0;
        self.tokens = (self.tokens + elapsed.as_secs_f64() * per_sec).min(self.rpm as f64);
        self.last_refill = now;
    }

    /// Take one token, or fail with the Retry-After hint. The local
    /// budget is checked BEFORE the request so a burst never burns
    /// upstream quota.
    fn try_acquire(&mut self) -> Result<(), AgentError> {
        self.refill();
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let per_sec = self.rpm as f64 / 60.0;
            let wait = ((1.0 - self.tokens) / per_sec).ceil().max(1.0) as u64;
            Err(AgentError::RateLimited {
                hint: format!(
                    "local budget of {} req/min exhausted; retry after {wait}s",
                    self.rpm
                ),
            })
        }
    }

    /// Cache hit within the TTL, or `None` (an expired entry is
    /// evicted on sight).
    fn cache_get(&mut self, key: &str) -> Option<String> {
        let pos = self.cache.iter().position(|(k, _, _)| k == key)?;
        let (_, at, value) = &self.cache[pos];
        if at.elapsed() > CACHE_TTL {
            self.cache.remove(pos);
            None
        } else {
            Some(value.clone())
        }
    }

    /// Insert (replacing any prior entry for the key) and evict the
    /// oldest entries beyond the bound.
    fn cache_put(&mut self, key: String, value: String) {
        if let Some(pos) = self.cache.iter().position(|(k, _, _)| *k == key) {
            self.cache.remove(pos);
        }
        self.cache
            .push_back((key, tokio::time::Instant::now(), value));
        while self.cache.len() > CACHE_MAX_ENTRIES {
            self.cache.pop_front();
        }
    }
}

#[derive(Clone)]
pub struct StockAgent {
    /// Plan R5: shared hardened HTTP client.
    egress: EgressClient,
    /// Resolved `[agents.stock]` knobs (key, base URL, timeout, budget).
    cfg: StockAgentConfig,
    /// Cache + rate-limit state, shared across clones (the registry
    /// holds one agent per process).
    state: Arc<Mutex<AgentState>>,
}

impl std::fmt::Debug for StockAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StockAgent")
            .field("egress", &"<EgressClient>")
            .field("base_url", &self.cfg.base_url)
            .finish()
    }
}

impl Default for StockAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl StockAgent {
    /// Build the agent with its own connection pool. The default
    /// config carries an empty API key — fine for construction, the
    /// registration guard is what refuses a keyless boot.
    pub fn new() -> Self {
        Self::from_config(StockAgentConfig::default())
    }

    pub fn from_config(cfg: StockAgentConfig) -> Self {
        let egress = EgressClient::new(egress_config_for(&cfg));
        Self::assemble(egress, cfg)
    }

    /// Build the agent on top of a shared `reqwest::Client` so
    /// multiple agents of the same policy class drain the same pool.
    pub fn with_shared_pool(http: reqwest::Client, cfg: StockAgentConfig) -> Self {
        let egress = EgressClient::from_shared_client(http, egress_config_for(&cfg));
        Self::assemble(egress, cfg)
    }

    fn assemble(egress: EgressClient, cfg: StockAgentConfig) -> Self {
        let state = Arc::new(Mutex::new(AgentState::new(cfg.requests_per_minute)));
        Self { egress, cfg, state }
    }
}

pub(crate) fn egress_config_for(cfg: &StockAgentConfig) -> EgressConfig {
    // Pin to the configured host — the `base_url` knob (loopback stub
    // tests, self-hosted proxies) moves the pin with it; the
    // allow-list keeps the SSRF pre-flight active while restricting
    // traffic to that host.
    super::egress_util::pinned_egress_config(
        &crate::egress::host_of_url(&cfg.base_url),
        cfg.timeout_ms,
        HTTP_TIMEOUT_MS,
        MAX_UPSTREAM_BYTES,
        format!(
            "nagent-stock-agent/{} (+https://github.com/nagent/nagent)",
            env!("CARGO_PKG_VERSION")
        ),
    )
}

crate::agents::agent_descriptor!(
    StockAgent,
    "get_stock_quote",
    "stock-agent",
    |cfgs, pool| {
        // Startup guard (consolidated plan §3.2 P2-3): the feature is
        // compiled in but no operator key is configured → refuse to
        // register. `AgentRegistry::from_config` logs the skip, so
        // `get_stock_quote` is absent from the registry instead of
        // failing every invoke with an auth error.
        if cfgs.stock.api_key.trim().is_empty() {
            return Err(
                "[agents.stock] is compiled in (stock-agent) but no api_key is \
                     configured — set STOCK_API_KEY or [agents.stock].api_key; \
                     get_stock_quote stays unregistered"
                    .into(),
            );
        }
        Ok(Box::new(StockAgent::with_shared_pool(
            pool.public(),
            cfgs.stock.clone(),
        )))
    }
);

#[async_trait]
impl Agent for StockAgent {
    fn name(&self) -> &str {
        "get_stock_quote"
    }

    fn description(&self) -> &str {
        "Cours actuel d'un ticker boursier ou d'un indice majeur via Twelve Data. \
         Accepte un ticker (AAPL, NVDA, ATO.PA, MC.PA), un nom de société courant \
         (Atos, LVMH, Sanofi, Airbus, Apple, Microsoft, …) ou un indice \
         (CAC 40, S&P 500, DAX, NASDAQ, DOW JONES, FTSE 100, NIKKEI 225, \
         STOXX 50, IBEX 35, HANG SENG, Swiss Market). \
         Réponses mises en cache 60 s ; quota local 8 req/min. \
         Use for 'cours de Atos', 'LVMH cours', 'AAPL stock price', 'CAC 40', \
         'prix action BNP', 'cours du S&P 500'. \
         Pass `ticker` (required)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "ticker": {
                    "type": "string",
                    "pattern": "^[A-Za-z0-9 .'\\-^&]{1,40}$",
                    "description": "Ticker symbol (e.g. 'AAPL', 'ATO.PA', 'MC.PA'), a common company name (e.g. 'Atos', 'LVMH', 'Apple'), or a major index (e.g. 'CAC 40', 'S&P 500', '^FCHI', '^GSPC'). When a name resolves via the built-in tables, the agent uses the correct symbol on the first try."
                }
            },
            "required": ["ticker"],
            "additionalProperties": false,
        })
    }

    async fn invoke(&self, _ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_args(&args)?;

        let resolved = if let Some(known) = resolve_known_company(&req.ticker) {
            known.to_string()
        } else {
            normalise_ticker(&req.ticker)
        };

        // 60 s response cache keyed on the normalised symbol — the
        // duplicate asks of a busy chat conversation never leave the
        // process.
        if let Some(hit) = self.state.lock().await.cache_get(&resolved) {
            return Ok(hit);
        }
        // Local token bucket first: a burst fails here instead of
        // burning upstream quota.
        self.state.lock().await.try_acquire()?;

        let tried = tried_symbols(&resolved);
        let payload = fetch_with_fallback(&self.egress, &self.cfg, &tried).await?;

        let out = serde_json::to_string(&json!({
            "ok": true,
            "data": payload,
            "source": "twelvedata",
            "tried": tried,
            "fetched_at": chrono::Utc::now().to_rfc3339(),
        }))
        .expect("json encode");
        self.state.lock().await.cache_put(resolved, out.clone());
        Ok(out)
    }
}

/// Look the user input up in the static [`KNOWN_COMPANIES`] table.
/// Returns the canonical ticker when a match is found, `None`
/// otherwise. US listings lose their legacy `.US` suffix — Twelve
/// Data resolves them on the bare ticker.
fn resolve_known_company(input: &str) -> Option<&'static str> {
    let normalised = collapse_whitespace(input.trim());
    if normalised.is_empty() {
        return None;
    }
    for (name, ticker) in KNOWN_COMPANIES {
        if name.eq_ignore_ascii_case(&normalised) {
            return Some(ticker.strip_suffix(".US").unwrap_or(ticker));
        }
    }
    None
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !in_ws && !out.is_empty() {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out.trim_end().to_string()
}

/// Index alias lookup ("cac 40" → `^FCHI`). Case-insensitive against
/// the lowercase alias table.
fn resolve_index_alias(upper: &str) -> Option<&'static str> {
    KNOWN_INDICES
        .iter()
        .find(|(alias, _)| (*alias).eq_ignore_ascii_case(upper))
        .map(|(_, sym)| *sym)
}

/// Uppercase + normalise: caret-prefixed index symbols pass through;
/// index aliases resolve to their canonical symbol; bare US tickers
/// and exchange-suffixed international tickers pass through unchanged
/// (Twelve Data resolves a bare ticker to its primary listing — no
/// `.US` is appended, unlike the legacy Stooq backend).
fn normalise_ticker(raw: &str) -> String {
    let collapsed = collapse_whitespace(raw.trim());
    let upper = collapsed.to_ascii_uppercase();
    if upper.starts_with('^') {
        return upper;
    }
    if let Some(sym) = resolve_index_alias(&upper) {
        return (*sym).to_string();
    }
    upper
}

/// Alternate spellings retried when the canonical symbol misses.
fn index_fallbacks(symbol: &str) -> Option<&'static [&'static str]> {
    INDEX_FALLBACKS
        .iter()
        .find(|(s, _)| *s == symbol)
        .map(|(_, f)| *f)
}

/// The symbols the agent will (or did) try, in order: the resolved
/// symbol first, then the index fallbacks when it is a known index.
/// Equities are a single attempt — Twelve Data resolves bare tickers
/// to their primary listing and suffixes pin the exchange, so the
/// legacy multi-exchange chain does not apply.
fn tried_symbols(resolved: &str) -> Vec<String> {
    let mut tried = vec![resolved.to_string()];
    if let Some(fallbacks) = index_fallbacks(resolved) {
        for fb in fallbacks {
            let fb = (*fb).to_string();
            if !tried.contains(&fb) {
                tried.push(fb);
            }
        }
    }
    tried
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Fetch every symbol in order, advancing on no-data. Returns the
/// structured payload of the first hit; a hard failure (auth, rate
/// limit, transport) surfaces immediately — retrying other symbols
/// would only burn quota.
async fn fetch_with_fallback(
    egress: &EgressClient,
    cfg: &StockAgentConfig,
    tried: &[String],
) -> Result<Value, AgentError> {
    let mut last_err: Option<AgentError> = None;
    for symbol in tried {
        match fetch_twelvedata(egress, cfg, symbol).await {
            Ok(Some(body)) => match parse_twelvedata_quote(&body, symbol) {
                Ok(payload) => return Ok(payload),
                Err(e) => last_err = Some(e),
            },
            // Upstream signalled "no data for this symbol" — advance.
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    if let Some(e) = last_err {
        return Err(e);
    }
    Err(AgentError::AgentFailed(format!(
        "no data for ticker (Twelve Data returned no data for any of: {}. \
         Try an explicit ticker like `AAPL` or `ATO.PA`, or an index name \
         like `CAC 40`, `S&P 500`.)",
        tried.join(", ")
    )))
}

/// Fetch one symbol. `Ok(Some(body))` = HTTP 2xx with a JSON body
/// (the caller's parser decides quote vs malformed); `Ok(None)` =
/// upstream signalled "no data for this symbol" (HTTP 400 with a
/// symbol-shaped message, or a `status: "error"` body); `Err` = hard
/// failure (transport, 401/403 auth, 429 rate limit, unexpected
/// status).
async fn fetch_twelvedata(
    egress: &EgressClient,
    cfg: &StockAgentConfig,
    symbol: &str,
) -> Result<Option<Value>, AgentError> {
    let base = cfg.base_url.trim_end_matches('/');
    let url = format!(
        "{base}/quote?symbol={}&apikey={}",
        url_encode(symbol),
        url_encode(cfg.api_key.trim()),
    );
    let resp = egress
        .inner()
        .get(&url)
        .header(
            reqwest::header::USER_AGENT,
            egress.config().user_agent.clone(),
        )
        .send()
        .await
        .map_err(|e| AgentError::AgentFailed(format!("upstream connect/read failed: {e}")))?;
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(AgentError::RateLimited {
            hint: match retry_after {
                Some(secs) => format!("upstream 429; Retry-After: {secs}s"),
                None => "upstream 429 (Twelve Data quota); retry later".to_string(),
            },
        });
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        // Twelve Data signals an unknown symbol with HTTP 400 and a
        // symbol-shaped message — that is a recoverable no-data, not
        // a hard failure: the fallback chain advances. Auth failures
        // (401/403) and everything else surface with the status.
        if status.as_u16() == 400 && body.to_ascii_lowercase().contains("symbol") {
            return Ok(None);
        }
        return Err(AgentError::Upstream {
            status: status.as_u16(),
            body: truncate(&body, 2048),
        });
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| AgentError::AgentFailed(format!("read body: {e}")))?;
    if bytes.len() > MAX_UPSTREAM_BYTES {
        return Err(AgentError::AgentFailed(format!(
            "upstream body too large: {} bytes (cap {MAX_UPSTREAM_BYTES})",
            bytes.len()
        )));
    }
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|e| AgentError::AgentFailed(format!("upstream returned non-JSON body: {e}")))?;
    // A 2xx body can still carry `status: "error"` — treat it as
    // no-data so the fallback chain advances.
    if body.get("status").and_then(Value::as_str) == Some("error") {
        return Ok(None);
    }
    Ok(Some(body))
}

/// Map a Twelve Data `/quote` success body onto the agent's public
/// JSON contract (unchanged from the Stooq backend):
/// `{ticker,exchange,price,open,high,low,close_prev,volume,as_of,as_of_time}`.
///
/// Twelve Data returns prices as strings; `price` is present on live
/// quotes while `close` is the documented field — either satisfies
/// the contract. A body without a price is a no-data signal (the
/// endpoint answered, but there is no quote to show).
fn parse_twelvedata_quote(body: &Value, requested: &str) -> Result<Value, AgentError> {
    let price_raw = body
        .get("price")
        .or_else(|| body.get("close"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            other => other.as_f64().map(|n| n.to_string()),
        });
    let Some(price_str) = price_raw else {
        return Err(AgentError::AgentFailed(format!(
            "no data for ticker `{requested}` (Twelve Data answered without a price)"
        )));
    };
    let price = parse_f64(&price_str);
    if price.is_none() {
        return Err(AgentError::AgentFailed(format!(
            "no data for ticker `{requested}` (unparseable price `{price_str}`)"
        )));
    }

    // `datetime` carries "YYYY-MM-DD" or "YYYY-MM-DD HH:MM:SS"; when
    // absent the unix `timestamp` (bar open, UTC) is the fallback.
    let datetime = body.get("datetime").and_then(Value::as_str).unwrap_or("");
    let (as_of, as_of_time) = split_datetime(datetime).unwrap_or_else(|| {
        body.get("timestamp")
            .and_then(Value::as_i64)
            .and_then(|ts| {
                chrono::DateTime::from_timestamp(ts, 0).map(|dt| {
                    (
                        dt.format("%Y-%m-%d").to_string(),
                        dt.format("%H:%M:%S").to_string(),
                    )
                })
            })
            .unwrap_or_default()
    });

    Ok(json!({
        "ticker": body.get("symbol").and_then(Value::as_str).unwrap_or(requested),
        "exchange": body.get("exchange").and_then(Value::as_str).unwrap_or(""),
        "price": price,
        "open": body.get("open").and_then(Value::as_str).and_then(parse_f64_str),
        "high": body.get("high").and_then(Value::as_str).and_then(parse_f64_str),
        "low": body.get("low").and_then(Value::as_str).and_then(parse_f64_str),
        "close_prev": body.get("previous_close").and_then(Value::as_str).and_then(parse_f64_str),
        "volume": body.get("volume").and_then(|v| match v {
            Value::String(s) => s.parse::<i64>().ok(),
            other => other.as_i64(),
        }),
        "as_of": as_of,
        "as_of_time": as_of_time,
    }))
}

/// Split a Twelve Data `datetime` ("YYYY-MM-DD" or
/// "YYYY-MM-DD HH:MM:SS", space or `T` separated) into the contract's
/// `as_of` / `as_of_time` pair.
fn split_datetime(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (date, time) = match s.split_once([' ', 'T']) {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    Some((date.to_string(), time.unwrap_or("").to_string()))
}

fn parse_f64(s: &str) -> Option<Value> {
    parse_f64_str(s).map(|v| json!(v))
}

fn parse_f64_str(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() || s == "-" {
        return None;
    }
    s.parse::<f64>().ok().map(round4)
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s.to_string();
    }
    let mut end = max_chars;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[derive(Debug)]
struct ParsedArgs {
    ticker: String,
}

fn parse_args(args: &Value) -> Result<ParsedArgs, AgentError> {
    let obj = args
        .as_object()
        .ok_or_else(|| AgentError::InvalidArguments("arguments must be a JSON object".into()))?;
    let ticker = obj
        .get("ticker")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`ticker` (string) is required".into()))?
        .trim()
        .to_string();
    if ticker.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`ticker` must not be empty".into(),
        ));
    }
    // The schema pattern is wider than the runtime check so the
    // table-driven company-name lookup can fire on inputs like
    // "BNP Paribas". The runtime gate is the actual contract. `^`
    // covers canonical index symbols, `&` the "S&P 500" spelling.
    if ticker.len() > 40 {
        return Err(AgentError::InvalidArguments(format!(
            "`ticker` must be at most 40 characters (got {})",
            ticker.len()
        )));
    }
    for ch in ticker.chars() {
        let ok =
            ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '.' | '-' | '\'' | '/' | '^' | '&');
        if !ok {
            return Err(AgentError::InvalidArguments(format!(
                "`ticker` contains an unsupported character `{ch}`; allowed: \
                 letters, digits, space, `.`, `-`, `'`, `/`, `^`, `&`"
            )));
        }
    }
    Ok(ParsedArgs { ticker })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::UserContext;
    use serde_json::json;
    use std::io::{Read, Write};

    /// Build a fresh `UserContext` for tests that ignore credentials.
    fn test_ctx() -> UserContext {
        UserContext::for_tests(
            uuid::Uuid::new_v4(),
            std::sync::Arc::new(crate::ServiceRegistry::empty()),
        )
    }

    /// Minimal loopback HTTP stub: serves canned responses keyed by
    /// the percent-decoded `symbol=` query parameter. The handler
    /// returns `(status, extra headers, body)`. Runs on a plain
    /// thread — the egress client speaks real HTTP to it.
    fn spawn_stub(
        handler: impl Fn(&str) -> (u16, Vec<(String, String)>, String) + Send + 'static,
    ) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let raw_symbol = req
                    .split("symbol=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .unwrap_or("");
                let symbol = percent_decode(raw_symbol);
                let (status, headers, body) = handler(&symbol);
                let reason = if status == 200 { "OK" } else { "Error" };
                let mut resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in &headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                resp.push_str(&body);
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        port
    }

    fn percent_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).to_string()
    }

    /// A `/quote` success body shaped exactly like the documented
    /// Twelve Data response (prices as strings, unix timestamp).
    fn quote_body(symbol: &str) -> Value {
        json!({
            "symbol": symbol,
            "name": "Test Corp",
            "exchange": "NASDAQ",
            "mic_code": "XNAS",
            "currency": "USD",
            "datetime": "2021-09-16 15:59:00",
            "timestamp": 1631772000i64,
            "open": "148.44000",
            "high": "148.96840",
            "low": "147.22099",
            "close": "148.85001",
            "price": "148.85001",
            "volume": "67903927",
            "previous_close": "149.09000",
            "change": "-0.23999",
            "percent_change": "-0.16097",
            "is_market_open": false
        })
    }

    fn agent_on(port: u16, rpm: u32) -> StockAgent {
        StockAgent::from_config(StockAgentConfig {
            timeout_ms: 2_000,
            api_key: "test-key".to_string(),
            base_url: format!("http://127.0.0.1:{port}"),
            requests_per_minute: rpm,
        })
    }

    // -- schema / identity ------------------------------------------------

    #[test]
    fn name_and_schema_are_stable() {
        let agent = StockAgent::new();
        assert_eq!(agent.name(), "get_stock_quote");
        let schema = agent.parameters_schema();
        assert_eq!(schema["type"], "object");
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("ticker"))
        );
        // The pattern's character class must cover the caret of
        // canonical index symbols and the `&` of "S&P 500" (the
        // functional gate is `parse_args`, tested below).
        let pattern = schema["properties"]["ticker"]["pattern"].as_str().unwrap();
        assert!(pattern.contains('^'), "pattern must allow `^`: {pattern}");
        assert!(pattern.contains('&'), "pattern must allow `&`: {pattern}");
    }

    // -- parse_twelvedata_quote -------------------------------------------

    #[test]
    fn parse_twelvedata_quote_happy_equity() {
        let parsed = parse_twelvedata_quote(&quote_body("AAPL"), "AAPL").expect("parse");
        assert_eq!(parsed["ticker"], "AAPL");
        assert_eq!(parsed["exchange"], "NASDAQ");
        assert_eq!(parsed["price"], 148.85);
        assert_eq!(parsed["open"], 148.44);
        assert_eq!(parsed["high"], 148.9684);
        assert_eq!(parsed["low"], 147.221);
        assert_eq!(parsed["close_prev"], 149.09);
        assert_eq!(parsed["volume"], 67_903_927);
        assert_eq!(parsed["as_of"], "2021-09-16");
        assert_eq!(parsed["as_of_time"], "15:59:00");
    }

    #[test]
    fn parse_twelvedata_quote_happy_index_without_volume() {
        // Indices often answer without a volume field — the contract
        // keeps it null instead of failing.
        let mut body = quote_body("^FCHI");
        body["exchange"] = json!("Euronext Paris");
        body.as_object_mut().unwrap().remove("volume");
        let parsed = parse_twelvedata_quote(&body, "^FCHI").expect("parse");
        assert_eq!(parsed["ticker"], "^FCHI");
        assert_eq!(parsed["exchange"], "Euronext Paris");
        assert!(parsed["volume"].is_null());
        assert_eq!(parsed["price"], 148.85);
    }

    #[test]
    fn parse_twelvedata_quote_missing_price_is_no_data() {
        let mut body = quote_body("ZZZZ");
        body.as_object_mut().unwrap().remove("price");
        body.as_object_mut().unwrap().remove("close");
        let err = parse_twelvedata_quote(&body, "ZZZZ").unwrap_err();
        match err {
            AgentError::AgentFailed(msg) => {
                assert!(msg.contains("no data for ticker"), "{msg}");
                assert!(msg.contains("ZZZZ"), "{msg}");
            }
            other => panic!("expected AgentFailed, got {other:?}"),
        }
    }

    #[test]
    fn parse_twelvedata_quote_date_only_datetime() {
        // Daily bars answer with a date-only `datetime` — `as_of_time`
        // stays empty rather than inventing one.
        let mut body = quote_body("AAPL");
        body["datetime"] = json!("2021-09-16");
        let parsed = parse_twelvedata_quote(&body, "AAPL").expect("parse");
        assert_eq!(parsed["as_of"], "2021-09-16");
        assert_eq!(parsed["as_of_time"], "");
    }

    #[test]
    fn parse_twelvedata_quote_falls_back_to_timestamp() {
        let mut body = quote_body("AAPL");
        body.as_object_mut().unwrap().remove("datetime");
        let parsed = parse_twelvedata_quote(&body, "AAPL").expect("parse");
        // 1631772000 = 2021-09-16T06:00:00Z.
        assert_eq!(parsed["as_of"], "2021-09-16");
        assert_eq!(parsed["as_of_time"], "06:00:00");
    }

    #[test]
    fn split_datetime_handles_space_and_t_separators() {
        assert_eq!(
            split_datetime("2021-09-16 15:59:00"),
            Some(("2021-09-16".into(), "15:59:00".into()))
        );
        assert_eq!(
            split_datetime("2021-09-16T15:59:00"),
            Some(("2021-09-16".into(), "15:59:00".into()))
        );
        assert_eq!(
            split_datetime("2021-09-16"),
            Some(("2021-09-16".into(), "".into()))
        );
        assert_eq!(split_datetime(""), None);
    }

    // -- ticker normalisation ---------------------------------------------

    #[test]
    fn normalise_ticker_generalized_for_indices() {
        // Canonical caret symbols pass through (uppercased).
        assert_eq!(normalise_ticker("^FCHI"), "^FCHI");
        assert_eq!(normalise_ticker("  ^gspc "), "^GSPC");
        // Aliases in either spelling.
        assert_eq!(normalise_ticker("cac 40"), "^FCHI");
        assert_eq!(normalise_ticker("CAC40"), "^FCHI");
        assert_eq!(normalise_ticker("S&P 500"), "^GSPC");
        assert_eq!(normalise_ticker("DAX"), "^GDAXI");
        assert_eq!(normalise_ticker("hang seng"), "^HSI");
        // Equities: bare US tickers stay bare (Twelve Data resolves
        // the primary listing — no `.US` is appended any more).
        assert_eq!(normalise_ticker("AAPL"), "AAPL");
        assert_eq!(normalise_ticker("nvda"), "NVDA");
        // Exchange-suffixed international tickers pass through.
        assert_eq!(normalise_ticker("ATO.PA"), "ATO.PA");
        assert_eq!(normalise_ticker("mc.pa"), "MC.PA");
    }

    #[test]
    fn resolve_known_company_strips_us_suffix() {
        assert_eq!(resolve_known_company("Apple"), Some("AAPL"));
        assert_eq!(resolve_known_company("Microsoft"), Some("MSFT"));
        assert_eq!(resolve_known_company("NVIDIA"), Some("NVDA"));
        // European listings keep their suffix.
        assert_eq!(resolve_known_company("Atos"), Some("ATO.PA"));
        assert_eq!(resolve_known_company("LVMH"), Some("MC.PA"));
        assert_eq!(resolve_known_company("L'Oréal"), Some("OR.PA"));
        assert_eq!(resolve_known_company("NonsenseCorp"), None);
        assert_eq!(resolve_known_company(""), None);
    }

    #[test]
    fn tried_symbols_appends_index_fallbacks_only() {
        let tried = tried_symbols("^FCHI");
        assert_eq!(tried, vec!["^FCHI", "CAC 40", "CAC40"]);
        // Equities are a single attempt.
        assert_eq!(tried_symbols("AAPL"), vec!["AAPL"]);
        assert_eq!(tried_symbols("ATO.PA"), vec!["ATO.PA"]);
        // A non-canonical symbol with no fallback entry: single.
        assert_eq!(tried_symbols("^ZZZZ"), vec!["^ZZZZ"]);
    }

    // -- HTTP classification (loopback stub) --------------------------------

    #[test]
    fn fetch_classifies_unknown_symbol_as_no_data() {
        let port = spawn_stub(|_sym| {
            (
                400,
                vec![],
                r#"{"status":"error","code":400,"message":"Symbol not found: ZZZZ"}"#.to_string(),
            )
        });
        let cfg = StockAgentConfig {
            api_key: "k".into(),
            base_url: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let egress = EgressClient::new(egress_config_for(&cfg));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(fetch_twelvedata(&egress, &cfg, "ZZZZ"));
        assert!(matches!(out, Ok(None)), "expected Ok(None), got {out:?}");
    }

    #[test]
    fn fetch_classifies_error_status_body_as_no_data() {
        let port =
            spawn_stub(|_sym| (200, vec![], r#"{"status":"error","message":"nope"}"#.into()));
        let cfg = StockAgentConfig {
            api_key: "k".into(),
            base_url: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let egress = EgressClient::new(egress_config_for(&cfg));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(fetch_twelvedata(&egress, &cfg, "ZZZZ"));
        assert!(matches!(out, Ok(None)), "expected Ok(None), got {out:?}");
    }

    #[test]
    fn fetch_maps_auth_and_server_errors_to_upstream() {
        for status in [401u16, 403, 500] {
            let port = spawn_stub(move |_sym| {
                (
                    status,
                    vec![],
                    r#"{"status":"error","message":"boom"}"#.to_string(),
                )
            });
            let cfg = StockAgentConfig {
                api_key: "k".into(),
                base_url: format!("http://127.0.0.1:{port}"),
                ..Default::default()
            };
            let egress = EgressClient::new(egress_config_for(&cfg));
            let rt = tokio::runtime::Runtime::new().unwrap();
            let out = rt.block_on(fetch_twelvedata(&egress, &cfg, "AAPL"));
            match out {
                Err(AgentError::Upstream { status: s, .. }) => assert_eq!(s, status),
                other => panic!("status {status}: expected Upstream, got {other:?}"),
            }
        }
    }

    #[test]
    fn fetch_maps_429_with_retry_after_to_rate_limited() {
        let port = spawn_stub(|_sym| {
            (
                429,
                vec![("Retry-After".to_string(), "30".to_string())],
                r#"{"status":"error","message":"Too many requests"}"#.to_string(),
            )
        });
        let cfg = StockAgentConfig {
            api_key: "k".into(),
            base_url: format!("http://127.0.0.1:{port}"),
            ..Default::default()
        };
        let egress = EgressClient::new(egress_config_for(&cfg));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(fetch_twelvedata(&egress, &cfg, "AAPL"));
        match out {
            Err(AgentError::RateLimited { hint }) => {
                assert!(hint.contains("30"), "hint must echo Retry-After: {hint}");
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    // -- end-to-end invoke over the stub -----------------------------------

    #[test]
    fn loopback_stub_happy_path() {
        let port = spawn_stub(|sym| {
            assert_eq!(sym, "AAPL");
            (200, vec![], quote_body("AAPL").to_string())
        });
        let agent = agent_on(port, 8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt
            .block_on(agent.invoke(&test_ctx(), json!({"ticker": "AAPL"})))
            .expect("invoke");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["source"], "twelvedata");
        assert_eq!(v["data"]["ticker"], "AAPL");
        assert_eq!(v["data"]["price"], 148.85);
        assert_eq!(v["tried"], json!(["AAPL"]));
        assert!(v["fetched_at"].as_str().is_some());
    }

    #[test]
    fn index_fallback_chain_advances_on_miss() {
        // `^FCHI` answers 400-symbol-not-found; the alias spelling
        // answers a real quote — the chain must advance and the
        // payload must carry the hit.
        let port = spawn_stub(|sym| match sym {
            "^FCHI" => (
                400,
                vec![],
                r#"{"status":"error","code":400,"message":"Symbol not found: ^FCHI"}"#.to_string(),
            ),
            "CAC 40" => (200, vec![], quote_body("CAC 40").to_string()),
            _ => (
                400,
                vec![],
                r#"{"status":"error","message":"Symbol not found"}"#.to_string(),
            ),
        });
        let agent = agent_on(port, 8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt
            .block_on(agent.invoke(&test_ctx(), json!({"ticker": "CAC 40"})))
            .expect("invoke");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["tried"], json!(["^FCHI", "CAC 40", "CAC40"]));
        assert_eq!(v["data"]["ticker"], "CAC 40");
    }

    #[test]
    fn all_symbols_missing_reports_the_tried_list() {
        let port = spawn_stub(|_sym| {
            (
                400,
                vec![],
                r#"{"status":"error","message":"Symbol not found"}"#.to_string(),
            )
        });
        let agent = agent_on(port, 8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(agent.invoke(&test_ctx(), json!({"ticker": "ZZZZ"})))
            .unwrap_err();
        match err {
            AgentError::AgentFailed(msg) => {
                assert!(msg.contains("ZZZZ"), "{msg}");
                assert!(msg.contains("no data for ticker"), "{msg}");
            }
            other => panic!("expected AgentFailed, got {other:?}"),
        }
    }

    #[test]
    fn auth_failure_surfaces_immediately() {
        let port = spawn_stub(|_sym| {
            (
                401,
                vec![],
                r#"{"status":"error","message":"Invalid API key"}"#.to_string(),
            )
        });
        let agent = agent_on(port, 8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(agent.invoke(&test_ctx(), json!({"ticker": "AAPL"})))
            .unwrap_err();
        assert!(
            matches!(err, AgentError::Upstream { status: 401, .. }),
            "expected Upstream 401, got {err:?}"
        );
    }

    // -- local token bucket -------------------------------------------------

    #[test]
    fn limiter_burst_fails_before_touching_upstream() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let port = spawn_stub(move |_sym| {
            hits2.fetch_add(1, Ordering::SeqCst);
            (200, vec![], quote_body("AAPL").to_string())
        });
        // Budget of 1 req/min: the first (uncached) symbol burns the
        // only token; the second distinct symbol fails locally.
        let agent = agent_on(port, 1);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(agent.invoke(&test_ctx(), json!({"ticker": "AAPL"})))
            .expect("first invoke");
        let err = rt
            .block_on(agent.invoke(&test_ctx(), json!({"ticker": "MSFT"})))
            .unwrap_err();
        match err {
            AgentError::RateLimited { hint } => {
                assert!(hint.contains("1 req/min"), "{hint}");
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the rate-limited call must not reach upstream"
        );
    }

    // -- cache TTL (paused clock) -------------------------------------------

    #[test]
    fn cache_serves_the_second_call_without_touching_upstream() {
        // Real-time e2e: two invokes of the same symbol within the
        // 60 s TTL — the second must be served from the cache. (The
        // TTL *expiry* path is covered by the pure-state test below;
        // `tokio::time::pause()` cannot drive reqwest — hyper's
        // deadline bookkeeping mixes clock epochs and every request
        // times out instantly under a paused clock.)
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let port = spawn_stub(move |sym| {
            hits2.fetch_add(1, Ordering::SeqCst);
            (200, vec![], quote_body(sym).to_string())
        });
        let agent = agent_on(port, 8);
        let rt = tokio::runtime::Runtime::new().unwrap();
        for _ in 0..2 {
            rt.block_on(agent.invoke(&test_ctx(), json!({"ticker": "AAPL"})))
                .expect("invoke");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1, "second call must be cached");
    }

    #[test]
    fn cache_entry_expires_after_the_ttl() {
        // Pure state manipulation — no IO, so the paused clock is
        // safe here (and deterministic).
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::pause();
            let mut state = AgentState::new(8);
            state.cache_put("AAPL".to_string(), "payload".to_string());
            assert_eq!(state.cache_get("AAPL").as_deref(), Some("payload"));
            tokio::time::advance(CACHE_TTL + Duration::from_secs(1)).await;
            assert!(
                state.cache_get("AAPL").is_none(),
                "the entry must be evicted past the TTL"
            );
        });
    }

    #[test]
    fn cache_evicts_beyond_the_bound() {
        let mut state = AgentState::new(8);
        for i in 0..(CACHE_MAX_ENTRIES + 10) {
            state.cache_put(format!("T{i}"), format!("payload-{i}"));
        }
        assert_eq!(state.cache.len(), CACHE_MAX_ENTRIES);
        // The oldest entries were evicted; the newest survive.
        assert!(state.cache_get("T0").is_none());
        assert!(
            state
                .cache_get(&format!("T{}", CACHE_MAX_ENTRIES + 9))
                .is_some()
        );
    }

    // -- startup guard -------------------------------------------------------

    #[test]
    fn missing_key_refuses_registration() {
        let pool = crate::egress::EgressPool::new();
        let mut cfgs = crate::config::AgentConfigs::default();
        cfgs.stock.api_key = String::new();
        let reg = crate::agents::AgentRegistry::from_config(&cfgs, true, &pool);
        assert!(
            reg.get("get_stock_quote").is_none(),
            "a keyless boot must not register get_stock_quote"
        );
        cfgs.stock.api_key = "test-key".to_string();
        let reg = crate::agents::AgentRegistry::from_config(&cfgs, true, &pool);
        assert!(
            reg.get("get_stock_quote").is_some(),
            "with a key the agent must register"
        );
    }

    // -- argument validation --------------------------------------------------

    #[test]
    fn rejects_missing_ticker() {
        let err = parse_args(&json!({})).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn rejects_too_long_ticker() {
        let err = parse_args(&json!({"ticker": "x".repeat(41)})).unwrap_err();
        match err {
            AgentError::InvalidArguments(msg) => {
                assert!(msg.contains("at most 40 characters"));
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn rejects_ticker_with_illegal_chars() {
        let err = parse_args(&json!({"ticker": "AA; DROP TABLE"})).unwrap_err();
        match err {
            AgentError::InvalidArguments(msg) => {
                assert!(msg.contains("unsupported character"));
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn accepts_index_and_alias_shapes() {
        // `^` and `&` must pass the runtime gate.
        assert!(parse_args(&json!({"ticker": "^FCHI"})).is_ok());
        assert!(parse_args(&json!({"ticker": "S&P 500"})).is_ok());
        assert!(parse_args(&json!({"ticker": "CAC 40"})).is_ok());
        assert!(parse_args(&json!({"ticker": "Atos"})).is_ok());
    }
}

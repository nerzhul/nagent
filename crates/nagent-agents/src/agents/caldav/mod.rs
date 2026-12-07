//! `CalDavClient` — thin async wrapper around `reqwest` for the
//! CalDAV protocol subset the chat agents need.
//!
//! The client exposes the following verbs:
//!
//! - `PROPFIND` with `Depth: 0|1` for calendar discovery
//!   (`probe_calendars`).
//! - `REPORT calendar-query` with `<C:time-range>` for
//!   `list_events` / `get_event`.
//! - `GET` for `get_event` (a single `.ics` resource).
//! - `PUT` for `create_event` (creating a new `<uid>.ics`).
//! - `update` (PUT over an existing event href, `If-Match: *`)
//!   for `caldav_update_event` — added in v1.1.
//! - `delete` (DELETE over an existing event href) for
//!   `caldav_delete_event` — added in v1.1.
//!
//! Both write verbs are gated behind the same `caldav-agent`
//! cargo feature and the same confirm-on-write policy as
//! `create_event` at the agent layer.
//!
//! ## Hardening
//!
//! Every wire method takes `&EgressClient` (the existing
//! default-deny SSRF guard). The per-agent
//! [`CalDavAgentConfig::allowlist`] is applied per call so a
//! misconfigured vault row cannot escape the operator's
//! host boundary silently.
//!
//! ## Auth
//!
//! CalDAV universally accepts HTTP Basic over HTTPS (the
//! `caldav` `ServiceDef` only collects a username / password).
//! The client builds the `Authorization: Basic …` header on
//! every request using the per-call [`BasicAuth`] value the
//! agent reads from the per-user vault at request time.
//!
//! ## iCalendar parsing
//!
//! VEVENT bodies are parsed with the `icalendar` 0.11 crate
//! (`parser` feature: `parser::read_components` over the
//! unfolded body) and serialised with its builder; only the
//! VCALENDAR envelope is written by hand because the crate's
//! `Calendar` Display hardcodes its own `PRODID`. The
//! projection onto the local [`Event`] struct covers `UID`,
//! `DTSTART`, `DTEND` / `DURATION`, `SUMMARY`, `DESCRIPTION`,
//! `LOCATION`, `RRULE` (TZID resolved through `chrono-tz`).
//!
//! PROPFIND / REPORT multistatus XML is parsed with the
//! `quick-xml` streaming reader, matching elements on their
//! local name (namespace prefix stripped, case-insensitive).

use bytes::Bytes;
use chrono::{DateTime, TimeZone, Utc};
use quick_xml::Reader;
use quick_xml::events::Event as XmlEvent;
use serde::Serialize;
use url::Url;

use crate::agents::AgentError;
use crate::egress::EgressClient;

/// HTTP Basic credentials used on every CalDAV request.
///
/// Plaintext only lives in this struct; callers are expected to
/// pass it straight from [`crate::UserContext::secret`] (which
/// returns a `SecretString` and zeroises on `Drop`).
#[derive(Debug, Clone)]
pub struct BasicAuth {
    pub username: String,
    pub password: String,
}

impl BasicAuth {
    /// Build the `Authorization: Basic <b64>` header value. The
    /// returned string is consumed by the request builder and
    /// never logged.
    pub fn header_value(&self) -> String {
        use base64::Engine;
        let raw = format!("{}:{}", self.username, self.password);
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
        )
    }
}

/// Build the per-call [`EgressClient`] for a CalDAV request from the
/// agent config. One copy shared by all five caldav tools (it used to
/// be duplicated in each tool file). The `allowlist` enforces the
/// operator's host boundary; the timeout is the per-request cap.
pub(crate) fn build_egress(cfg: &crate::CalDavAgentConfig) -> EgressClient {
    EgressClient::new(crate::egress::EgressConfig::new(
        cfg.timeout_ms,
        // Public hosts (Nextcloud, Fastmail, iCloud, …) need
        // `allow_public = true`; the allowlist (when set) narrows the set.
        true,
        cfg.allowlist.clone(),
        cfg.max_body_bytes,
        format!(
            "nagent-caldav-agent/{} (+https://github.com/nagent/nagent)",
            env!("CARGO_PKG_VERSION")
        ),
    ))
}

/// One calendar resource returned by the probe endpoint.
///
/// The probe endpoint issues a single `PROPFIND` with
/// `Depth: 1` and filters children whose `resourcetype` contains
/// `<C:calendar/>`. The `href` is the calendar collection URL
/// the user picks during setup; it becomes the `url` field
/// stored in the per-user vault and is what the runtime
/// agents reach.
#[derive(Debug, Clone, Serialize)]
pub struct Calendar {
    /// Absolute URL of the calendar collection (the resource
    /// that contains `VEVENT` children). The agent treats this
    /// as opaque — it is forwarded to `list_events` /
    /// `create_event` verbatim.
    pub href: String,
    /// `<d:displayname>` of the calendar. Empty string when the
    /// server does not provide one.
    pub display_name: String,
    /// `<cs:getctag>` value, when the server exposes it. Drives
    /// the LLM / UI's "calendar has changed since last poll"
    /// hint.
    pub ctag: Option<String>,
}

/// One `VEVENT` parsed from a single `.ics` resource.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    /// `UID` of the event (RFC 5545 §3.8.4.7). Stable across
    /// reads; the LLM uses it as the `uid` argument of
    /// `caldav_get_event` / `caldav_create_event`.
    pub uid: String,
    /// Absolute href of the event resource (used internally
    /// by the client; the LLM only sees `uid`).
    pub href: String,
    /// `SUMMARY` (RFC 5545 §3.8.1.12). Empty string when the
    /// event has no title.
    pub summary: String,
    /// `DTSTART` normalised to UTC. The LLM-facing JSON always
    /// exposes UTC; floating times (no `TZID`, no `Z`) are
    /// interpreted as UTC for v1 — see the integration doc for
    /// the documented limitation.
    pub dt_start: DateTime<Utc>,
    /// Inclusive end of the event (`DTEND` or
    /// `DTSTART + DURATION`). `None` for a point-in-time event
    /// without `DURATION`.
    pub dt_end: Option<DateTime<Utc>>,
    /// `DESCRIPTION` (RFC 5545 §3.8.1.5). `None` when absent.
    pub description: Option<String>,
    /// `LOCATION` (RFC 5545 §3.8.1.7). `None` when absent.
    pub location: Option<String>,
    /// Raw `RRULE` value (RFC 5545 §3.8.5.3). Surfaced verbatim
    /// without expansion; the LLM interprets recurrence.
    pub rrule: Option<String>,
}

/// `Event` payload supplied to [`CalDavClient::create_event`].
///
/// The `summary` is the only strictly required field; `start`
/// must be supplied (the agent defaults it to "now" if the
/// LLM omits it). `description` / `location` round-trip
/// verbatim into the iCalendar body.
#[derive(Debug, Clone)]
pub struct EventPatch {
    pub summary: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    pub description: Option<String>,
    pub location: Option<String>,
}

impl EventPatch {
    /// Render to a minimal RFC 5545 VCALENDAR / VEVENT body with
    /// a fresh UID + DTSTAMP. The UID uses the same scheme
    /// Nextcloud / Radicale issue: `<epoch-ns>-<random-hex>@nagent`.
    pub fn to_ical(&self) -> String {
        let uid = format!(
            "{}-{}@nagent",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            random_hex_suffix()
        );
        self.to_ical_with_uid(&uid)
    }

    /// Render to a minimal RFC 5545 VCALENDAR / VEVENT body that
    /// **keeps an existing UID** (used by `caldav_update_event`:
    /// a PUT over an existing href must not change the event's
    /// UID, or CalDAV clients treat it as a new event). The
    /// DTSTAMP is always refreshed so servers bump the etag.
    ///
    /// The VEVENT is built with the `icalendar` crate (escaping
    /// and line folding included; `Component::fmt_write` adds a
    /// fresh DTSTAMP when none is set). Only the VCALENDAR
    /// envelope is written by hand because the crate's
    /// `Calendar` Display hardcodes `PRODID:ICALENDAR-RS`.
    pub fn to_ical_with_uid(&self, uid: &str) -> String {
        use icalendar::Component as _;
        let mut event = icalendar::Event::new();
        event.add_property("UID", uid);
        event.add_property("DTSTART", &self.start.format("%Y%m%dT%H%M%SZ").to_string());
        match self.end {
            Some(e) => {
                event.add_property("DTEND", &e.format("%Y%m%dT%H%M%SZ").to_string());
            }
            None => {
                event.add_property("DURATION", "PT1H");
            }
        }
        // `Property::new` only escapes real newlines; the RFC 5545
        // TEXT escapes (`\`, `;`, `,`, `\n`) are applied up front.
        event.add_property("SUMMARY", &ical_escape(&self.summary));
        if let Some(d) = &self.description
            && !d.is_empty()
        {
            event.add_property("DESCRIPTION", &ical_escape(d));
        }
        if let Some(l) = &self.location
            && !l.is_empty()
        {
            event.add_property("LOCATION", &ical_escape(l));
        }
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//nagent//CalDAV//EN\r\n{}END:VCALENDAR\r\n",
            icalendar::Component::to_string(&event)
        )
    }
}

fn random_hex_suffix() -> String {
    use rand::Rng;
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill(&mut bytes[..]);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Escape an iCalendar TEXT value per RFC 5545 §3.3.11.
fn ical_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {} // drop CR; LF handled above
            _ => out.push(ch),
        }
    }
    out
}

/// Outcome of [`CalDavClient::create_event`]: the `href` of the
/// newly-created event and the assigned `uid` (echoed back from
/// the rendered body).
#[derive(Debug, Clone, Serialize)]
pub struct CreatedEvent {
    pub uid: String,
    pub href: String,
}

/// Thin async CalDAV client.
///
/// Built per-call (the `BasicAuth` is per-user and the
/// `EgressClient` is shared); the struct is cheap to
/// construct and the wire methods take `&self`.
#[derive(Clone)]
pub struct CalDavClient {
    /// The shared hardened HTTP client. Per-call SSRF checks
    /// still apply; the agent config's `allowlist` is enforced
    /// by the underlying `EgressClient::validate`.
    pub http: EgressClient,
    /// The full CalDAV server base URL (e.g.
    /// `https://cloud.example.com/remote.php/dav/`). Used to
    /// resolve relative hrefs in PROPFIND / REPORT responses.
    pub principal: Url,
    /// Per-request Basic auth. Read from the user's vault on
    /// every agent invocation; never cached on the struct.
    pub auth: BasicAuth,
}

impl std::fmt::Debug for CalDavClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalDavClient")
            .field("http", &"<EgressClient>")
            .field("principal", &self.principal)
            .field("auth", &"<redacted>")
            .finish()
    }
}

impl CalDavClient {
    /// Build a new client. The `EgressClient` is built with
    /// the agent config's `timeout_ms` and `allowlist` so the
    /// SSRF guard is identical to the one the chat agents use.
    pub fn new(http: EgressClient, principal: Url, auth: BasicAuth) -> Self {
        Self {
            http,
            principal,
            auth,
        }
    }

    /// One `PROPFIND` request. `depth` is encoded as
    /// `Depth: 0` or `Depth: 1`. `body` is the XML request
    /// body (set to a minimal `<?xml …><d:propfind>…` block
    /// for the probe endpoint; the function does not inject
    /// one).
    pub async fn propfind(&self, url: &str, depth: u8, body: &str) -> Result<Bytes, AgentError> {
        let validated = self.http.validate(url).await.map_err(map_egress)?;
        let depth_str = if depth == 0 { "0" } else { "1" };
        let auth = self.auth.header_value();
        let resp = self
            .http
            .inner()
            .request(
                reqwest::Method::from_bytes(b"PROPFIND").expect("PROPFIND"),
                validated.url.as_str(),
            )
            .header(reqwest::header::AUTHORIZATION, auth)
            .header("Depth", depth_str)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("PROPFIND transport: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("PROPFIND read: {e}")))?;
        if !status.is_success() && status.as_u16() != 207 {
            return Err(AgentError::Upstream {
                status: status.as_u16(),
                body: truncate_str(&String::from_utf8_lossy(&bytes)),
            });
        }
        Ok(bytes)
    }

    /// One `REPORT calendar-query` request. `body` is the XML
    /// report envelope (the caller builds the time-range filter
    /// so the wire request is identical to what other CalDAV
    /// libraries produce).
    pub async fn report(&self, url: &str, body: &str) -> Result<Bytes, AgentError> {
        let validated = self.http.validate(url).await.map_err(map_egress)?;
        let auth = self.auth.header_value();
        let resp = self
            .http
            .inner()
            .request(
                reqwest::Method::from_bytes(b"REPORT").expect("REPORT"),
                validated.url.as_str(),
            )
            .header(reqwest::header::AUTHORIZATION, auth)
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("REPORT transport: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("REPORT read: {e}")))?;
        if !status.is_success() && status.as_u16() != 207 {
            return Err(AgentError::Upstream {
                status: status.as_u16(),
                body: truncate_str(&String::from_utf8_lossy(&bytes)),
            });
        }
        Ok(bytes)
    }

    /// `GET` a single `.ics` resource. Returns the raw iCalendar
    /// body; the caller (`caldav_get_event`) parses the first
    /// `VEVENT`.
    pub async fn get(&self, url: &str) -> Result<Bytes, AgentError> {
        // Use the EgressClient streaming path so the SSRF
        // pre-flight + body-size cap are applied uniformly.
        match self.http.get(url, None).await {
            Ok(bytes) => Ok(bytes),
            Err(crate::egress::EgressError::Upstream { status, body }) => {
                Err(AgentError::Upstream { status, body })
            }
            Err(other) => Err(map_egress(other)),
        }
    }

    /// `PUT` an iCalendar body to a new event href. The `href`
    /// argument is the path under the calendar collection
    /// (e.g. `/calendars/alice/personal/nextcloud-abc.ics`),
    /// resolved against the client `principal` to an absolute
    /// URL.
    pub async fn put(&self, href_path: &str, body: &str) -> Result<(), AgentError> {
        let full = self
            .principal
            .join(href_path)
            .map_err(|e| AgentError::InvalidArguments(format!("href join: {e}")))?;
        let full_str = full.as_str();
        let validated = self.http.validate(full_str).await.map_err(map_egress)?;
        let auth = self.auth.header_value();
        let resp = self
            .http
            .inner()
            .request(reqwest::Method::PUT, validated.url.as_str())
            .header(reqwest::header::AUTHORIZATION, auth)
            .header("Content-Type", "text/calendar; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("PUT transport: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AgentError::Upstream {
                status: status.as_u16(),
                body: truncate_str(&body),
            });
        }
        Ok(())
    }

    /// `PUT` an iCalendar body over an **existing** event
    /// resource (v1.1 — `caldav_update_event`). Unlike
    /// [`Self::put`] (which targets a fresh `<uid>.ics` stem),
    /// this takes the absolute href of an existing event and
    /// sends `If-Match: *` so the server refuses to create a
    /// resource that does not exist yet (a 412 surfaces as an
    /// upstream error) — update semantics, not upsert.
    pub async fn update(&self, url: &str, body: &str) -> Result<(), AgentError> {
        let validated = self.http.validate(url).await.map_err(map_egress)?;
        let auth = self.auth.header_value();
        let resp = self
            .http
            .inner()
            .request(reqwest::Method::PUT, validated.url.as_str())
            .header(reqwest::header::AUTHORIZATION, auth)
            .header("If-Match", "*")
            .header("Content-Type", "text/calendar; charset=utf-8")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("PUT update transport: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AgentError::Upstream {
                status: status.as_u16(),
                body: truncate_str(&body),
            });
        }
        Ok(())
    }

    /// `DELETE` an existing event resource (v1.1 —
    /// `caldav_delete_event`). Takes the absolute href of the
    /// event; a 404 surfaces as
    /// `AgentError::Upstream { status: 404, .. }` so the agent
    /// can map it to a clean "no such event" message.
    pub async fn delete(&self, url: &str) -> Result<(), AgentError> {
        let validated = self.http.validate(url).await.map_err(map_egress)?;
        let auth = self.auth.header_value();
        let resp = self
            .http
            .inner()
            .request(reqwest::Method::DELETE, validated.url.as_str())
            .header(reqwest::header::AUTHORIZATION, auth)
            .send()
            .await
            .map_err(|e| AgentError::AgentFailed(format!("DELETE transport: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AgentError::Upstream {
                status: status.as_u16(),
                body: truncate_str(&body),
            });
        }
        Ok(())
    }
}

/// Resolve the absolute href of the event with `uid` in the
/// calendar collection `calendar_url`. Shared by
/// `caldav_get_event` / `caldav_update_event` /
/// `caldav_delete_event`.
///
/// Strategy (same as `get_event`): a broad 1-year
/// `calendar-query` REPORT filtered client-side on the UID —
/// most servers do not support UID-scoped queries. When the
/// REPORT misses, fall back to `{uid}.ics` under the
/// collection (the href convention `create_event` writes with)
/// and confirm with a `GET`. Returns `AgentError::AgentFailed`
/// when no event with that UID exists.
pub async fn resolve_event_href(client: &CalDavClient, uid: &str) -> Result<String, AgentError> {
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::days(366);
    let end = now + chrono::Duration::days(366);
    let body = build_calendar_query_body(start, end);
    if let Ok(bytes) = client.report(client.principal.as_str(), &body).await {
        let events = extract_events_from_multistatus(
            std::str::from_utf8(&bytes).unwrap_or(""),
            &client.principal,
        )?;
        if let Some(e) = events.into_iter().find(|e| e.uid == uid)
            && !e.href.is_empty()
        {
            return Ok(e.href);
        }
    }
    // Fallback: the `<uid>.ics` href convention.
    let href = format!("{uid}.ics");
    let full = client
        .principal
        .join(&href)
        .map_err(|e| AgentError::InvalidArguments(format!("href join: {e}")))?;
    match client.get(full.as_str()).await {
        Ok(_) => Ok(full.to_string()),
        Err(AgentError::Upstream { status: 404, .. }) => Err(AgentError::AgentFailed(format!(
            "no event with uid `{uid}` in the configured calendar"
        ))),
        Err(other) => Err(other),
    }
}

/// Map the egress error variants onto agent errors.
fn map_egress(e: crate::egress::EgressError) -> AgentError {
    use crate::egress::EgressError::*;
    match e {
        Scheme(s) => AgentError::InvalidArguments(format!("unsupported scheme `{s}`")),
        NoHost => AgentError::InvalidArguments("url has no host".into()),
        NotInAllowlist { host } => {
            AgentError::SandboxDenied(format!("host `{host}` is not in the CalDAV allowlist"))
        }
        DisallowedAddress { host, addr } => AgentError::SandboxDenied(format!(
            "host `{host}` resolves to a disallowed address ({addr})"
        )),
        Dns(msg) => AgentError::AgentFailed(format!("dns resolve: {msg}")),
        Upstream { status, body } => AgentError::Upstream { status, body },
        ResponseExceeded { budget } => AgentError::ResponseExceeded { budget },
        Transport(msg) => AgentError::AgentFailed(format!("transport: {msg}")),
        UrlParse(msg) => AgentError::InvalidArguments(format!("url parse: {msg}")),
    }
}

/// Truncate a string body to the 2 KB cap the egress layer
/// uses for upstream errors. Operates on `&str` so the
/// char-boundary check works on a UTF-8 string.
fn truncate_str(s: &str) -> String {
    const CAP: usize = 2048;
    if s.len() <= CAP {
        return s.to_string();
    }
    let mut end = CAP;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str("\n…[truncated]");
    out
}

// ===========================================================================
// XML helpers — streaming reader over `quick-xml`
// ===========================================================================
//
// PROPFIND / REPORT multistatus bodies are parsed with `quick-xml`.
// Elements are matched on their **local name** (namespace prefix
// stripped, case-insensitive), the same permissive contract the old
// substring scanner had: `<D:response>`, `<d:response>` and
// `<x:RESPONSE>` all match "response". Parsing never panics — a
// malformed document yields whatever was collected up to the error.

/// Case-insensitive local-name match (`<D:response>` matches "response").
fn local_name_is(name: quick_xml::name::QName<'_>, want: &str) -> bool {
    name.local_name().as_ref().eq_ignore_ascii_case(want)
}

/// What a captured text run is destined for.
enum Capture {
    ResponseHref,
    DisplayName,
    Ctag,
    HomeHref,
    CalendarData,
}

/// One `<response>` record collected during a multistatus walk.
struct ResponseRecord {
    href: String,
    href_done: bool,
    display_name: String,
    display_done: bool,
    ctag: Option<String>,
    ctag_done: bool,
    resourcetype_names: Vec<String>,
    resourcetype_done: bool,
    calendar_data: Option<String>,
}

impl ResponseRecord {
    fn new() -> Self {
        Self {
            href: String::new(),
            href_done: false,
            display_name: String::new(),
            display_done: false,
            ctag: None,
            ctag_done: false,
            resourcetype_names: Vec::new(),
            resourcetype_done: false,
            calendar_data: None,
        }
    }
}

/// Result of one streaming pass over a multistatus body.
struct MultistatusWalk {
    responses: Vec<ResponseRecord>,
    home_hrefs: Vec<String>,
}

/// Single streaming pass over a `multistatus` body, collecting
/// per-`<response>` fields, `calendar-home-set` hrefs and
/// `calendar-data` payloads. All hrefs are resolved against `base`.
fn walk_multistatus(xml: &str, base: &Url) -> MultistatusWalk {
    let mut reader = Reader::from_str(xml);
    // Turn `<x/>` into a Start/End pair so the state machine only
    // has to handle the two element events.
    reader.config_mut().expand_empty_elements = true;
    let mut out = MultistatusWalk {
        responses: Vec::new(),
        home_hrefs: Vec::new(),
    };
    let mut depth = 0usize;
    let mut response_depth = 0usize;
    let mut home_set_depth = 0usize;
    let mut resourcetype_depth = 0usize;
    let mut cur = ResponseRecord::new();
    // (depth of the captured element, target, buffer)
    let mut capture: Option<(usize, Capture, String)> = None;
    // Permissive: a malformed document ends the walk and keeps the
    // partial results collected so far.
    while let Ok(event) = reader.read_event() {
        match event {
            XmlEvent::Start(e) => {
                depth += 1;
                let name = e.name();
                if capture.is_none() {
                    if local_name_is(name, "response") {
                        response_depth = depth;
                        cur = ResponseRecord::new();
                    } else if local_name_is(name, "calendar-home-set") {
                        home_set_depth = depth;
                    } else if home_set_depth > 0 && local_name_is(name, "href") {
                        capture = Some((depth, Capture::HomeHref, String::new()));
                    } else if response_depth > 0 {
                        if !cur.href_done && local_name_is(name, "href") {
                            capture = Some((depth, Capture::ResponseHref, String::new()));
                        } else if !cur.display_done && local_name_is(name, "displayname") {
                            capture = Some((depth, Capture::DisplayName, String::new()));
                        } else if !cur.ctag_done && local_name_is(name, "getctag") {
                            capture = Some((depth, Capture::Ctag, String::new()));
                        } else if cur.calendar_data.is_none()
                            && local_name_is(name, "calendar-data")
                        {
                            capture = Some((depth, Capture::CalendarData, String::new()));
                        } else if !cur.resourcetype_done && local_name_is(name, "resourcetype") {
                            resourcetype_depth = depth;
                            cur.resourcetype_done = true;
                        }
                    }
                }
                if resourcetype_depth > 0 && depth > resourcetype_depth {
                    cur.resourcetype_names
                        .push(name.local_name().as_ref().to_ascii_lowercase());
                }
            }
            XmlEvent::End(e) => {
                let name = e.name();
                let finished = match &capture {
                    Some((cap_depth, _, _)) if *cap_depth == depth => capture.take(),
                    _ => None,
                };
                if let Some((_, target, buf)) = finished {
                    let text = buf.trim();
                    match target {
                        Capture::ResponseHref => {
                            cur.href = resolve_href(text, base);
                            cur.href_done = true;
                        }
                        Capture::DisplayName => {
                            cur.display_name = text.to_string();
                            cur.display_done = true;
                        }
                        Capture::Ctag => {
                            cur.ctag = Some(text.to_string());
                            cur.ctag_done = true;
                        }
                        Capture::HomeHref => {
                            if !text.is_empty() {
                                let resolved = resolve_href(text, base);
                                if !out.home_hrefs.contains(&resolved) {
                                    out.home_hrefs.push(resolved);
                                }
                            }
                        }
                        Capture::CalendarData => {
                            cur.calendar_data = Some(text.to_string());
                        }
                    }
                }
                if response_depth == depth && local_name_is(name, "response") {
                    out.responses
                        .push(std::mem::replace(&mut cur, ResponseRecord::new()));
                    response_depth = 0;
                }
                if home_set_depth == depth && local_name_is(name, "calendar-home-set") {
                    home_set_depth = 0;
                }
                if resourcetype_depth == depth && local_name_is(name, "resourcetype") {
                    resourcetype_depth = 0;
                }
                depth -= 1;
            }
            XmlEvent::Text(t) => {
                if let Some((_, _, buf)) = &mut capture {
                    buf.push_str(&t.xml10_content());
                }
            }
            XmlEvent::GeneralRef(r) => {
                if let Some((_, _, buf)) = &mut capture {
                    buf.push_str(&r.xml10_content());
                }
            }
            XmlEvent::CData(c) => {
                if let Some((_, _, buf)) = &mut capture {
                    buf.push_str(&c);
                }
            }
            XmlEvent::Eof => break,
            _ => {}
        }
    }
    // An unterminated final `<response>` (truncated body) is still
    // surfaced, matching the old scanner's partial-result contract.
    if response_depth > 0 {
        out.responses.push(cur);
    }
    out
}

/// Extract the `<d:displayname>` / `<d:href>` / `<d:getctag>` /
/// `<d:resourcetype>` content for every `<D:response>` child of
/// a PROPFIND multistatus body.
///
/// `xml` is the raw response body; `principal` is used to
/// resolve relative hrefs into absolute URLs. The function is
/// permissive: a missing element is `None`, malformed XML does
/// not panic — it returns the partial list of what was
/// successfully extracted.
pub fn extract_propfind_responses(xml: &str, principal: &Url) -> Vec<PropfindResponse> {
    walk_multistatus(xml, principal)
        .responses
        .into_iter()
        .map(|r| PropfindResponse {
            href: r.href,
            display_name: r.display_name,
            ctag: r.ctag,
            is_calendar: is_user_calendar_names(&r.resourcetype_names),
        })
        .collect()
}

/// Extract every `<C:calendar-home-set>` href from a PROPFIND
/// response. RFC 4791 §5.2 defines `<C:calendar-home-set>` as
/// an `Href` element (or list of `Href`s) on a calendar
/// principal pointing to the user's calendar home — the
/// canonical way for a CalDAV client to discover calendars
/// without the user having to paste the calendar home URL
/// directly. The function is permissive: a missing property
/// returns an empty vec, a malformed response returns the
/// partial list, no panics.
///
/// `xml` is the raw PROPFIND body. `principal` is used to
/// resolve relative hrefs (SabreDAV/Nextcloud usually emits
/// absolute paths starting with `/`, so the resolver just
/// pins them onto the base URL). Duplicates are removed.
pub fn extract_calendar_home_hrefs(xml: &str, principal: &Url) -> Vec<String> {
    walk_multistatus(xml, principal).home_hrefs
}

/// Decide whether a `<D:resourcetype>` body identifies a leaf
/// user calendar (the kind the chat agents can list / create
/// events against) versus a sibling resource that mentions
/// "calendar" in another role.
///
/// `resourcetype` is the inner XML of the `<D:resourcetype>`
/// element (e.g. `<d:collection/><c:calendar/>` for a leaf
/// calendar, `<d:collection/><c:calendar/>\
/// <nc:calendar-proxy-read/>` for a Nextcloud delegation
/// proxy). The fragment is parsed with `quick-xml` and the
/// predicate is applied to the child element local names.
///
/// What counts as a user calendar:
/// - The `<C:calendar/>` token (with any namespace prefix)
///   must be present. SabreDAV / Nextcloud / Radicale / Baïkal
///   all use the caldav namespace for this element.
///
/// What is explicitly rejected:
/// - `<C:calendar-collection/>` — the calendar home (RFC 4791
///   §5.1), which contains calendars as children and is not
///   itself a listable event source.
/// - `<NC:calendar-proxy-read/>` and `<NC:calendar-proxy-write/>`
///   — Nextcloud 21+ injects these auto-generated delegation
///   collections next to the user's real calendars. They are
///   virtual unions of every event the user can read / write
///   and the LLM has no business listing through them.
/// - `<C:schedule-inbox/>` / `<C:schedule-outbox/>` — RFC 6638
///   scheduling resources.
/// - `<C:schedule/>` — the generic scheduling collection.
pub fn is_user_calendar(resourcetype: &str) -> bool {
    is_user_calendar_names(&element_local_names(resourcetype))
}

/// Local names (lowercased) of every element in an XML fragment.
fn element_local_names(xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut names = Vec::new();
    while let Ok(event) = reader.read_event() {
        match event {
            XmlEvent::Start(e) => {
                names.push(e.name().local_name().as_ref().to_ascii_lowercase());
            }
            XmlEvent::Eof => break,
            _ => {}
        }
    }
    names
}

/// The leaf-calendar predicate over resourcetype child element
/// names. See [`is_user_calendar`] for the rationale.
fn is_user_calendar_names(names: &[String]) -> bool {
    if !names.iter().any(|n| n == "calendar") {
        return false;
    }
    !names.iter().any(|n| {
        n.starts_with("calendar-proxy-")
            || matches!(
                n.as_str(),
                "calendar-collection" | "schedule-inbox" | "schedule-outbox" | "schedule"
            )
    })
}

/// One `<D:response>` from a PROPFIND multistatus body.
#[derive(Debug, Clone)]
pub struct PropfindResponse {
    pub href: String,
    pub display_name: String,
    pub ctag: Option<String>,
    /// `true` when the resource is a leaf user calendar the
    /// chat agents can target. See [`is_user_calendar`] for the
    /// exact predicate.
    pub is_calendar: bool,
}

/// Resolve a possibly-relative href against the principal URL.
fn resolve_href(href: &str, principal: &Url) -> String {
    if let Ok(parsed) = Url::parse(href) {
        parsed.to_string()
    } else {
        principal
            .join(href)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| href.to_string())
    }
}

// ===========================================================================
// iCalendar helpers (RFC 5545 subset via the `icalendar` crate)
// ===========================================================================
//
// The `icalendar` 0.11 `parser` module does the structural
// parsing (`parser::read_components` over the unfolded body);
// [`unfold`] below still normalises the line-terminator
// artefacts real-world servers emit (LF-only endings, `&#13;`
// entities from XML-wrapped calendar-data). The local [`Event`]
// projection reads the subset of properties the agents need:
// `UID`, `DTSTART`, `DTEND` / `DURATION`, `SUMMARY`,
// `DESCRIPTION`, `LOCATION`, `RRULE`.

/// Unfold a folded iCalendar body per RFC 5545 §3.1.
///
/// RFC 5545 §3.1 mandates CRLF as the line terminator and
/// treats a CRLF followed by a single space (or tab) as a
/// continuation of the previous line (the leading whitespace
/// is stripped). The output has the continuation sequences
/// collapsed so the rest of the parser can treat one logical
/// line as one entry.
///
/// The body must also tolerate LF-only input: real-world CalDAV
/// servers (Google Calendar subscription exports, some
/// Nextcloud / Radicale configurations) emit `\n` instead of
/// the canonical `\r\n`. We split on `\n` and strip a trailing
/// `\r` so both line endings are normalised.
///
/// The body must additionally tolerate the XML-entity-encoded
/// variants Nextcloud / SabreDAV emit when wrapping
/// iCalendar content inside `<C:calendar-data>…</C:calendar-data>`:
/// the LF byte is left as-is, but the CR byte (which is not
/// normalised by XML 1.0 element-content parsing) is
/// encoded as `&#13;` / `&#xD;`. (When the body is extracted
/// through `quick-xml` those entities are already decoded; the
/// stripping here covers bodies fed straight to [`parse_vevent`].)
/// Without it, each line would end with the literal entity and
/// the `BEGIN:VEVENT&#13;` line would not parse as a component.
fn unfold(ical: &str) -> String {
    let mut out = String::with_capacity(ical.len());
    for raw_line in ical.split('\n') {
        let line = strip_line_terminator_artifacts(raw_line);
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            // Continuation: drop the leading whitespace and
            // append without a separator.
            out.push_str(rest);
        } else if !out.is_empty() {
            out.push('\n');
            out.push_str(line);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Strip every line-terminator artefact a real-world CalDAV
/// server may emit on a wrapped iCalendar line. Loops because
/// the artefacts can appear in any combination (e.g. the
/// server sends `&#13;\r`).
fn strip_line_terminator_artifacts(line: &str) -> &str {
    let mut current = line;
    loop {
        let next = current
            .strip_suffix('\r')
            .or_else(|| current.strip_suffix("&#13;"))
            .or_else(|| current.strip_suffix("&#xD;"))
            .or_else(|| current.strip_suffix("&#xd;"));
        match next {
            Some(s) => current = s,
            None => return current,
        }
    }
}

/// Parse the first `VEVENT` in `ical` and return it as an
/// [`Event`]. `href` is the absolute URL the event was
/// fetched from — it round-trips into [`Event::href`] so the
/// client can echo it back to the LLM.
pub fn parse_vevent(ical: &str, href: &str) -> Result<Event, AgentError> {
    let body = unfold(ical);
    let components = icalendar::parser::read_components(&body)
        .map_err(|e| AgentError::AgentFailed(format!("iCalendar parse: {e}")))?;
    let mut vevents: Vec<&icalendar::parser::Component<'_>> = Vec::new();
    for comp in &components {
        collect_vevents(comp, &mut vevents);
    }
    let Some(comp) = vevents.into_iter().next() else {
        return Err(AgentError::AgentFailed(
            "iCalendar body did not contain a VEVENT".into(),
        ));
    };
    event_from_component(comp, href)
}

/// Parse every `VEVENT` in `ical`, skipping the ones missing
/// `UID` / `DTSTART` (the multistatus extractor has always been
/// permissive about partial events).
fn parse_vevents(ical: &str, href: &str) -> Vec<Event> {
    let body = unfold(ical);
    let Ok(components) = icalendar::parser::read_components(&body) else {
        return Vec::new();
    };
    let mut vevents: Vec<&icalendar::parser::Component<'_>> = Vec::new();
    for comp in &components {
        collect_vevents(comp, &mut vevents);
    }
    vevents
        .into_iter()
        .filter_map(|c| event_from_component(c, href).ok())
        .collect()
}

/// Depth-first walk collecting every `VEVENT` component in
/// document order (top-level children of the VCALENDAR first).
fn collect_vevents<'a>(
    comp: &'a icalendar::parser::Component<'a>,
    out: &mut Vec<&'a icalendar::parser::Component<'a>>,
) {
    if comp.name.as_str().eq_ignore_ascii_case("VEVENT") {
        out.push(comp);
    }
    for child in &comp.components {
        collect_vevents(child, out);
    }
}

/// Last occurrence of property `name` on `comp` (the old line
/// scanner overwrote on duplicate properties — same semantics).
fn prop<'a>(
    comp: &'a icalendar::parser::Component<'a>,
    name: &str,
) -> Option<&'a icalendar::parser::Property<'a>> {
    comp.properties
        .iter()
        .rev()
        .find(|p| p.name.as_str().eq_ignore_ascii_case(name))
}

/// The `TZID` parameter of a date-time property, if any.
fn tzid_of<'a>(prop: &'a icalendar::parser::Property<'a>) -> Option<&'a str> {
    prop.params
        .iter()
        .find(|p| p.key.as_str().eq_ignore_ascii_case("TZID"))
        .and_then(|p| p.val.as_ref())
        .map(|v| v.as_str())
}

/// Project a parsed `VEVENT` component onto the local [`Event`].
fn event_from_component(
    comp: &icalendar::parser::Component<'_>,
    href: &str,
) -> Result<Event, AgentError> {
    let uid = prop(comp, "UID")
        .map(|p| p.val.as_str().to_string())
        .ok_or_else(|| AgentError::AgentFailed("VEVENT missing UID".into()))?;
    let dt_start = prop(comp, "DTSTART")
        .and_then(|p| parse_dt(p.val.as_str(), tzid_of(p)))
        .ok_or_else(|| AgentError::AgentFailed("VEVENT missing DTSTART".into()))?;
    let dt_end = prop(comp, "DTEND").and_then(|p| parse_dt(p.val.as_str(), tzid_of(p)));
    let dt_end = dt_end.or_else(|| {
        prop(comp, "DURATION")
            .and_then(|p| parse_duration(p.val.as_str()))
            .map(|d| dt_start + d)
    });
    Ok(Event {
        uid,
        href: href.to_string(),
        summary: prop(comp, "SUMMARY")
            .map(|p| ical_unescape(p.val.as_str()))
            .unwrap_or_default(),
        dt_start,
        dt_end,
        description: prop(comp, "DESCRIPTION").map(|p| ical_unescape(p.val.as_str())),
        location: prop(comp, "LOCATION").map(|p| ical_unescape(p.val.as_str())),
        // Raw RRULE value, surfaced verbatim without expansion.
        rrule: prop(comp, "RRULE").map(|p| p.val.as_str().to_string()),
    })
}

/// Reverse the §3.3.11 escape sequence for TEXT values.
fn ical_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            _ => out.push(c),
        }
    }
    out
}

/// Parse an iCalendar `DTSTART` / `DTEND` value. Handles
/// - `YYYYMMDDTHHMMSSZ` (UTC) — RFC 5545 §3.3.5 date-time UTC
/// - `YYYYMMDDTHHMMSS` (floating; assumed UTC for v1) —
///   RFC 5545 §3.3.5 date-time with no `Z` and no `TZID`
/// - `YYYYMMDD` (date-only) — RFC 5545 §3.3.4 date
/// - `YYYYMMDDTHHMMSS` paired with a `TZID` parameter
///   (RFC 5545 §3.2.19). v1 resolves the timezone via
///   `chrono-tz` against the IANA tz database; an unknown
///   `TZID` is logged and ignored (the event is then silently
///   dropped by the caller because it has no `dt_start`).
///
/// `tzid` is the `TZID` parameter of the parsed property
/// (e.g. `Some("Europe/Paris")`). `None` falls through to the
/// bare-`raw` paths.
fn parse_dt(raw: &str, tzid: Option<&str>) -> Option<DateTime<Utc>> {
    // TZID-bound date-time (RFC 5545 §3.2.19 + §3.3.5). The
    // value is a floating local time in the named IANA
    // timezone; we resolve it to UTC via chrono-tz so the
    // LLM-facing JSON exposes a single canonical timestamp.
    if let Some(tzid) = tzid {
        if let Ok(tz) = tzid.parse::<chrono_tz::Tz>() {
            // Floating date-time first (no Z, no offset).
            let formats = ["%Y%m%dT%H%M%S", "%Y%m%dT%H%M"];
            for fmt in formats {
                if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(raw, fmt)
                    && let Some(local) = tz.from_local_datetime(&naive).earliest()
                {
                    return Some(local.with_timezone(&Utc));
                }
            }
            // Date-only fallback (RFC 5545 §3.3.4 with TZID,
            // uncommon but legal for all-day events).
            if let Ok(date) = chrono::NaiveDate::parse_from_str(raw, "%Y%m%d")
                && let Some(naive) = date.and_hms_opt(0, 0, 0)
                && let Some(local) = tz.from_local_datetime(&naive).earliest()
            {
                return Some(local.with_timezone(&Utc));
            }
            // Unknown local time (DST gap): surface as None so
            // the caller can decide. We deliberately do NOT
            // fall back to interpreting the value as UTC —
            // that would silently lie about the event's
            // absolute moment.
        }
        // Unknown TZID: drop the event (return None).
        // The caller logs the offending TZID so the operator
        // can spot a misconfigured server.
        return None;
    }
    // Bare UTC date-time.
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%SZ") {
        return Some(dt.and_utc());
    }
    // Floating date-time — v1 interprets as UTC, matching the
    // documented limitation in `Event::dt_start`.
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%S") {
        return Some(dt.and_utc());
    }
    // Date-only.
    if let Ok(d) = chrono::NaiveDate::parse_from_str(raw, "%Y%m%d") {
        return d.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc());
    }
    None
}

/// Parse an iCalendar `DURATION` value (RFC 5545 §3.3.6). v1
/// only supports the simple `PTnHnM` form; anything else is
/// ignored (the event is treated as a point-in-time without a
/// duration extension).
fn parse_duration(raw: &str) -> Option<chrono::Duration> {
    let s = raw.trim().strip_prefix('P')?;
    let mut days = 0i64;
    let mut total_secs = 0i64;
    let mut in_time = false;
    let mut num = String::new();
    for ch in s.chars() {
        match ch {
            'T' => in_time = true,
            '0'..='9' => num.push(ch),
            'D' => {
                days = num.parse().ok()?;
                num.clear();
            }
            'H' if in_time => {
                total_secs += num.parse::<i64>().ok()? * 3600;
                num.clear();
            }
            'M' if in_time => {
                total_secs += num.parse::<i64>().ok()? * 60;
                num.clear();
            }
            'S' if in_time => {
                total_secs += num.parse::<i64>().ok()?;
                num.clear();
            }
            'W' => {
                days = num.parse::<i64>().ok()? * 7;
                num.clear();
            }
            _ => return None,
        }
    }
    Some(chrono::Duration::days(days) + chrono::Duration::seconds(total_secs))
}

// ===========================================================================
// Wire-format XML builders
// ===========================================================================

/// Build the `PROPFIND` request body used by the probe endpoint
/// to discover the user's calendars. Asks for everything the
/// discovery chain (RFC 4791 §5.2, RFC 5397) needs in one
/// round-trip:
///
/// - `<D:displayname>`, `<D:resourcetype>`, `<CS:getctag>` —
///   the per-resource info we surface to the chat UI.
/// - `<C:calendar-home-set>` — only meaningful on a principal
///   (the user's calendar home URL); the probe uses it to walk
///   principal → calendar home → calendars when the caller
///   pasted a principal URL.
/// - `<D:principal-URL>` — used in reverse: if the caller
///   pasted a calendar home URL, this property on the
///   response lets us cross-check the caller's intent without
///   a second round-trip.
///
/// Including all four in one request keeps the discovery
/// chain at one network call when the caller is happy with a
/// calendar home URL and only two when they paste a principal
/// URL.
pub fn build_propfind_body() -> String {
    r#"<?xml version="1.0" encoding="utf-8" ?>
<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/">
  <D:prop>
    <D:displayname/>
    <D:resourcetype/>
    <CS:getctag/>
    <C:calendar-home-set/>
    <D:principal-URL/>
  </D:prop>
</D:propfind>
"#
    .to_string()
}

/// Build the `REPORT calendar-query` body used by
/// `caldav_list_events`.
pub fn build_calendar_query_body(start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    let start = start.format("%Y%m%dT%H%M%SZ");
    let end = end.format("%Y%m%dT%H%M%SZ");
    format!(
        r#"<?xml version="1.0" encoding="utf-8" ?>
<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">
  <D:prop>
    <D:getetag/>
    <C:calendar-data>
      <C:expand start="{start}" end="{end}"/>
    </C:calendar-data>
  </D:prop>
  <C:filter>
    <C:comp-filter name="VCALENDAR">
      <C:comp-filter name="VEVENT">
        <C:time-range start="{start}" end="{end}"/>
      </C:comp-filter>
    </C:comp-filter>
  </C:filter>
</C:calendar-query>
"#
    )
}

/// Extract every `VEVENT` from a `REPORT calendar-query`
/// `multistatus` body. The XML embeds the full iCalendar
/// payload inside `<C:calendar-data>…</C:calendar-data>` for
/// each matching event.
pub fn extract_events_from_multistatus(
    xml: &str,
    calendar_url: &Url,
) -> Result<Vec<Event>, AgentError> {
    let mut events = Vec::new();
    for record in walk_multistatus(xml, calendar_url).responses {
        // The server may return multiple VEVENTs in one
        // `calendar-data` blob (e.g. expanded via `<C:expand>`);
        // parse the whole VCALENDAR and walk the components.
        // Events missing UID / DTSTART are skipped, matching the
        // historical permissive behaviour.
        if let Some(ical) = record.calendar_data {
            events.extend(parse_vevents(&ical, &record.href));
        }
    }
    Ok(events)
}

// ===========================================================================
// Sub-modules (LLM-callable agents).
// ===========================================================================
//
// Each submodule implements one `Agent` trait; the static
// factory table in `agents.rs` registers all five of them.
// `caldav_list_calendars` is NOT registered — it stays a
// setup-only HTTP endpoint (see the plan's "Forbidden
// operations" note in `docs/integrations/caldav.md`).

pub mod create_event;
pub mod delete_event;
pub mod get_event;
pub mod list_events;
pub mod update_event;

#[cfg(test)]
mod tests;

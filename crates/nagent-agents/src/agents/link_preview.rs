//! `link_preview` agent: fetch a URL and return only its Open
//! Graph / Twitter-card metadata (`title`, `description`,
//! `image_url`, `site_name`) instead of the full page text.
//!
//! Registered when the `web-agent` cargo feature is enabled. It
//! exists so the LLM (and the chat UI's unfurl card) can render a
//! one-line preview of a pasted link without paying for a full
//! `web_fetch` GET + clean-text pass.
//!
//! ## Sandbox
//!
//! Same egress hardening as `web_fetch` (plan B5: "reuses the
//! `web_fetch` egress client"): the shared `EgressClient` runs
//! the SSRF pre-flight (scheme allow-list, hostname allow-list,
//! DNS-rebinding mitigation, private/loopback IP block) on every
//! call, and the response body is capped at 256 KiB — Open Graph
//! meta lives in `<head>`, so reading the first slice of the
//! document is enough and a multi-megabyte page never enters
//! memory.
//!
//! ## Confirmation
//!
//! Identical policy to `web_fetch`: hosts in
//! `WEB_FETCH_ALLOWLIST` run without a card; any other host
//! requires an explicit user confirmation in chat.

use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};

use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::egress::host_matches_allowlist;
use crate::{EgressClient, EgressConfig, EgressError, WebFetchAgentConfig};

/// Byte budget for one preview fetch. Open Graph / Twitter meta
/// tags live in `<head>`, so the first 256 KiB of the document
/// is always enough; the cap keeps a huge page from entering
/// memory just to render a card.
const PREVIEW_BUDGET: usize = 256 * 1024;

/// How many bytes of the body the meta scanner walks. `<head>`
/// closes well before this on any real page; the bound keeps the
/// scanner O(n) on pathological inputs.
const SCAN_WINDOW: usize = 128 * 1024;

/// Field-level caps so a hostile page cannot push megabytes of
/// meta text into the LLM context / the chat card.
const MAX_TITLE: usize = 300;
const MAX_DESCRIPTION: usize = 600;
const MAX_SITE_NAME: usize = 120;

/// The extracted preview, serialised into the tool result.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LinkPreview {
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub title: String,
    pub description: String,
    /// Absolute URL of `og:image` / `twitter:image` (relative
    /// values resolved against `final_url`).
    pub image_url: String,
    pub site_name: String,
}

/// Build of the `link_preview` agent.
#[derive(Clone)]
pub struct LinkPreviewAgent {
    cfg: WebFetchAgentConfig,
    egress: EgressClient,
}

impl std::fmt::Debug for LinkPreviewAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkPreviewAgent")
            .field("cfg", &self.cfg)
            .field("egress", &"<EgressClient>")
            .finish()
    }
}

impl LinkPreviewAgent {
    pub fn new(cfg: WebFetchAgentConfig) -> Self {
        let egress = EgressClient::new(egress_config_for(&cfg));
        Self { cfg, egress }
    }

    /// Construct on top of the shared `reqwest::Client` pool
    /// (same policy class as `web_fetch` — the strict pool).
    pub fn with_pool(http: reqwest::Client, cfg: WebFetchAgentConfig) -> Self {
        let egress = EgressClient::from_shared_client(http, egress_config_for(&cfg));
        Self { cfg, egress }
    }
}

/// Build the [`EgressConfig`] from the shared web-fetch config.
/// `link_preview` deliberately rides on `WebFetchAgentConfig` so
/// operators tune one knob set (`WEB_FETCH_*`) for both agents.
fn egress_config_for(cfg: &WebFetchAgentConfig) -> EgressConfig {
    EgressConfig {
        timeout_ms: cfg.timeout_ms,
        allow_public: cfg.allow_public,
        allowlist: cfg.allowlist.clone(),
        max_bytes: cfg.max_bytes,
        user_agent: "nagent-link-preview/0.1 (+https://github.com/nagent/nagent)".into(),
    }
}

#[async_trait]
impl Agent for LinkPreviewAgent {
    fn name(&self) -> &str {
        "link_preview"
    }

    fn description(&self) -> &str {
        "Fetch a URL and return only its link-preview metadata: Open Graph / Twitter card \
         `title`, `description`, `image_url`, `site_name` (plus the final URL after \
         redirects). Use this instead of `web_fetch` when the user pastes a link and you \
         only need a one-line summary of the page, not its full text. Pass `url` \
         (required, http/https)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "Absolute URL to preview (http or https). Same network policy as `web_fetch`: the host must be in the operator's allow-list or publicly reachable when public egress is enabled."
                }
            },
            "required": ["url"],
            "additionalProperties": false,
        })
    }

    /// Same gate as `web_fetch`: allow-listed hosts run without a
    /// card, everything else needs an explicit user confirmation.
    fn requires_confirmation(&self, _ctx: &UserContext, args: &Value) -> ConfirmationDecision {
        let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let Ok(parsed) = url::Url::parse(url) else {
            return ConfirmationDecision::NeedsConfirmation {
                reason: "malformed URL".into(),
            };
        };
        let host = parsed.host_str().unwrap_or("");
        if host_matches_allowlist(host, &self.cfg.allowlist) {
            ConfirmationDecision::Allow
        } else {
            ConfirmationDecision::NeedsConfirmation {
                reason: format!(
                    "`link_preview` was called for a URL whose host ({host}) is not in \
                     `WEB_FETCH_ALLOWLIST`. Ask the user to confirm in chat before the \
                     fetch runs; once they confirm, call `link_preview` again on the next \
                     turn."
                ),
            }
        }
    }

    fn untrusted_output(&self) -> bool {
        // The returned metadata is remote page content — the tool
        // loop wraps it in the untrusted-input fence.
        true
    }

    async fn invoke(&self, _ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let url = args
            .as_object()
            .and_then(|o| o.get("url").and_then(|v| v.as_str()))
            .ok_or_else(|| AgentError::InvalidArguments("`url` (string) is required".into()))?
            .to_string();
        let parsed = url::Url::parse(&url)
            .map_err(|e| AgentError::InvalidArguments(format!("url parse: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(AgentError::InvalidArguments(format!(
                "unsupported scheme `{}` (only http and https are accepted)",
                parsed.scheme()
            )));
        }
        // SSRF pre-flight — same mapping as `web_fetch`.
        if let Err(e) = self.egress.validate(&url).await {
            return Err(match e {
                EgressError::Scheme(s) => {
                    AgentError::InvalidArguments(format!("unsupported scheme `{s}`"))
                }
                EgressError::NoHost => AgentError::InvalidArguments("url has no host".into()),
                EgressError::NotInAllowlist { host } => AgentError::SandboxDenied(format!(
                    "host `{host}` is not in WEB_FETCH_ALLOWLIST"
                )),
                EgressError::DisallowedAddress { host, addr } => AgentError::SandboxDenied(
                    format!("host `{host}` resolves to a disallowed address ({addr})"),
                ),
                EgressError::Dns(msg) => AgentError::AgentFailed(format!("dns resolve: {msg}")),
                EgressError::Upstream { status, body } => AgentError::Upstream { status, body },
                other => AgentError::AgentFailed(other.to_string()),
            });
        }

        let budget = PREVIEW_BUDGET.min(self.cfg.max_bytes).max(1024);
        let timeout = Duration::from_millis(self.cfg.timeout_ms.max(1_000));
        let (status, final_url, content_type, bytes) = match self
            .egress
            .get_stream(parsed.as_str(), Some(budget), Some(timeout))
            .await
        {
            Ok(fetched) => fetched,
            Err(EgressError::ResponseExceeded { .. }) => {
                // The head slice is what we need — retry once
                // with the same small budget is pointless, so
                // surface the cap; the scanner would have
                // stopped at SCAN_WINDOW anyway.
                return Err(AgentError::AgentFailed(format!(
                    "response exceeded max_bytes={budget} (server cap)"
                )));
            }
            Err(EgressError::Upstream { status, body }) => {
                return Err(AgentError::Upstream { status, body })
            }
            Err(EgressError::Transport(msg)) => {
                return Err(AgentError::AgentFailed(format!(
                    "connect/read failed: {msg}"
                )))
            }
            Err(other) => return Err(AgentError::AgentFailed(other.to_string())),
        };

        let text = String::from_utf8_lossy(&bytes);
        let looks_html = content_type.to_ascii_lowercase().contains("html")
            || text.trim_start().starts_with('<');
        let mut preview = if looks_html {
            extract_link_preview(&text, &final_url)
        } else {
            LinkPreview::default()
        };
        preview.url = parsed.to_string();
        preview.final_url = final_url;
        preview.status = status;
        Ok(serde_json::to_string(&preview).expect("json encode"))
    }
}

// ---- HTML meta extraction -------------------------------------------------
//
// Dependency-free scanner over the first SCAN_WINDOW bytes. It
// collects every `<meta …>` tag's attributes plus the `<title>`
// text, then applies the Open Graph → Twitter → plain-HTML
// precedence chain. Not a full HTML5 parser — enough for the
// card, same posture as `web_fetch`'s text heuristic.

/// Extract the preview fields from an HTML document. `base_url`
/// resolves relative `content` values (notably `og:image`).
pub fn extract_link_preview(html: &str, base_url: &str) -> LinkPreview {
    let window = &html[..html.len().min(SCAN_WINDOW)];
    let lower = window.to_ascii_lowercase();

    let mut og: Vec<(String, String)> = Vec::new(); // (property, content)
    let mut twitter: Vec<(String, String)> = Vec::new(); // (name, content)
    let mut description: Option<String> = None;
    let mut title_tag: Option<String> = None;

    let mut i = 0usize;
    let bytes = window.as_bytes();
    let lower_bytes = lower.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let end = match lower_bytes[i..].iter().position(|&b| b == b'>') {
            Some(p) => i + p,
            None => break,
        };
        let raw = &window[i + 1..end];
        let lower_raw = &lower[i + 1..end];
        let tag_name_end = lower_raw
            .trim_start()
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .unwrap_or(lower_raw.trim_start().len());
        let tag = lower_raw.trim_start()[..tag_name_end].trim();
        match tag {
            "meta" => {
                let property = attr_value(raw, "property")
                    .or_else(|| attr_value(raw, "name"))
                    .map(|s| s.to_ascii_lowercase());
                let content = attr_value(raw, "content").unwrap_or("");
                match property.as_deref() {
                    Some(p) if p.starts_with("og:") => {
                        og.push((p.to_string(), decode_entities(content)))
                    }
                    Some(p) if p.starts_with("twitter:") => {
                        twitter.push((p.to_string(), decode_entities(content)))
                    }
                    Some("description") if description.is_none() => {
                        description = Some(decode_entities(content));
                    }
                    _ => {}
                }
            }
            "title" if title_tag.is_none() => {
                // `pos` is relative to `end` (the `>` of the
                // `<title>` tag), so the `<` of `</title` sits
                // at `end + pos`; the title text is the slice
                // strictly between the two tags.
                if let Some(pos) = lower[end..].find("</title") {
                    title_tag = Some(decode_entities(window[end + 1..end + pos].trim()));
                    i = end + pos;
                    continue;
                }
            }
            _ => {}
        }
        i = end + 1;
    }

    let pick = |pairs: &[(String, String)], key: &str| -> Option<String> {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let title = pick(&og, "og:title")
        .or_else(|| pick(&twitter, "twitter:title"))
        .or(title_tag)
        .unwrap_or_default();
    let description = pick(&og, "og:description")
        .or_else(|| pick(&twitter, "twitter:description"))
        .or(description)
        .unwrap_or_default();
    let image = pick(&og, "og:image").or_else(|| pick(&twitter, "twitter:image"));
    let image_url = image
        .map(|img| resolve_url(&img, base_url))
        .unwrap_or_default();
    let site_name = pick(&og, "og:site_name")
        .or_else(|| pick(&twitter, "twitter:site"))
        .unwrap_or_default();

    LinkPreview {
        url: String::new(),
        final_url: base_url.to_string(),
        status: 0,
        title: truncate_chars(&title, MAX_TITLE),
        description: truncate_chars(&description, MAX_DESCRIPTION),
        image_url,
        site_name: truncate_chars(&site_name, MAX_SITE_NAME),
    }
}

/// Read one attribute value out of a raw tag body (`raw` is the
/// text between `<` and `>`). Handles double-quoted, single-quoted,
/// and bareword values. Case-insensitive on the attribute name.
fn attr_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    let lower = tag.to_ascii_lowercase();
    let pos = lower.find(&needle)?;
    let after = &tag[pos + needle.len()..];
    let bytes = after.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let quote = bytes[0];
    if quote == b'"' || quote == b'\'' {
        let rest = &after[1..];
        let end = rest.find(quote as char)?;
        Some(&rest[..end])
    } else {
        let end = after
            .find(|c: char| c.is_whitespace() || c == '>')
            .unwrap_or(after.len());
        Some(&after[..end])
    }
}

/// Resolve a possibly-relative URL against `base`. Falls back to
/// the input unchanged when parsing fails.
fn resolve_url(href: &str, base: &str) -> String {
    match url::Url::parse(base) {
        Ok(b) => b
            .join(href)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| href.to_string()),
        Err(_) => href.to_string(),
    }
}

/// Decode the small set of named + numeric HTML entities that
/// appear inside meta `content` values. Unknown entities are
/// left as-is.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos + 1..];
        let semi = match rest.find(';') {
            Some(p) if p <= 10 => p,
            _ => {
                out.push('&');
                continue;
            }
        };
        let entity = &rest[..semi];
        let decoded = match entity {
            "amp" => Some("&".to_string()),
            "lt" => Some("<".to_string()),
            "gt" => Some(">".to_string()),
            "quot" => Some("\"".to_string()),
            "apos" => Some("'".to_string()),
            "nbsp" => Some("\u{00a0}".to_string()),
            _ => {
                if let Some(num) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(num, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                } else if let Some(num) = entity.strip_prefix('#') {
                    num.parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(d) => {
                out.push_str(&d);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
                rest = &rest[semi + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Truncate at a char boundary so a multi-byte code point is
/// never split.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut end = max_chars;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push('…');
    out
}

// ---- Tests ---------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::UserContext;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn extracts_open_graph_meta() {
        let html = r#"<!doctype html><html><head>
<title>Fallback title</title>
<meta property="og:title" content="Example Article"/>
<meta property="og:description" content="An example page about things."/>
<meta property="og:image" content="/img/cover.png"/>
<meta property="og:site_name" content="Example"/>
<meta name="twitter:card" content="summary_large_image"/>
</head><body>body</body></html>"#;
        let p = extract_link_preview(html, "https://example.com/post/1");
        assert_eq!(p.title, "Example Article");
        assert_eq!(p.description, "An example page about things.");
        assert_eq!(p.image_url, "https://example.com/img/cover.png");
        assert_eq!(p.site_name, "Example");
    }

    #[test]
    fn twitter_card_fills_missing_og_fields() {
        let html = r#"<html><head>
<meta name="twitter:title" content="Tweet card title"/>
<meta name="twitter:description" content="Tweet card description"/>
<meta name="twitter:image" content="https://cdn.example.com/img.png"/>
<meta name="twitter:site" content="@example"/>
</head></html>"#;
        let p = extract_link_preview(html, "https://example.com/");
        assert_eq!(p.title, "Tweet card title");
        assert_eq!(p.description, "Tweet card description");
        assert_eq!(p.image_url, "https://cdn.example.com/img.png");
        assert_eq!(p.site_name, "@example");
    }

    #[test]
    fn falls_back_to_title_and_description_meta() {
        let html = r#"<html><head>
<title>Plain page</title>
<meta name="description" content="Plain description"/>
</head></html>"#;
        let p = extract_link_preview(html, "https://example.com/");
        assert_eq!(p.title, "Plain page");
        assert_eq!(p.description, "Plain description");
        assert!(p.image_url.is_empty());
    }

    #[test]
    fn og_wins_over_twitter_and_title() {
        let html = r#"<html><head>
<title>Title tag</title>
<meta name="twitter:title" content="Twitter title"/>
<meta property="og:title" content="OG title"/>
</head></html>"#;
        let p = extract_link_preview(html, "https://example.com/");
        assert_eq!(p.title, "OG title");
    }

    #[test]
    fn decodes_entities_in_meta_content() {
        let html = r#"<html><head>
<meta property="og:title" content="Tom &amp; Jerry &quot;cartoon&quot; &#8212; 100%"/>
</head></html>"#;
        let p = extract_link_preview(html, "https://example.com/");
        assert_eq!(p.title, "Tom & Jerry \"cartoon\" — 100%");
    }

    #[test]
    fn single_quoted_attributes_are_read() {
        let html =
            r#"<html><head><meta property='og:title' content='Single quoted'/></head></html>"#;
        let p = extract_link_preview(html, "https://example.com/");
        assert_eq!(p.title, "Single quoted");
    }

    #[test]
    fn truncates_long_fields_on_char_boundary() {
        let long = "héllo".repeat(200); // é is 2 bytes
        let html =
            format!("<html><head><meta property=\"og:title\" content=\"{long}\"/></head></html>");
        let p = extract_link_preview(&html, "https://example.com/");
        assert!(p.title.chars().count() <= MAX_TITLE + 1);
        assert!(p.title.ends_with('…'));
    }

    #[test]
    fn rejects_invalid_args() {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        let agent = LinkPreviewAgent::new(WebFetchAgentConfig::default());
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        );
        let err = rt.block_on(agent.invoke(&ctx, json!({}))).unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
        let err = rt
            .block_on(agent.invoke(&ctx, json!({"url": "ftp://example.com/"})))
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn rejects_sandbox_denied_host() {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        let agent = LinkPreviewAgent::new(WebFetchAgentConfig::default());
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        );
        let err = rt
            .block_on(agent.invoke(&ctx, json!({"url": "http://10.0.0.1/"})))
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)));
    }

    #[test]
    fn confirmation_follows_the_web_fetch_allowlist() {
        let cfg = WebFetchAgentConfig {
            allowlist: vec!["allowed.example".into()],
            ..WebFetchAgentConfig::default()
        };
        let agent = LinkPreviewAgent::new(cfg);
        let ctx = UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        );
        let ok = agent.requires_confirmation(&ctx, &json!({"url": "https://allowed.example/x"}));
        assert!(ok.is_allowed());
        let gated = agent.requires_confirmation(&ctx, &json!({"url": "https://evil.com/"}));
        assert!(matches!(
            gated,
            ConfirmationDecision::NeedsConfirmation { .. }
        ));
    }

    #[test]
    fn resolve_url_handles_relative_and_absolute() {
        assert_eq!(
            resolve_url("/a/b.png", "https://example.com/x/y"),
            "https://example.com/a/b.png"
        );
        assert_eq!(
            resolve_url("c.png", "https://example.com/x/y"),
            "https://example.com/x/c.png"
        );
        assert_eq!(
            resolve_url("https://cdn.example.com/i.png", "https://example.com/"),
            "https://cdn.example.com/i.png"
        );
    }
}

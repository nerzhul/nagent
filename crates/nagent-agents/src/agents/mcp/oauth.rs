//! Shared OAuth token-refresh core for the `mcp_*` family.
//!
//! One implementation of the `grant_type=refresh_token` round-trip,
//! used by both callers that need it:
//!
//! - [`super::agent`]'s invoke-time refresh (`force_refresh_oauth`),
//!   which reads / writes the tokens through `UserContext`
//!   (`secret` / `update_secret`) so the agents crate never touches
//!   the vault directly.
//! - The server's registration-time refresh
//!   (`nagent-server/src/mcp/mod.rs`), which reads / writes the same
//!   fields straight from the credentials vault because registration
//!   happens before any `UserContext` exists (boot, lazy chat-time
//!   re-registration, CRUD routes). Without it, an expired vault
//!   token makes `initialize` fail with `AuthRequired` and the server
//!   registers zero agents while the cached probe client keeps working.
//!
//! This module owns only the transport: egress validation of the
//! token endpoint, the form POST (Basic auth for confidential clients,
//! `client_id` in the body for RFC 7591 public clients — never in the
//! URL), response parsing and expiry computation. Persistence stays
//! with the caller. Secrets never appear in error strings (AGENTS.md
//! §6).

use secrecy::{ExposeSecret, SecretString};

use crate::agents::AgentError;
use crate::config::McpAgentConfig;

/// One successful refresh round-trip.
#[derive(Debug, Clone)]
pub struct RefreshedOAuthTokens {
    pub access_token: SecretString,
    /// Rotated refresh token, when the AS issues one.
    pub refresh_token: Option<SecretString>,
    /// Absolute expiry computed from `expires_in` (default 3600 s,
    /// floored at 60 s).
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// `true` when an RFC 3339 `token_expires_at` value is within
/// `within_secs` of now (or already passed, or unparseable is treated
/// as "do not proactively refresh" — the reactive 401 path still
/// covers it). Shared by the invoke-time proactive check and the
/// registration-time one so both compute the same boundary.
pub fn token_expires_within(expires_raw: &str, within_secs: i64) -> bool {
    match chrono::DateTime::parse_from_rfc3339(expires_raw) {
        Ok(expires) => expires <= chrono::Utc::now() + chrono::Duration::seconds(within_secs),
        Err(_) => false,
    }
}

/// Perform one `grant_type=refresh_token` round-trip against
/// `token_endpoint` and return the rotated tokens. `server_url` is
/// only used to widen the egress allowlist with the server's own host
/// (the token endpoint was vetted at `/start` time; it is re-validated
/// here anyway because vault rows are user-editable in theory).
pub async fn refresh_oauth_tokens(
    refresh_token: &SecretString,
    token_endpoint: &str,
    client_id: Option<&SecretString>,
    client_secret: Option<&SecretString>,
    server_url: &str,
    cfg: &McpAgentConfig,
) -> Result<RefreshedOAuthTokens, AgentError> {
    let mut allowlist = cfg.allowlist.clone();
    if let Ok(u) = reqwest::Url::parse(server_url)
        && let Some(host) = u.host_str()
    {
        allowlist.push(host.to_string());
    }
    // The shared client below is only used by `EgressClient::validate`
    // (DNS + IP pre-flight), but it is still built through the shared
    // `rest` seam so the construction defaults stay in one place
    // (plan P1-7 workstream A).
    let validate_http = nagent_support::rest::client(&nagent_support::rest::RestConfig {
        connect_timeout_ms: cfg.connect_timeout_ms,
        user_agent: "nagent-mcp".to_string(),
        ..nagent_support::rest::RestConfig::default()
    })
    .map_err(|e| AgentError::AgentFailed(format!("mcp oauth validate client: {e}")))?;
    let egress = nagent_support::egress::EgressClient::from_shared_client(
        validate_http,
        nagent_support::egress::EgressConfig::new(
            cfg.connect_timeout_ms,
            cfg.allow_public,
            allowlist.clone(),
            cfg.max_schema_bytes.max(1024),
            "nagent-mcp".to_string(),
        ),
    );
    egress.validate(token_endpoint).await.map_err(|e| {
        AgentError::AgentFailed(format!("mcp oauth: token endpoint refused by egress: {e}"))
    })?;

    let http = super::client::build_http_client(
        std::time::Duration::from_millis(cfg.connect_timeout_ms),
        &allowlist,
        cfg.allow_public,
        "nagent-mcp",
    );
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.expose_secret().to_string()),
    ];
    if let Some(cid) = client_id {
        form.push(("client_id", cid.expose_secret().to_string()));
    }
    let req = http.post(token_endpoint).form(&form);
    // RFC 7591 public clients use `token_endpoint_auth_method: "none"`
    // (client_id in the body); confidential clients authenticate with
    // HTTP Basic. Never put the secret in the URL or the form.
    let req = match client_secret {
        Some(sec) => req.basic_auth(
            client_id
                .map(|c| c.expose_secret().to_string())
                .unwrap_or_default(),
            Some(sec.expose_secret()),
        ),
        None => req,
    };
    let resp = req
        .send()
        .await
        .map_err(|e| AgentError::AgentFailed(format!("mcp oauth refresh transport: {e}")))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| AgentError::AgentFailed(format!("mcp oauth refresh read: {e}")))?;
    if !status.is_success() {
        return Err(AgentError::AgentFailed(format!(
            "mcp oauth refresh rejected with HTTP {status}"
        )));
    }
    let parsed: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| AgentError::AgentFailed(format!("mcp oauth refresh parse: {e}")))?;
    let Some(access) = parsed.get("access_token").and_then(|v| v.as_str()) else {
        return Err(AgentError::AgentFailed(
            "mcp oauth refresh: response missing access_token".into(),
        ));
    };
    let new_refresh = parsed
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| SecretString::from(s.to_string()));
    let expires_in = parsed
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600)
        .max(60);
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(expires_in);
    Ok(RefreshedOAuthTokens {
        access_token: SecretString::from(access.to_string()),
        refresh_token: new_refresh,
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_expires_within_boundary() {
        let now = chrono::Utc::now();
        let in_30s = (now + chrono::Duration::seconds(30)).to_rfc3339();
        let in_120s = (now + chrono::Duration::seconds(120)).to_rfc3339();
        let past = (now - chrono::Duration::seconds(5)).to_rfc3339();
        assert!(token_expires_within(&in_30s, 60));
        assert!(token_expires_within(&past, 60));
        assert!(!token_expires_within(&in_120s, 60));
        assert!(!token_expires_within("not-a-date", 60));
        assert!(!token_expires_within("", 60));
    }
}

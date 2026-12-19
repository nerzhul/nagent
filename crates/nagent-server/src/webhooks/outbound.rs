//! Outbound webhook dispatcher (X13).
//!
//! The inbound side (`routes`, `bindings`, `drain`) answers deliveries
//! from providers; this module is the OUTGOING half: when a run
//! finishes, the dispatcher fans the event out to the user's enabled
//! `outbound_webhooks` targets (Slack, Discord, ntfy, …).
//!
//! Hardening posture (all inherited from the shared egress client):
//!
//! - **Fail-closed delivery**: no dispatcher is built when
//!   `[outbound_webhooks].enabled = false`, and `dispatch` refuses to
//!   fan out while the operator allowlist is empty — a target can
//!   never receive an event until the operator names its host.
//! - **SSRF pre-flight + allowlist + circuit breaker**: every delivery
//!   goes through [`nagent_support::egress::EgressClient`] (validate →
//!   breaker → request), so a target cannot be used to pivot into
//!   private ranges and a dead target stops being retried per host.
//! - **Bounded retry**: at most `max_retries` attempts, `retry_backoff_ms`
//!   apart. Delivery is fire-and-forget: the run lifecycle never waits
//!   on a webhook, and failures are logged + audited, never surfaced.
//! - **No credential in payloads or audit rows** (AGENTS.md §6): the
//!   event carries run id / blueprint / status / source only; the
//!   audit row carries the target NAME (never the URL) and the outcome;
//!   the HMAC secret is sealed at rest (AES-256-GCM with the vault
//!   key) and decrypted in memory only.
//!
//! The signature header mirrors GitHub's convention
//! (`X-Nagent-Signature-256: sha256=<hex>`), computed with the same
//! hand-rolled RFC 2104 helper the inbound verifier uses
//! ([`crate::webhooks::verify`]).

use std::sync::Arc;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use nagent_db::{NewAuthEvent, OutboundWebhookRow};
use nagent_support::egress::EgressClient;

use crate::config::OutboundWebhooksConfig;
use crate::credentials::crypto::CryptoError;
use crate::credentials::{CredentialsKey, EncryptedSecret, decrypt, encrypt};
use crate::webhooks::verify::hmac_sha256_hex;

/// Event payload sent to outbound targets. Never carries credentials,
/// full content or secrets (AGENTS.md §6): the `data` object is
/// event-specific and deliberately minimal.
#[derive(Debug, Clone, Serialize)]
pub struct OutboundEvent {
    /// Event name — `"run.finished"` in v1.
    pub event: String,
    /// RFC 3339 timestamp.
    pub timestamp: String,
    /// Owning user (the dispatcher's scoping key).
    pub user_id: String,
    /// Event-specific payload, capped + redacted by the caller.
    pub data: serde_json::Value,
}

/// The sealed HMAC secret as stored in the `outbound_webhooks` column:
/// AES-256-GCM output, hex-encoded, with the 12-byte nonce. The
/// plaintext never reaches the DB (AGENTS.md §6).
#[derive(Debug, Serialize, Deserialize)]
struct SealedSecret {
    nonce: String,
    ciphertext: String,
}

/// Seal an HMAC secret with the vault key into the column's JSON
/// format. Used by the create route; the dispatcher only opens.
pub(crate) fn seal_hmac_secret(
    key: &CredentialsKey,
    plaintext: &str,
) -> Result<String, CryptoError> {
    let sealed = encrypt(key, plaintext)?;
    serde_json::to_string(&SealedSecret {
        nonce: hex::encode(sealed.nonce),
        ciphertext: hex::encode(sealed.ciphertext),
    })
    .map_err(|_| CryptoError::DecryptFailed)
}

/// Open a sealed HMAC secret from the column's JSON format. Returns a
/// zeroizing [`SecretString`]; the plaintext is only ever used as HMAC
/// input and never formatted into an error, log or audit row.
pub(crate) fn open_hmac_secret(
    key: &CredentialsKey,
    sealed_json: &str,
) -> Result<SecretString, CryptoError> {
    let parsed: SealedSecret =
        serde_json::from_str(sealed_json).map_err(|_| CryptoError::DecryptFailed)?;
    let nonce = hex::decode(parsed.nonce).map_err(|_| CryptoError::DecryptFailed)?;
    let ciphertext = hex::decode(parsed.ciphertext).map_err(|_| CryptoError::DecryptFailed)?;
    decrypt(key, &EncryptedSecret::from_parts(nonce, ciphertext))
}

/// Dispatcher: fans events out to all enabled targets for a user.
/// Cheap to clone (every handle is `Arc`-backed); built once at boot
/// with the blueprints state and `None` on it when the subsystem is
/// off.
pub struct OutboundDispatcher {
    store: nagent_db::Db,
    cfg: OutboundWebhooksConfig,
    egress: EgressClient,
    key: Arc<CredentialsKey>,
}

impl std::fmt::Debug for OutboundDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundDispatcher")
            .field("cfg", &self.cfg)
            .field("egress", &self.egress)
            .finish_non_exhaustive()
    }
}

impl OutboundDispatcher {
    pub fn new(
        store: nagent_db::Db,
        cfg: OutboundWebhooksConfig,
        key: Arc<CredentialsKey>,
    ) -> Self {
        // Public IPs stay blocked unless the hostname is allowlisted:
        // the egress client skips its IP pre-resolution check only for
        // allowlisted hosts, so an empty allowlist delivers nothing
        // (fail-closed) and a listed host (webhook.site, an internal
        // ntfy, …) is the operator's explicit opt-in.
        let egress_cfg = nagent_support::egress::EgressConfig::new(
            cfg.timeout_secs.saturating_mul(1000).max(1000),
            false,
            cfg.allowlist.clone(),
            cfg.max_response_bytes,
            "nagent-outbound-webhook/1.0".to_string(),
        );
        Self {
            store,
            cfg,
            egress: EgressClient::new(egress_cfg),
            key,
        }
    }

    /// Dispatch an event to all enabled targets for `user_id`.
    /// Fire-and-forget: spawns a background task, never blocks the
    /// caller (the run lifecycle must not wait on a webhook).
    pub fn dispatch(&self, user_id: Uuid, event: OutboundEvent) {
        if !self.cfg.enabled {
            return;
        }
        if self.cfg.allowlist.is_empty() {
            // Fail-closed: no operator allowlist → no delivery at all.
            return;
        }
        let store = self.store.clone();
        let cfg = self.cfg.clone();
        let egress = self.egress.clone();
        let key = self.key.clone();
        tokio::spawn(async move {
            let targets = match store
                .for_user(user_id)
                .outbound_webhooks()
                .list_enabled()
                .await
            {
                Ok(targets) => targets,
                Err(e) => {
                    tracing::warn!(user_id = %user_id, error = %e, "outbound webhook target lookup failed");
                    return;
                }
            };
            for target in targets {
                if !target_matches_event(&target, &event.event) {
                    continue;
                }
                deliver_with_retry(&store, &egress, &cfg, &target, &event, &key).await;
            }
        });
    }
}

/// True when the target subscribes to `event` (exact match or the
/// `*` wildcard). A malformed `events` column falls back to the
/// default `["run.finished"]` — the row predates the event or was
/// hand-edited; the fallback keeps the default event flowing instead
/// of silently dropping every delivery.
fn target_matches_event(target: &OutboundWebhookRow, event: &str) -> bool {
    let events: Vec<String> =
        serde_json::from_str(&target.events).unwrap_or_else(|_| vec!["run.finished".to_string()]);
    events.iter().any(|e| e == event || e == "*")
}

/// Bounded retry: at most `cfg.max_retries` extra attempts,
/// `cfg.retry_backoff_ms` apart. Outcomes are audited (target name +
/// kind only — never the URL, the secret or the payload, AGENTS.md
/// §6) and the failure reason is logged truncated.
async fn deliver_with_retry(
    store: &nagent_db::Db,
    egress: &EgressClient,
    cfg: &OutboundWebhooksConfig,
    target: &OutboundWebhookRow,
    event: &OutboundEvent,
    key: &CredentialsKey,
) {
    let body = serde_json::to_vec(event).unwrap_or_default();
    let mut attempt = 0u32;
    loop {
        match deliver_once(egress, target, &body, key).await {
            Ok(()) => {
                audit_delivery(store, target, &event.event, "ok");
                return;
            }
            Err(reason) => {
                attempt += 1;
                if attempt > cfg.max_retries {
                    audit_delivery(store, target, &event.event, "failed");
                    tracing::warn!(
                        target = %target.name,
                        event = %event.event,
                        reason = %truncate_reason(&reason),
                        "outbound webhook delivery failed"
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_millis(cfg.retry_backoff_ms)).await;
            }
        }
    }
}

/// One delivery attempt: SSRF pre-flight + allowlist check, optional
/// HMAC signature, POST through the egress client. The error string is
/// a redaction-safe reason (egress errors carry hosts / statuses,
/// never credentials); it is logged truncated, never audited.
async fn deliver_once(
    egress: &EgressClient,
    target: &OutboundWebhookRow,
    body: &[u8],
    key: &CredentialsKey,
) -> Result<(), String> {
    egress
        .validate(&target.url)
        .await
        .map_err(|e| e.to_string())?;

    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];

    // Optional HMAC signature — sealed at rest, opened in memory only.
    if let Some(sealed) = &target.hmac_secret {
        let secret = open_hmac_secret(key, sealed).map_err(|_| "hmac secret undecryptable")?;
        let sig = hmac_sha256_hex(secret.expose_secret().as_bytes(), body);
        headers.push((
            "X-Nagent-Signature-256".to_string(),
            format!("sha256={sig}"),
        ));
    }

    // POST via the egress client (validate → breaker → request). A
    // non-2xx target response surfaces as `EgressError::Upstream`
    // inside `post`, so the success path only returns `Ok`.
    egress
        .post(&target.url, &headers, body)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Audit row for one delivery outcome: `kind =
/// "outbound_webhook_<outcome>"`, `target_service` = the target NAME.
/// The URL, the secret and the payload never reach the audit trail
/// (AGENTS.md §6).
fn audit_delivery(store: &nagent_db::Db, target: &OutboundWebhookRow, event: &str, outcome: &str) {
    tracing::debug!(
        target = %target.name,
        event = %event,
        outcome = %outcome,
        "outbound webhook delivery"
    );
    store.admin().events.record(NewAuthEvent {
        user_id: Some(target.user_id),
        kind: format!("outbound_webhook_{outcome}"),
        provider: "webhooks".to_string(),
        target_service: Some(target.name.clone()),
        ip: None,
        user_agent: None,
    });
}

/// Cap the logged failure reason so a multi-megabyte target error page
/// cannot dwarf the log line. The ellipsis counts against the budget;
/// the cut lands on a char boundary.
fn truncate_reason(reason: &str) -> String {
    const CAP: usize = 256;
    const ELLIPSIS: usize = "…".len();
    if reason.len() <= CAP {
        return reason.to_string();
    }
    let mut end = CAP - ELLIPSIS;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &reason[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::CredentialsKey;

    fn target(events: &str) -> OutboundWebhookRow {
        OutboundWebhookRow {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            name: "t".to_string(),
            url: "https://example.com/hook".to_string(),
            enabled: true,
            hmac_secret: None,
            events: events.to_string(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn target_matches_event_exact_wildcard_and_none() {
        let exact = target(r#"["run.finished"]"#);
        assert!(target_matches_event(&exact, "run.finished"));
        assert!(!target_matches_event(&exact, "approval.pending"));

        let wild = target(r#"["*"]"#);
        assert!(target_matches_event(&wild, "run.finished"));
        assert!(target_matches_event(&wild, "anything.else"));

        let multi = target(r#"["run.finished", "pr.created"]"#);
        assert!(target_matches_event(&multi, "pr.created"));
        assert!(!target_matches_event(&multi, "approval.pending"));
    }

    #[test]
    fn target_matches_event_malformed_column_falls_back_to_default() {
        // A hand-edited / pre-migration `events` value must not drop
        // the default event silently.
        let bad = target("not json");
        assert!(target_matches_event(&bad, "run.finished"));
        assert!(!target_matches_event(&bad, "pr.created"));
    }

    #[test]
    fn sealed_secret_round_trips_and_rejects_tampering() {
        let key = CredentialsKey::from_bytes([0x2bu8; 32]);
        let sealed = seal_hmac_secret(&key, "whsec_test").unwrap();
        let opened = open_hmac_secret(&key, &sealed).unwrap();
        assert_eq!(opened.expose_secret(), "whsec_test");

        // Wrong key → DecryptFailed (the plaintext is never compared
        // in clear; the GCM tag rejects it).
        let other = CredentialsKey::from_bytes([0x2cu8; 32]);
        assert!(matches!(
            open_hmac_secret(&other, &sealed),
            Err(CryptoError::DecryptFailed)
        ));
        // Malformed column → DecryptFailed, never a panic.
        assert!(matches!(
            open_hmac_secret(&key, "not json"),
            Err(CryptoError::DecryptFailed)
        ));
        assert!(matches!(
            open_hmac_secret(&key, r#"{"nonce":"zz","ciphertext":"zz"}"#),
            Err(CryptoError::DecryptFailed)
        ));
    }

    #[test]
    fn event_payload_carries_no_credential_fields() {
        // The payload shape is the contract targets rely on: event /
        // timestamp / user_id / data only. A future field that carries
        // a secret would have to pass this test's review — the
        // serialization is the wire format (AGENTS.md §6).
        let event = OutboundEvent {
            event: "run.finished".to_string(),
            timestamp: "2026-12-19T00:00:00Z".to_string(),
            user_id: Uuid::new_v4().to_string(),
            data: serde_json::json!({
                "run_id": Uuid::new_v4().to_string(),
                "blueprint": "daily-brief",
                "status": "ok",
                "source": "manual",
            }),
        };
        let json = serde_json::to_value(&event).unwrap();
        let obj = json.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
        keys.sort();
        assert_eq!(keys, vec!["data", "event", "timestamp", "user_id"]);
        // The data object is the caller's minimal fact set.
        assert!(obj["data"].get("run_id").is_some());
        assert!(obj["data"].get("status").is_some());
    }

    #[test]
    fn signature_header_shape_matches_github_convention() {
        // `sha256=<64 lowercase hex>` — the same shape the inbound
        // verifier accepts (X-Hub-Signature-256 convention).
        let sig = hmac_sha256_hex(b"whsec_test", b"body");
        assert_eq!(sig.len(), 64);
        assert!(sig.bytes().all(|b| b.is_ascii_hexdigit()));
        let header = format!("sha256={sig}");
        assert!(header.starts_with("sha256="));
    }

    #[test]
    fn truncate_reason_respects_char_boundary() {
        let long = "héllo".repeat(100);
        let t = truncate_reason(&long);
        // The cap (256) includes the ellipsis.
        assert!(t.len() <= 256, "len = {}", t.len());
        assert!(t.ends_with('…'));
        // Short reasons pass through untouched.
        assert_eq!(truncate_reason("boom"), "boom");
        // A reason of exactly the cap is not truncated.
        let exact = "x".repeat(256);
        assert_eq!(truncate_reason(&exact), exact);
    }
}

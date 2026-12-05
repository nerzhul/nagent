//! Async reader that turns `(user_id, service_id, field_key)` into a
//! `SecretString`.
//!
//! Holds a [`nagent_db::Db`] for the DB row + audit writes and a
//! [`CredentialsKey`] for AES-GCM. Every call writes one audit row
//! to `auth_events`:
//!
//! - successful decrypt → `kind = "credential_access"`, `target_service = service_id`
//! - no row in `user_credentials` → `kind = "credential_missing"`, `target_service = service_id`
//! - decrypt failure → `kind = "credential_decrypt_failed"`, `target_service = service_id`
//!
//! Audit rows are best-effort — the same fire-and-forget pattern
//! the rest of the auth subsystem uses.

use std::sync::Arc;

use uuid::Uuid;

use crate::credentials::crypto::{CryptoError, EncryptedSecret, decrypt, decrypt_row, encrypt};
use crate::credentials::key::CredentialsKey;
use nagent_agents::{AgentError, SecretSink};
use nagent_db::NewAuthEvent;

/// Public error type for `CredentialResolver` lookups.
///
/// The mapping to HTTP responses lives in the agent / route layers;
/// the resolver only cares about *why* the lookup failed.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// The (service, field) tuple exists in the registry but the
    /// user has not configured it. Surfaced to the LLM as
    /// `AgentError::CredentialsMissing { service }` so the chat UI
    /// can show a "configure <service>" link.
    #[error("credential not configured for service={service} field={field}")]
    Missing { service: String, field: String },
    /// The ciphertext row exists but AES-GCM authentication failed.
    /// Almost always means the server-side
    /// `[auth.credentials].key` was rotated without re-encrypting
    /// the rows; the row is now unrecoverable.
    #[error("decrypt failed for service={service} field={field}")]
    DecryptFailed { service: String, field: String },
    /// Underlying DB error.
    #[error("credential store error: {0}")]
    Store(#[from] nagent_db::Error),
}

/// Async resolver: per-(user, service, field) lookup. Cheap to
/// `Clone` because every field is `Arc`-backed; the resolver is
/// stashed inside [`crate::agents::UserContext`].
#[derive(Clone)]
pub struct CredentialResolver {
    db: nagent_db::Db,
    key: Arc<CredentialsKey>,
    /// IP / UA for audit rows. The route handlers attach the live
    /// request's IP and UA; the tool-loop path passes whatever the
    /// HTTP layer attached. `None` means "no request context" (CLI
    /// usage, tests) and the audit row omits the fields.
    request_ip: Option<String>,
    request_user_agent: Option<String>,
}

impl std::fmt::Debug for CredentialResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialResolver")
            .field("db", &"<nagent_db::Db>")
            .field("key", &self.key)
            .field("request_ip", &self.request_ip)
            .field("request_user_agent", &self.request_user_agent)
            .finish()
    }
}

impl CredentialResolver {
    /// Build a new resolver. `request_ip` / `request_user_agent`
    /// are optional and end up on the audit row only.
    pub fn new(
        db: nagent_db::Db,
        key: Arc<CredentialsKey>,
        request_ip: Option<String>,
        request_user_agent: Option<String>,
    ) -> Self {
        Self {
            db,
            key,
            request_ip,
            request_user_agent,
        }
    }

    /// Look up a single plaintext field for a user.
    ///
    /// Returns:
    /// - `Ok(Some(plaintext))` on a successful decrypt;
    /// - `Ok(None)` when the field is absent (no audit row; this is
    ///   the steady-state "user has not configured this" case);
    /// - `Err(CredentialError::Missing)` when the calling agent
    ///   distinguishes "missing" from "absent" (currently the same
    ///   shape as `Ok(None)` but explicit);
    /// - `Err(CredentialError::DecryptFailed)` when AES-GCM rejected
    ///   the ciphertext (always audited).
    ///
    /// The previous cached variant (`get(..., &SecretCache)`) was
    /// removed in plan 4.C.2 / R2: the per-request cache lives in
    /// `nagent_agents::credential_cache::SecretCache` (now backed
    /// by a `TtlMap`), so the server-side resolver stays cache-free
    /// and the caller decides whether to consult the cache.
    pub async fn get_raw(
        &self,
        user_id: Uuid,
        service: &str,
        field: &str,
    ) -> Result<Option<secrecy::SecretString>, CredentialError> {
        let row = self
            .db
            .admin()
            .credentials
            .fetch(user_id, service, field)
            .await?;
        let Some(sealed) = row else {
            self.audit(user_id, "credential_missing", service);
            return Err(CredentialError::Missing {
                service: service.to_string(),
                field: field.to_string(),
            });
        };
        let sealed = EncryptedSecret::from(&sealed);
        match decrypt(&self.key, &sealed) {
            Ok(plaintext) => {
                self.audit(user_id, "credential_access", service);
                Ok(Some(plaintext))
            }
            Err(CryptoError::DecryptFailed) => {
                self.audit(user_id, "credential_decrypt_failed", service);
                Err(CredentialError::DecryptFailed {
                    service: service.to_string(),
                    field: field.to_string(),
                })
            }
        }
    }

    fn audit(&self, user_id: Uuid, kind: &str, target_service: &str) {
        self.db.admin().events.record(NewAuthEvent {
            user_id: Some(user_id),
            kind: kind.to_string(),
            provider: "credentials".to_string(),
            ip: self.request_ip.clone(),
            user_agent: self.request_user_agent.clone(),
            target_service: Some(target_service.to_string()),
        });
    }
}

/// Silent vault read for boot / registration paths that run before any
/// request context exists and therefore must not write audit rows (MCP
/// server registration). `None` when the row is absent or undecryptable;
/// the value never leaves as a log / error string (AGENTS.md §6).
pub async fn read_decrypted_field(
    db: &nagent_db::Db,
    key: &CredentialsKey,
    user_id: Uuid,
    service: &str,
    field: &str,
) -> Option<secrecy::SecretString> {
    let row = db
        .admin()
        .credentials
        .fetch(user_id, service, field)
        .await
        .ok()
        .flatten()?;
    decrypt_row(key, &row).ok()
}

/// Write-side adapter that backs [`SecretSink`] (plan 1790695073418).
///
/// Companion to [`CredentialResolver`] but lives next to the same
/// `Db` + `CredentialsKey` so reads and writes share the audit row
/// shape (`kind = "credential_access"`, `target_service = "<id>"`).
/// Used by the `x_timeline` agent to write back refreshed OAuth
/// tokens when X returns 401.
pub struct SecretSinkImpl {
    db: nagent_db::Db,
    key: Arc<CredentialsKey>,
    request_ip: Option<String>,
    request_user_agent: Option<String>,
}

impl std::fmt::Debug for SecretSinkImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSinkImpl")
            .field("db", &"<nagent_db::Db>")
            .field("key", &self.key)
            .field("request_ip", &self.request_ip)
            .field("request_user_agent", &self.request_user_agent)
            .finish()
    }
}

impl SecretSinkImpl {
    pub fn new(
        db: nagent_db::Db,
        key: Arc<CredentialsKey>,
        request_ip: Option<String>,
        request_user_agent: Option<String>,
    ) -> Self {
        Self {
            db,
            key,
            request_ip,
            request_user_agent,
        }
    }

    fn audit(&self, user_id: Uuid, kind: &str, target_service: &str) {
        self.db.admin().events.record(NewAuthEvent {
            user_id: Some(user_id),
            kind: kind.to_string(),
            provider: "credentials".to_string(),
            ip: self.request_ip.clone(),
            user_agent: self.request_user_agent.clone(),
            target_service: Some(target_service.to_string()),
        });
    }
}

#[async_trait::async_trait]
impl SecretSink for SecretSinkImpl {
    async fn update(
        &self,
        user_id: Uuid,
        service: &str,
        fields: &[(&str, secrecy::SecretString)],
    ) -> Result<(), AgentError> {
        if fields.is_empty() {
            return Ok(());
        }
        let mut rows: Vec<(String, Vec<u8>, Vec<u8>)> = Vec::with_capacity(fields.len());
        for (field_key, plaintext) in fields {
            use secrecy::ExposeSecret;
            let sealed = encrypt(self.key.as_ref(), plaintext.expose_secret()).map_err(|e| {
                AgentError::AgentFailed(format!(
                    "X refresh write encrypt failed for {service}/{field_key}: {e}"
                ))
            })?;
            rows.push((field_key.to_string(), sealed.nonce, sealed.ciphertext));
        }
        self.db
            .for_user(user_id)
            .credentials()
            .upsert(service, &rows)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("X refresh write DB error: {e}")))?;
        self.audit(user_id, "credential_access", service);
        Ok(())
    }
}

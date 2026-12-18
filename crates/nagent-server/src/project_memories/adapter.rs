//! `UserDbProjectMemorySource` — server-side adapter that turns a
//! `nagent_db::Db` + `Arc<CredentialsKey>` into a
//! `nagent_agents::agents::ProjectMemorySource`.
//!
//! Mirrors [`crate::memories::adapter::UserDbMemorySource`]:
//! encryption happens here, the agents crate only sees
//! `SecretString`-wrapped plaintext in the `DecryptedProjectMemory`
//! return path, and every operation writes one `auth_events` audit row
//! carrying the kind + `target_service` only — never the content
//! (AGENTS.md §6). The `project_recall` path BM25-ranks the decrypted
//! entries server-side (`nagent_support::bm25`) so the agents crate
//! stays free of ranking logic.

use std::sync::Arc;

use nagent_agents::AgentError;
use nagent_agents::agents::{
    DecryptedProjectMemory, ProjectMemorySource, ProjectMemoryWriteRequest,
};
use nagent_db::{Db, NewAuthEvent, NewAutomaticDigest, NewProjectMemory};
use secrecy::ExposeSecret;
use uuid::Uuid;

use crate::credentials::crypto::{EncryptedSecret, decrypt, encrypt};
use crate::credentials::key::CredentialsKey;
use crate::session_digests::{DigestError, SessionDigestWriter};

/// The `kind` values accepted on a project-memory write. Mirrors the
/// agents-crate `project_memory.rs` list; validated here too so a
/// non-agent caller cannot insert an arbitrary kind.
const VALID_KINDS: &[&str] = &["fact", "gotcha", "decision", "digest"];

/// Adapter over [`nagent_db::project_memories::ProjectMemories`] that
/// owns the `[auth.credentials].key` and threads the AES-256-GCM
/// seal / open helpers into the per-project memory path.
///
/// Constructed once per process (in `app::build_app`) and stashed on
/// [`crate::state::LlmState::project_memory_source`]; the LLM tool loop
/// attaches it (plus the resolved `project_key`) to every chat-session
/// [`nagent_agents::UserContext`].
#[derive(Clone)]
pub struct UserDbProjectMemorySource {
    db: Db,
    key: Arc<CredentialsKey>,
    /// IP / UA for audit rows (matches the `UserDbMemorySource`
    /// contract). `None` when the source is built outside a request
    /// context (CLI usage, tests).
    request_ip: Option<String>,
    request_user_agent: Option<String>,
}

impl std::fmt::Debug for UserDbProjectMemorySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserDbProjectMemorySource")
            .field("db", &"<nagent_db::Db>")
            .field("key", &self.key)
            .field("request_ip", &self.request_ip)
            .field("request_user_agent", &self.request_user_agent)
            .finish()
    }
}

impl UserDbProjectMemorySource {
    pub fn new(db: Db, key: Arc<CredentialsKey>) -> Self {
        Self {
            db,
            key,
            request_ip: None,
            request_user_agent: None,
        }
    }

    /// Attach the live request's IP / UA so the audit rows carry the
    /// same provenance as the memory source.
    pub fn with_request_context(mut self, ip: Option<String>, user_agent: Option<String>) -> Self {
        self.request_ip = ip;
        self.request_user_agent = user_agent;
        self
    }

    fn audit(&self, user_id: Uuid, kind: &'static str) {
        let mut ev = NewAuthEvent::auth(Some(user_id), kind, "project_memory");
        ev.target_service = Some("project_memory".into());
        ev.ip = self.request_ip.clone();
        ev.user_agent = self.request_user_agent.clone();
        // The audit row carries the kind + target_service only — never
        // the project_key, the kind's content, or any plaintext
        // (AGENTS.md §6).
        self.db.admin().events.record(ev);
    }
}

#[async_trait::async_trait]
impl ProjectMemorySource for UserDbProjectMemorySource {
    async fn store(
        &self,
        user_id: Uuid,
        request: ProjectMemoryWriteRequest,
    ) -> Result<Uuid, AgentError> {
        if !VALID_KINDS.contains(&request.kind.as_str()) {
            return Err(AgentError::InvalidArguments(format!(
                "project_memory_store: `kind` must be one of {VALID_KINDS:?}; got {:?}",
                request.kind
            )));
        }
        // Encrypt the content first; the intermediate plaintext is
        // dropped as soon as the sealed bytes exist.
        let content_plain = request.content.expose_secret().to_string();
        let sealed = encrypt(&self.key, &content_plain).map_err(|_| {
            AgentError::AgentFailed("project_memory_store: encryption failed".into())
        })?;
        drop(content_plain);

        let new_req = NewProjectMemory {
            project_key: request.project_key,
            kind: request.kind,
            content_nonce: sealed.nonce,
            content_ciphertext: sealed.ciphertext,
            confidence: request.confidence,
            source_session_id: request.source_session_id,
            expires_at: None,
        };
        let id = self
            .db
            .for_user(user_id)
            .project_memories()
            .store(new_req)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("project_memory_store: db error: {e}")))?;
        self.audit(user_id, "project_memory_store");
        Ok(id)
    }

    async fn recall(
        &self,
        user_id: Uuid,
        project_key: &str,
        query: Option<&str>,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecryptedProjectMemory>, AgentError> {
        // For a BM25 recall the repository fetch is a broad candidate
        // set (the ranking happens here); for the auto-injected block
        // (query = None) it is exactly the requested top-K.
        let fetch_limit = if query.is_some() {
            nagent_db::project_memories::RECALL_HARD_LIMIT
        } else {
            limit
        };
        let rows = self
            .db
            .for_user(user_id)
            .project_memories()
            .recall(project_key, kind, fetch_limit)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("project_recall: db error: {e}")))?;

        let decrypted = self.decrypt_rows(user_id, rows);

        let out = if let Some(q) = query {
            let docs: Vec<String> = decrypted
                .iter()
                .map(|m| m.content.expose_secret().to_string())
                .collect();
            nagent_support::bm25::bm25_scores(q, &docs)
                .into_iter()
                .take(limit)
                .map(|(idx, _)| decrypted[idx].clone())
                .collect()
        } else {
            decrypted.into_iter().take(limit).collect()
        };
        self.audit(user_id, "project_memory_recall");
        Ok(out)
    }

    async fn recall_injectable(
        &self,
        user_id: Uuid,
        project_key: &str,
        limit: usize,
    ) -> Result<Vec<DecryptedProjectMemory>, AgentError> {
        // The auto-injected block excludes `digest` rows (plan
        // 1797586592010 §3.3) — the repository owns that filter.
        let rows = self
            .db
            .for_user(user_id)
            .project_memories()
            .recall_injectable(project_key, limit)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("project_recall: db error: {e}")))?;
        let decrypted = self.decrypt_rows(user_id, rows);
        self.audit(user_id, "project_memory_recall");
        Ok(decrypted)
    }

    async fn latest_digest(
        &self,
        user_id: Uuid,
        project_key: &str,
        exclude_session_id: Option<&str>,
    ) -> Result<Option<DecryptedProjectMemory>, AgentError> {
        let row = self
            .db
            .for_user(user_id)
            .project_memories()
            .latest_digest_excluding(project_key, exclude_session_id)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("project_recall: db error: {e}")))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let sealed = EncryptedSecret::from_parts(row.content_nonce.clone(), row.content_ciphertext);
        // `.ok()` drops the crypto error (it never carries the
        // plaintext); the audit row below records the failure.
        let decrypted = decrypt(&self.key, &sealed)
            .ok()
            .map(|content| DecryptedProjectMemory {
                id: row.id,
                project_key: row.project_key,
                kind: row.kind,
                content,
                confidence: row.confidence,
                source_session_id: row.source_session_id,
                created_at: row.created_at,
                last_used_at: row.last_used_at,
                expires_at: row.expires_at,
            });
        match decrypted {
            Some(m) => {
                self.audit(user_id, "project_memory_handoff");
                Ok(Some(m))
            }
            None => {
                self.audit(user_id, "project_memory_decrypt_failed");
                Ok(None)
            }
        }
    }

    async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<(), AgentError> {
        // Cross-user safety: the scoped forget is filtered on
        // `user_id`, so `Ok(0)` means "belongs to another user (or
        // absent)" — surfaced identically so the LLM cannot tell them
        // apart.
        let affected = self
            .db
            .for_user(user_id)
            .project_memories()
            .forget(id)
            .await
            .map_err(|e| {
                AgentError::AgentFailed(format!("project_memory_forget: db error: {e}"))
            })?;
        if affected == 0 {
            return Err(AgentError::AgentFailed(
                "project memory: cross-user forget refused".into(),
            ));
        }
        self.audit(user_id, "project_memory_forget");
        Ok(())
    }
}

impl UserDbProjectMemorySource {
    /// Decrypt a recalled row set, dropping (and auditing) any row
    /// whose ciphertext does not open under the server key — the
    /// wrong-key / tampered-row path shared by the recall methods.
    fn decrypt_rows(
        &self,
        user_id: Uuid,
        rows: Vec<nagent_db::types::ProjectMemoryRow>,
    ) -> Vec<DecryptedProjectMemory> {
        let mut decrypted = Vec::with_capacity(rows.len());
        for row in rows {
            let sealed =
                EncryptedSecret::from_parts(row.content_nonce.clone(), row.content_ciphertext);
            match decrypt(&self.key, &sealed) {
                Ok(content) => decrypted.push(DecryptedProjectMemory {
                    id: row.id,
                    project_key: row.project_key,
                    kind: row.kind,
                    content,
                    confidence: row.confidence,
                    source_session_id: row.source_session_id,
                    created_at: row.created_at,
                    last_used_at: row.last_used_at,
                    expires_at: row.expires_at,
                }),
                Err(_) => {
                    // Wrong key / tampered ciphertext: drop the row
                    // and audit, mirroring the memory decrypt path.
                    self.audit(user_id, "project_memory_decrypt_failed");
                }
            }
        }
        decrypted
    }
}

/// PM2 session-digest writer port (plan 1797586592010 §5.1): the
/// compaction funnel, the archive hook, and the manual summarize route
/// all upsert the session's automatic digest through this adapter —
/// the only component that owns the vault key on this path.
#[async_trait::async_trait]
impl SessionDigestWriter for UserDbProjectMemorySource {
    async fn upsert_automatic_digest(
        &self,
        user_id: Uuid,
        project_key: &str,
        source_session_id: Uuid,
        content: &str,
    ) -> Result<Uuid, DigestError> {
        // Credential scan (AGENTS.md §6): the summary is generated
        // from a conversation that may have echoed a secret, so the
        // write is refused when the content matches a high-confidence
        // marker. The error names the detector, never the matched
        // value; the audit row carries the kind only.
        if let Some(kind) = nagent_agents::secret_scan::detect_secret_kind(content) {
            self.audit(user_id, "project_memory_digest_refused");
            return Err(DigestError::CredentialRefused(kind));
        }
        let sealed = encrypt(&self.key, content)
            .map_err(|_| DigestError::Write("encryption failed".into()))?;
        let id = self
            .db
            .for_user(user_id)
            .project_memories()
            .upsert_automatic_digest(NewAutomaticDigest {
                project_key: project_key.to_string(),
                content_nonce: sealed.nonce,
                content_ciphertext: sealed.ciphertext,
                confidence: 1.0,
                source_session_id,
            })
            .await
            .map_err(|e| DigestError::Write(format!("db error: {e}")))?;
        // Content-free audit row (the digest text never lands in an
        // event, AGENTS.md §6).
        self.audit(user_id, "project_memory_digest_store");
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nagent_db::{Db, DbEngine, DbOptions};

    /// In-memory sqlite DB with migrations applied — same shape as the
    /// `nagent-db` crate's own test harness.
    async fn sqlite_db(name: &str) -> Db {
        let opts = DbOptions {
            backend: DbEngine::Sqlite,
            url: format!(
                "sqlite://file:pm_{name}_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = Db::connect(&opts).await.expect("sqlite connects");
        db.migrate().await.expect("migrations apply");
        db
    }

    fn test_key() -> Arc<CredentialsKey> {
        // 64 hex chars = 32 bytes; `ab…` is valid hex.
        Arc::new(CredentialsKey::from_hex(&"ab".repeat(32)).expect("valid hex key"))
    }

    fn write_req(content: &str) -> ProjectMemoryWriteRequest {
        ProjectMemoryWriteRequest {
            project_key: "git:github.com/acme/widget".into(),
            kind: "gotcha".into(),
            content: secrecy::SecretString::new(content.to_string().into_boxed_str()),
            confidence: 1.0,
            source_session_id: None,
        }
    }

    #[tokio::test]
    async fn store_recall_forget_round_trip_and_bm25() {
        let db = sqlite_db("roundtrip").await;
        let user = db
            .admin()
            .users
            .create("pm@example.com", "PM", "local", Some(b"h"))
            .await
            .unwrap();
        let src = UserDbProjectMemorySource::new(db.clone(), test_key());
        let content = "the build needs MAKEFLAGS=-j4 to avoid OOM";
        let id = src.store(user, write_req(content)).await.expect("store");

        // Injection path (no query): the entry comes back decrypted.
        let rows = src
            .recall(user, "git:github.com/acme/widget", None, None, 20)
            .await
            .expect("recall");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].kind, "gotcha");
        assert_eq!(rows[0].content.expose_secret(), content);

        // BM25 path: a matching query ranks the entry first.
        let ranked = src
            .recall(
                user,
                "git:github.com/acme/widget",
                Some("MAKEFLAGS OOM"),
                None,
                10,
            )
            .await
            .expect("bm25");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].id, id);

        // A non-matching query returns nothing (BM25 drops zero scores).
        let none = src
            .recall(
                user,
                "git:github.com/acme/widget",
                Some("kubernetes"),
                None,
                10,
            )
            .await
            .expect("bm25 none");
        assert!(none.is_empty());

        // Forget removes it.
        src.forget(user, id).await.expect("forget");
        let after = src
            .recall(user, "git:github.com/acme/widget", None, None, 20)
            .await
            .expect("recall after");
        assert!(after.is_empty());
    }

    #[tokio::test]
    async fn cross_user_forget_is_refused_and_indistinguishable() {
        let db = sqlite_db("crossuser").await;
        let alice = db
            .admin()
            .users
            .create("a@example.com", "A", "local", Some(b"h"))
            .await
            .unwrap();
        let bob = db
            .admin()
            .users
            .create("b@example.com", "B", "local", Some(b"h"))
            .await
            .unwrap();
        let src = UserDbProjectMemorySource::new(db.clone(), test_key());
        let id = src
            .store(alice, write_req("alice project gotcha"))
            .await
            .expect("store");
        // Bob cannot recall Alice's memory.
        let bob_rows = src
            .recall(bob, "git:github.com/acme/widget", None, None, 20)
            .await
            .expect("bob recall");
        assert!(bob_rows.is_empty());
        // Bob's forget of Alice's id is refused with the same error a
        // missing id would produce (indistinguishable).
        let err = src.forget(bob, id).await.expect_err("cross-user forget");
        match err {
            AgentError::AgentFailed(msg) => assert!(msg.contains("cross-user forget refused")),
            other => panic!("expected AgentFailed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn store_rejects_invalid_kind() {
        let db = sqlite_db("badkind").await;
        let user = db
            .admin()
            .users
            .create("k@example.com", "K", "local", Some(b"h"))
            .await
            .unwrap();
        let src = UserDbProjectMemorySource::new(db.clone(), test_key());
        let mut req = write_req("x");
        req.kind = "rumor".into();
        let err = src.store(user, req).await.expect_err("invalid kind");
        match err {
            AgentError::InvalidArguments(msg) => assert!(msg.contains("kind")),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }
}

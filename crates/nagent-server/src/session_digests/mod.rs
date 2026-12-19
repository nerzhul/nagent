//! `session_digests` — PM2 session digests (plan 1797586592010 §5).
//!
//! A session digest is ONE refreshable `kind = "digest"` row per
//! `(user, project, source session)` in `project_memories`
//! (`origin = 'automatic'`), produced by three paths that share the
//! same writer and content shape:
//!
//! 1. **Compaction** — [`crate::llm::compaction::persist_compaction`]
//!    upserts the digest from the raw summary it already produced
//!    (no second LLM call), through the narrow
//!    [`SessionDigestWriter`] port threaded via `LlmState` /
//!    `ToolLoopCtx`.
//! 2. **Archive** — `PATCH …/archive {archived: true}` calls
//!    [`SessionDigestService::ensure_digest`] best-effort AFTER the
//!    flag update: the request never waits for an LLM call, and a
//!    failure never rolls back the archive.
//! 3. **Manual** — `POST /v1/chat/session/{sid}/digest` always
//!    refreshes ("on-demand always means explicit refresh").
//!
//! The archive / manual paths summarize the persisted session through
//! [`crate::llm::summarize::summarize_for_digest`]: the input is the
//! latest compaction summary (when the session compacted) plus the
//! uncovered tail replayed from the store, so the digest honestly
//! covers the whole session. A digest is never written when the
//! coverage cannot be established honestly.
//!
//! Ownership / privacy invariants (plan §3.1, §7): the project key is
//! resolved server-side from the session's persisted sandbox binding
//! (never from a browser-supplied path or key); every write is
//! owner-scoped; the writer refuses credential-like content and never
//! logs or audits the digest text.

use std::sync::Arc;

use serde_json::{Value, json};
use tracing::debug;
use uuid::Uuid;

use nagent_db::chat_messages::MessageRecord;
use secrecy::ExposeSecret;

use crate::credentials::crypto::{EncryptedSecret, decrypt};
use crate::credentials::key::CredentialsKey;
use crate::llm::compaction::{rebuild_conversation_from_store, replay_rows};
use crate::state::LlmState;

/// Errors of the digest write path. Content-free by contract: no
/// error variant ever carries digest text, a session transcript, or a
/// matched credential (AGENTS.md §6) — the credential variant names
/// the detector label only.
#[derive(Debug, thiserror::Error)]
pub enum DigestError {
    /// The generated summary matched the high-confidence credential
    /// scan — the write is refused. Carries the detector label
    /// (e.g. "a known token prefix"), never the matched value.
    #[error("digest refused: content matches {0}")]
    CredentialRefused(&'static str),
    /// Encryption or database failure (message is content-free).
    #[error("digest write failed: {0}")]
    Write(String),
}

/// The narrow writer port the compaction hook threads through
/// [`crate::state::LlmState`] / `ToolLoopCtx` (plan §5.1). Implemented
/// by the server project-memory adapter
/// ([`crate::project_memories::adapter::UserDbProjectMemorySource`]),
/// which owns the vault key: it scans the content for credentials,
/// encrypts it, and upserts the automatic digest row. The trait keeps
/// DB and key dependencies out of `nagent-agents` / `nagent-llm` —
/// `tests/layering.rs` stays green.
#[async_trait::async_trait]
pub trait SessionDigestWriter: Send + Sync {
    /// Upsert the automatic digest of `(user, project, session)` with
    /// `content` (the full encrypted body — header included, see
    /// [`digest_content`]). Returns the digest row id; repeated calls
    /// for the same triple refresh the one row (partial unique index,
    /// migration 0011).
    async fn upsert_automatic_digest(
        &self,
        user_id: Uuid,
        project_key: &str,
        source_session_id: Uuid,
        content: &str,
    ) -> Result<Uuid, DigestError>;
}

/// Build the digest content: an honest coverage header plus the
/// summary body.
///
/// The header records the ACTUAL covered-through ordinal when the
/// caller has one (the compaction funnel's alignment marker), so a
/// digest is never labelled as covering more (or less) than it does.
/// `None` means "the whole session" — only honest for the
/// archive/manual paths, whose summarizer input is the full session
/// replay.
pub fn digest_content(summary: &str, covered_through: Option<i64>) -> String {
    let coverage = match covered_through {
        Some(marker) => format!("Covers the conversation through message #{marker}."),
        None => "Covers the full session.".to_string(),
    };
    format!("# Session digest\n\n{coverage}\n\n{}", summary.trim())
}

/// Resolve the `project_key` of a chat session from its PERSISTED
/// sandbox + worktree bindings (plan §5.1: the same resolution the
/// chat proxy performs, shared by chat, archive, and the manual
/// endpoint). Never accepts a filesystem path or `project_key` from
/// the caller. `None` when the session has no resolvable sandbox
/// binding, the sandbox subsystem is off, or the binding is foreign /
/// unknown (ownership-checked resolve).
pub async fn resolve_session_project_key(
    sandboxes: &crate::sandboxes::SandboxesState,
    store: &nagent_db::Db,
    user_id: Uuid,
    session_id: Uuid,
) -> Option<String> {
    let scoped = store.for_user(user_id);
    let sandbox_uuid = scoped
        .chat_sessions()
        .get_sandbox(&session_id.to_string())
        .await
        .ok()
        .flatten()?;
    let root = crate::sandboxes::resolve_for_chat(sandboxes, user_id, sandbox_uuid)
        .await
        .ok()
        .flatten()?;
    // The worktree-bound clone disambiguates a multi-repo sandbox —
    // same input the chat proxy feeds the identity resolver.
    let worktree_dest = scoped
        .chat_sessions()
        .get_worktree(&session_id.to_string())
        .await
        .ok()
        .flatten()
        .as_deref()
        .and_then(crate::sandboxes::chat_worktree::ChatWorktreeBinding::from_row)
        .map(|b| b.dest);
    crate::project_memories::identity::resolve_project_key(&root, worktree_dest.as_deref()).await
}

/// What one [`SessionDigestService::ensure_digest`] call decided to
/// do. The route layer maps each variant to its status code; the
/// archive path only cares about `Written` vs. everything else
/// (best-effort, logged, never surfaced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestOutcome {
    /// A digest for the session already exists and the call was not a
    /// forced refresh — nothing was written.
    Skipped,
    /// The session has no persisted messages: nothing to summarize.
    NoMessages,
    /// No project sandbox is attached to the session (or the
    /// sandboxes subsystem is off): digests are project-scoped only.
    NoProject,
    /// The user's `memory_enabled` preference is off — automatic
    /// digest creation honors the same opt-in as the injection block.
    MemoryDisabled,
    /// The LLM subsystem (or the vault key behind it) is unavailable.
    Unavailable,
    /// The upstream summarizer failed or produced nothing usable —
    /// no digest was written (best-effort path; the manual route
    /// surfaces this as an actionable error).
    SummarizeFailed,
    /// Written or refreshed: the digest row id.
    Written(Uuid),
}

/// The session-digest service (plan §5.1): built from the existing DB,
/// the vault key, the writer port, the LLM state, and the sandbox
/// resolver. Owns the archive / manual produce-and-upsert flow; the
/// compaction funnel talks to the writer port directly (it already
/// has the summary).
#[derive(Clone)]
pub struct SessionDigestService {
    db: nagent_db::Db,
    key: Arc<CredentialsKey>,
    writer: Arc<dyn SessionDigestWriter>,
    /// `None` = the LLM proxy is off — the archive / manual paths
    /// cannot summarize; the compaction path (writer-only) still
    /// works.
    llm: Option<LlmState>,
    /// `None` = `[sandboxes]` is off — no session can resolve a
    /// project, so every digest path reports [`DigestOutcome::NoProject`].
    sandboxes: Option<crate::sandboxes::SandboxesState>,
}

impl std::fmt::Debug for SessionDigestService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionDigestService")
            .field("db", &"<nagent_db::Db>")
            .field("key", &"<CredentialsKey>")
            .field("writer", &"<SessionDigestWriter>")
            .field("llm", &self.llm.as_ref().map(|_| "<LlmState>"))
            .field(
                "sandboxes",
                &self.sandboxes.as_ref().map(|_| "<SandboxesState>"),
            )
            .finish()
    }
}

/// Errors of [`SessionDigestService::digest_detail`]. Content-free by
/// contract: the credential variant names the detector only, the DB
/// variant carries the driver message (never row content).
#[derive(Debug, thiserror::Error)]
pub enum DigestDetailError {
    /// The stored content matches the high-confidence credential scan
    /// — the detail response is refused (plan §3.2: detail fails with
    /// a safe error; Forget stays available).
    #[error("digest detail refused: content matches {0}")]
    CredentialRefused(&'static str),
    /// Database failure.
    #[error("digest detail read failed: {0}")]
    Db(String),
}

impl SessionDigestService {
    pub fn new(
        db: nagent_db::Db,
        key: Arc<CredentialsKey>,
        writer: Arc<dyn SessionDigestWriter>,
        llm: Option<LlmState>,
        sandboxes: Option<crate::sandboxes::SandboxesState>,
    ) -> Self {
        Self {
            db,
            key,
            writer,
            llm,
            sandboxes,
        }
    }

    /// Resolve the session's project key (see
    /// [`resolve_session_project_key`]).
    pub async fn resolve_project_key(&self, user_id: Uuid, session_id: Uuid) -> Option<String> {
        let sandboxes = self.sandboxes.as_ref()?;
        resolve_session_project_key(sandboxes, &self.db, user_id, session_id).await
    }

    /// Ensure the session's automatic digest (archive + manual paths).
    ///
    /// `force = true` (the manual endpoint) always re-summarizes and
    /// refreshes; `force = false` (the archive hook) does nothing when
    /// ANY digest — manual or automatic — already exists for the
    /// session. Every failure mode is an [`DigestOutcome`], never an
    /// `Err`: the callers are best-effort by contract. The write
    /// itself (encrypt + scan + upsert + audit) goes through the
    /// writer port.
    pub async fn ensure_digest(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        force: bool,
    ) -> DigestOutcome {
        let Some(sandboxes) = self.sandboxes.as_ref() else {
            return DigestOutcome::NoProject;
        };
        let Some(project_key) =
            resolve_session_project_key(sandboxes, &self.db, user_id, session_id).await
        else {
            return DigestOutcome::NoProject;
        };

        // The user opt-in: automatic digest creation honors the same
        // `memory_enabled` preference as the injection block (plan
        // §3.2). The operator kill switch is already enforced — the
        // service is not built at all when `LLM_ALLOW_USER_MEMORY` is
        // off (the writer would be `None`).
        let prefs = self.db.for_user(user_id).preferences().get().await.ok();
        if !prefs.map(|p| p.memory_enabled).unwrap_or(false) {
            return DigestOutcome::MemoryDisabled;
        }

        // Archive semantics: an existing digest (manual OR automatic)
        // stops the refresh. A curated edit counts — regenerating
        // would overwrite it.
        if !force {
            let exists = self
                .db
                .for_user(user_id)
                .project_memories()
                .digest_for_session(&project_key, &session_id.to_string())
                .await
                .ok()
                .flatten();
            if exists.is_some() {
                return DigestOutcome::Skipped;
            }
        }

        let Some(llm) = self.llm.as_ref() else {
            return DigestOutcome::Unavailable;
        };
        // Same availability rule as the consolidation adjudicator: the
        // instance provider must be enabled for a one-shot
        // summarization call.
        if !llm.client.cfg().enabled {
            return DigestOutcome::Unavailable;
        }

        // Build the summarizer input: the latest compaction summary
        // (when the session compacted) + the uncovered tail, replayed
        // from the store. An inconsistent store or an empty session
        // means no honest coverage — skip rather than fabricate.
        let Some((input, covered_through)) = self.build_digest_input(user_id, session_id).await
        else {
            return DigestOutcome::NoMessages;
        };

        let body = json!({ "model": llm.client.cfg().default_model });
        let Some(summary) =
            crate::llm::summarize::summarize_for_digest(&llm.client.http, &body, &llm.cfg, &input)
                .await
        else {
            return DigestOutcome::SummarizeFailed;
        };

        let content = digest_content(&summary, Some(covered_through));
        match self
            .writer
            .upsert_automatic_digest(user_id, &project_key, session_id, &content)
            .await
        {
            Ok(id) => {
                debug!(
                    session_id = %session_id,
                    digest_id = %id,
                    "session digest written"
                );
                DigestOutcome::Written(id)
            }
            Err(e) => {
                // Content-free: the error carries the detector label
                // or a db message, never the digest text.
                tracing::warn!(
                    session_id = %session_id,
                    error = %e,
                    "session digest write failed"
                );
                DigestOutcome::SummarizeFailed
            }
        }
    }

    /// The summarizer input for the archive / manual paths: the latest
    /// compaction summary as a leading system note plus the uncovered
    /// tail replayed from the store, and the honest covered-through
    /// ordinal (the session's last message ordinal — the digest covers
    /// the summary + the tail, i.e. the whole session). `None` when
    /// the session has no messages or the store replay is
    /// inconsistent.
    async fn build_digest_input(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Option<(Vec<Value>, i64)> {
        let scoped = self.db.for_user(user_id);
        let rows = scoped.chat_messages().list(session_id).await.ok()?;
        if rows.is_empty() {
            return None;
        }
        let events = scoped.chat_tool_events().list(session_id).await.ok()?;
        let compaction = scoped
            .chat_compactions()
            .get(session_id)
            .await
            .ok()
            .flatten();

        // Validate the store first: a replay the rebuild rejects means
        // the persisted history is not self-consistent and no honest
        // coverage can be computed.
        let _ = rebuild_conversation_from_store(&rows, &events)?;

        let last_ordinal = rows.iter().map(|r| r.ordinal).max()?;
        let Some(comp) = compaction.filter(|c| c.covered_through >= 1) else {
            // No compaction: the full replay IS the input; the digest
            // covers everything through the last message.
            let replay = replay_rows(&rows.iter().collect::<Vec<_>>(), &events)?;
            return Some((replay, last_ordinal));
        };

        let tail_rows: Vec<&MessageRecord> = rows
            .iter()
            .filter(|m| m.ordinal > comp.covered_through)
            .collect();
        let note = json!({
            "role": "system",
            "content": format!(
                "Auto-compacted summary of the earlier conversation:\n{}",
                comp.summary.trim()
            ),
        });
        if tail_rows.is_empty() {
            // The summary covers every message — re-summarize from it
            // alone rather than invent a tail.
            return Some((vec![note], last_ordinal));
        }
        let mut input = vec![note];
        input.extend(replay_rows(&tail_rows, &events)?);
        Some((input, last_ordinal))
    }

    /// The decrypted detail of one digest row, for the manual route's
    /// response (plan §5.3). `Ok(None)` when the id is foreign or
    /// missing (or the row is not a digest) — indistinguishable, the
    /// route maps both to 404.
    ///
    /// The content is credential-scanned like every browser detail
    /// surface (plan §3.2): the writer scans before the upsert, so a
    /// match here means the row was edited out-of-band — the response
    /// is then refused with [`DigestDetailError::CredentialRefused`]
    /// (the label never contains the matched value) and Forget stays
    /// available.
    pub async fn digest_detail(
        &self,
        user_id: Uuid,
        digest_id: Uuid,
    ) -> Result<Option<serde_json::Value>, DigestDetailError> {
        let row = self
            .db
            .for_user(user_id)
            .project_memories()
            .get_detail(digest_id)
            .await
            .map_err(|e| DigestDetailError::Db(e.to_string()))?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.kind != "digest" {
            return Ok(None);
        }
        let content = decrypt(
            &self.key,
            &EncryptedSecret::from_parts(row.content_nonce, row.content_ciphertext),
        )
        .map_err(|_| DigestDetailError::Db("decrypt failed".into()))
        .map(|s| s.expose_secret().to_string())?;
        if let Some(kind) = nagent_agents::secret_scan::detect_secret_kind(&content) {
            return Err(DigestDetailError::CredentialRefused(kind));
        }
        Ok(Some(serde_json::json!({
            "id": row.id.to_string(),
            "project_key": row.project_key,
            "project_label": crate::project_memories::identity::project_display_label(&row.project_key),
            "kind": row.kind,
            "origin": row.origin,
            "content": content,
            "confidence": row.confidence,
            "revision": row.revision,
            "source_session_id": row.source_session_id,
            "created_at": row.created_at.to_rfc3339(),
            "updated_at": row.updated_at.map(|ts| ts.to_rfc3339()),
        })))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_memories::adapter::UserDbProjectMemorySource;

    /// A fresh in-memory DB with migrations applied + a user row.
    async fn db_with_user() -> (nagent_db::Db, Uuid) {
        let opts = nagent_db::DbOptions {
            backend: nagent_db::DbEngine::Sqlite,
            url: format!("sqlite://file:{}?mode=memory&cache=shared", Uuid::new_v4()),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = nagent_db::Db::connect(&opts).await.expect("db connects");
        db.migrate().await.expect("migrations run");
        let user = db
            .admin()
            .users
            .create(
                &format!("dg-{}@example.com", Uuid::new_v4()),
                "Digest",
                "local",
                Some(b"hash"),
            )
            .await
            .expect("create user");
        (db, user)
    }

    fn test_key() -> Arc<CredentialsKey> {
        Arc::new(CredentialsKey::from_hex(&"ab".repeat(32)).expect("64-hex test key"))
    }

    /// Enable the user memory opt-in (the baseline migration defaults it off).
    async fn enable_memory(db: &nagent_db::Db, user: Uuid) {
        db.for_user(user)
            .preferences()
            .upsert(pref_update(true))
            .await
            .expect("preferences upsert");
    }

    /// A complete `UserPreferencesUpdate` with only the memory flag
    /// varying — the struct has no `Default`.
    fn pref_update(memory_enabled: bool) -> nagent_db::types::UserPreferencesUpdate {
        nagent_db::types::UserPreferencesUpdate {
            share_location_enabled: false,
            share_timezone_enabled: false,
            reply_language: None,
            additional_instructions: None,
            temperature: None,
            memory_enabled,
            sandbox_write: None,
            sandbox_exec: None,
            subtask_model: None,
        }
    }

    #[test]
    fn digest_content_carries_the_honest_coverage_header() {
        let compact = digest_content("SUMMARY BODY", Some(7));
        assert!(compact.contains("Covers the conversation through message #7."));
        assert!(compact.contains("SUMMARY BODY"));
        let full = digest_content("SUMMARY BODY", None);
        assert!(full.contains("Covers the full session."));
        // The header never fabricates a message marker the caller did
        // not have.
        assert!(!full.contains("message #"));
    }

    #[tokio::test]
    async fn writer_upserts_idempotently_and_refuses_credentials() {
        let (db, user) = db_with_user().await;
        let key = test_key();
        let writer = UserDbProjectMemorySource::new(db.clone(), key.clone());
        let session = Uuid::new_v4();

        let id1 = writer
            .upsert_automatic_digest(user, "path:/tmp/proj", session, "digest v1")
            .await
            .expect("first upsert");
        let id2 = writer
            .upsert_automatic_digest(user, "path:/tmp/proj", session, "digest v2")
            .await
            .expect("refresh");
        assert_eq!(id1, id2, "a refresh keeps the row identity");

        // The stored row is an automatic digest of this session.
        let row = db
            .for_user(user)
            .project_memories()
            .get_detail(id1)
            .await
            .expect("detail")
            .expect("row");
        assert_eq!(row.kind, "digest");
        assert_eq!(row.origin, "automatic");
        assert_eq!(row.source_session_id, Some(session.to_string()));
        let content = crate::credentials::crypto::decrypt(
            &key,
            &crate::credentials::crypto::EncryptedSecret::from_parts(
                row.content_nonce,
                row.content_ciphertext,
            ),
        )
        .expect("decrypt")
        .expose_secret()
        .to_string();
        assert!(
            content.contains("digest v2"),
            "the refresh replaced the body"
        );

        // A credential-like digest is refused — no row written.
        let err = writer
            .upsert_automatic_digest(
                user,
                "path:/tmp/proj2",
                Uuid::new_v4(),
                "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ in the summary",
            )
            .await
            .expect_err("credential content must be refused");
        assert!(matches!(err, DigestError::CredentialRefused(_)));
        let none = db
            .for_user(user)
            .project_memories()
            .list_meta(None, None, 10, 0)
            .await
            .expect("list");
        assert_eq!(
            none.len(),
            1,
            "the two idempotent upserts collapsed to one row; the refused write added nothing"
        );

        // Cross-user isolation: another user's view is empty.
        let other = db
            .admin()
            .users
            .create(
                &format!("dg2-{}@example.com", Uuid::new_v4()),
                "Other",
                "local",
                Some(b"hash"),
            )
            .await
            .expect("create other");
        let foreign = db
            .for_user(other)
            .project_memories()
            .list_meta(None, None, 10, 0)
            .await
            .expect("foreign list");
        assert!(foreign.is_empty());
    }

    /// Boot a service with a mock upstream answering non-streaming
    /// calls with `response` (plain JSON completion).
    async fn boot_service(
        db: nagent_db::Db,
        user: Uuid,
        response: serde_json::Value,
    ) -> (SessionDigestService, Uuid, Uuid) {
        let key = test_key();
        let writer = Arc::new(UserDbProjectMemorySource::new(db.clone(), key.clone()))
            as Arc<dyn SessionDigestWriter>;

        // Mock upstream: non-streaming JSON completion.
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let response = response.clone();
                async move {
                    (
                        axum::http::StatusCode::OK,
                        [(
                            axum::http::header::CONTENT_TYPE,
                            axum::http::HeaderValue::from_static("application/json"),
                        )],
                        response.to_string(),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = crate::config::LlmConfig {
            enabled: true,
            base_url: format!("http://{addr}"),
            default_model: "test-model".into(),
            ..Default::default()
        };
        let client = crate::llm::LlmClient::new(Arc::new(cfg.clone())).expect("llm client");
        let llm = LlmState {
            client,
            rate_limiter: crate::rate_limit::RateLimiter::new(
                crate::rate_limit::RateLimitPolicy::llm(60),
            ),
            cfg,
            memory_source: None,
            project_memory_source: None,
            session_digest_writer: None,
            skill_source: None,
            document_source: None,
            reminder_source: None,
            timer_source: None,
            todo_store: None,
            tools_router: None,
            tool_debug_log: None,
            compact_requests: Default::default(),
        };

        // Sandboxes state over a temp base dir.
        let base = std::env::temp_dir().join(format!("nagent-digest-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).expect("temp base dir");
        let sb_cfg = crate::config::SandboxesConfig {
            enabled: true,
            base_dir: Some(base.clone()),
            ..Default::default()
        };
        let sandboxes = crate::sandboxes::build_sandboxes_state(
            &sb_cfg,
            db.clone(),
            None,
            &nagent_agents::GithubAgentConfig::default(),
        )
        .expect("sandboxes state");

        let svc = SessionDigestService::new(db.clone(), key, writer, Some(llm), Some(sandboxes));

        // A sandbox bound to a fresh chat session. The root is not a
        // git repo, so the project key falls back to `path:<root>`.
        let root = base.join("sb1");
        std::fs::create_dir_all(&root).expect("sandbox root");
        let sandbox = db
            .for_user(user)
            .sandboxes()
            .create(nagent_db::sandboxes::NewSandbox {
                name: "sb1".into(),
                root: root.canonicalize().unwrap().display().to_string(),
            })
            .await
            .expect("create sandbox");
        let session = Uuid::new_v4();
        let scoped = db.for_user(user).chat_sessions();
        scoped.bind(session).await.expect("bind session");
        scoped
            .set_sandbox(&session.to_string(), Some(sandbox.id))
            .await
            .expect("attach sandbox");
        // Seed one user message so the session is summarizable.
        db.for_user(user)
            .chat_messages()
            .append(
                session,
                nagent_db::chat_messages::NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "Please refactor the parser.".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("append message");

        enable_memory(&db, user).await;
        (svc, session, sandbox.id)
    }

    fn ok_completion(content: &str) -> serde_json::Value {
        serde_json::json!({
            "id": "sum",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": "stop"
            }]
        })
    }

    #[tokio::test]
    async fn ensure_digest_writes_once_and_regenerate_refreshes() {
        let (db, user) = db_with_user().await;
        let (svc, session, _sb) =
            boot_service(db.clone(), user, ok_completion("DIGEST-BODY")).await;

        // First call writes the digest.
        let outcome = svc.ensure_digest(user, session, false).await;
        let DigestOutcome::Written(id) = outcome else {
            panic!("expected Written, got {outcome:?}");
        };
        // Archive semantics: an existing digest stops the refresh.
        assert_eq!(
            svc.ensure_digest(user, session, false).await,
            DigestOutcome::Skipped
        );
        // Manual semantics: force=true always refreshes the SAME row.
        let refreshed = svc.ensure_digest(user, session, true).await;
        assert_eq!(refreshed, DigestOutcome::Written(id));
        let all = db
            .for_user(user)
            .project_memories()
            .list_meta(None, None, 10, 0)
            .await
            .expect("list");
        assert_eq!(all.len(), 1, "one refreshable digest, no duplicates");
    }

    #[tokio::test]
    async fn ensure_digest_gates_on_project_and_memory_opt_in() {
        let (db, user) = db_with_user().await;
        let (svc, session, _sb) =
            boot_service(db.clone(), user, ok_completion("DIGEST-BODY")).await;

        // Memory disabled → MemoryDisabled (no write).
        db.for_user(user)
            .preferences()
            .upsert(pref_update(false))
            .await
            .expect("disable memory");
        assert_eq!(
            svc.ensure_digest(user, session, true).await,
            DigestOutcome::MemoryDisabled
        );

        // A session with no sandbox attached → NoProject.
        enable_memory(&db, user).await;
        let orphan = Uuid::new_v4();
        db.for_user(user)
            .chat_sessions()
            .bind(orphan)
            .await
            .expect("bind orphan");
        assert_eq!(
            svc.ensure_digest(user, orphan, true).await,
            DigestOutcome::NoProject
        );

        // An empty session → NoMessages.
        let empty = Uuid::new_v4();
        db.for_user(user).chat_sessions().bind(empty).await.unwrap();
        let sb_root = db
            .for_user(user)
            .sandboxes()
            .list()
            .await
            .expect("list sandboxes")
            .remove(0);
        db.for_user(user)
            .chat_sessions()
            .set_sandbox(&empty.to_string(), Some(sb_root.id))
            .await
            .unwrap();
        assert_eq!(
            svc.ensure_digest(user, empty, true).await,
            DigestOutcome::NoMessages
        );
    }

    #[tokio::test]
    async fn malformed_upstream_response_never_stores_a_digest() {
        // The mock answers with a shape the normalizer rejects.
        let garbage = serde_json::json!({ "unexpected": true });
        let (db, user) = db_with_user().await;
        let (svc, session, _sb) = boot_service(db.clone(), user, garbage).await;
        assert_eq!(
            svc.ensure_digest(user, session, true).await,
            DigestOutcome::SummarizeFailed
        );
        let all = db
            .for_user(user)
            .project_memories()
            .list_meta(None, None, 10, 0)
            .await
            .expect("list");
        assert!(
            all.is_empty(),
            "a malformed response must not store a digest"
        );
    }

    #[tokio::test]
    async fn digest_detail_decrypts_and_scans() {
        let (db, user) = db_with_user().await;
        let (svc, session, _sb) = boot_service(db.clone(), user, ok_completion("CLEAN BODY")).await;
        let DigestOutcome::Written(id) = svc.ensure_digest(user, session, false).await else {
            panic!("expected a written digest");
        };
        let detail = svc
            .digest_detail(user, id)
            .await
            .expect("detail")
            .expect("row");
        assert_eq!(detail["kind"], "digest");
        assert_eq!(detail["origin"], "automatic");
        assert!(detail["content"].as_str().unwrap().contains("CLEAN BODY"));
        assert!(detail["project_label"].as_str().is_some());
        assert!(detail["revision"].as_str().is_some());

        // A foreign id is an indistinguishable None.
        let other = db
            .admin()
            .users
            .create(
                &format!("dg3-{}@example.com", Uuid::new_v4()),
                "Other",
                "local",
                Some(b"hash"),
            )
            .await
            .unwrap();
        assert!(
            svc.digest_detail(other, id)
                .await
                .expect("foreign")
                .is_none()
        );
    }
}

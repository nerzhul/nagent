//! `Agent` trait, `UserContext`, `AgentRegistry`, and the agent
//! implementations.
//!
//! the entire agent subsystem lives here so adding a new
//! agent is "one directory, one factory line, one feature line,
//! docs". The crate has zero dependency on `nagent-server` or
//! `sqlx`; per-user credentials flow through the [`SecretSource`]
//! trait and per-session document access flows through the
//! [`DocumentSource`] trait. Both are implemented in `nagent-server`
//! (the resolver + the document store) and threaded into
//! [`UserContext::new`] at the request boundary.
//!
//! ## Agent metadata for the LLM layer
//!
//! The LLM tool loop applies the "may this tool run without an
//! extra user confirmation?" rule generically via
//! [`Agent::requires_confirmation`]; it does not know about
//! `web_fetch` or any other agent by name. A new agent that wants
//! to participate in the rule declares it once in its
//! implementation.
//!
//! The "is this agent's output safe to surface to the user
//! verbatim?" rule (used by the indirect prompt-injection block in
//! `llm/tool_loop.rs`) lives at [`Agent::untrusted_output`]; the
//! default is `true` because every agent ingests remote content.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::egress::EgressPool;
use crate::services::{ServiceDef, ServiceRegistry};

/// Errors surfaced by [`Agent::invoke`].
///
/// Mapped to HTTP responses by the chat proxy so callers get an
/// informative status without internal details leaking.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The agent refused to run because the URL or arguments violated
    /// the sandbox policy (private IPs, oversized payload, …). Surfaces
    /// as `400 Bad Request`.
    #[error("sandbox denied: {0}")]
    SandboxDenied(String),
    /// The argument JSON did not match the agent's parameter schema.
    /// Surfaces as `400 Bad Request`.
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    /// The agent itself returned a non-recoverable failure (network
    /// error, timeout, parse error). Surfaces as `502 Bad Gateway`.
    #[error("agent failed: {0}")]
    AgentFailed(String),
    /// The upstream resource the agent tried to talk to returned an
    /// unexpected HTTP status. Surfaces as `502 Bad Gateway` with the
    /// upstream status echoed back.
    #[error("upstream returned {status}: {body}")]
    Upstream { status: u16, body: String },
    /// The response body was larger than the supplied `max_bytes`
    /// budget. The retry policy in the calling agent decides whether
    /// to retry with a larger budget; surfaces as a non-fatal
    /// signal rather than a hard `502`.
    #[error("response exceeded max_bytes={budget}")]
    ResponseExceeded { budget: usize },
    /// The agent tried to read a per-user credential but the user
    /// has not configured that (service, field) yet. Surfaced as a
    /// 4xx-class signal to the LLM so the chat UI can prompt the
    /// user to configure the integration; never logged at WARN.
    #[error("credentials not configured for service={service} field={field}")]
    CredentialsMissing { service: String, field: String },
    /// The persisted ciphertext for a credential failed AES-GCM
    /// authentication. Almost always means
    /// `[auth.credentials].key` was rotated without re-encrypting
    /// the rows; the row is now unrecoverable.
    #[error("credentials decrypt failed for service={service} field={field}")]
    CredentialsDecryptFailed { service: String, field: String },
    /// The upstream API rate-limited the call (GitHub 403/429 with
    /// `X-RateLimit-Remaining: 0`). The `hint` carries the
    /// `Retry-After` / `X-RateLimit-Reset` information so the LLM
    /// can tell the user when to retry. Surfaces as a 429-class
    /// signal; never logged at WARN.
    #[error("rate limited by upstream: {hint}")]
    RateLimited { hint: String },
}

/// What an agent needs from the auth subtree to read a per-user
/// secret. The crate boundary must not let agents see the raw DB
/// pool or the AES-GCM key; only the resolver implements this and
/// exposes the per-call `user_id` + `(service, field) → plaintext`
/// projection.
#[async_trait]
pub trait SecretSource: Send + Sync {
    /// Look up a single credential field for `user_id`. Returns
    /// `Ok(None)` when the field has not been configured; returns
    /// `Err` for missing-resolver (test contexts), decrypt failure,
    /// or DB error. The plain [`SecretString`] wrapper zeroises the
    /// backing buffer when dropped.
    async fn fetch(
        &self,
        user_id: Uuid,
        service: &str,
        field: &str,
    ) -> Result<Option<secrecy::SecretString>, AgentError>;
}

/// What an agent needs from the auth subtree to **write back**
/// refreshed per-user secrets.
///
/// Mirror image of [`SecretSource`]: the same crate boundary is
/// enforced (agents cannot reach the DB / key), the impl lives in
/// `nagent-server` next to the `CredentialResolver`, and the
/// [`UserContext`] `sink` field is `None` outside the chat-session
/// constructor so test contexts stay sink-free.
#[async_trait]
pub trait SecretSink: Send + Sync {
    /// Replace the supplied `(service, field) → plaintext` pairs
    /// atomically for `user_id`. The implementation must
    /// encrypt + UPSERT every row and write one audit row of
    /// kind `credential_access` (same as a read on the resolver
    /// side) so the audit log reads uniformly across reads and
    /// writes.
    ///
    /// `fields` is `&[(&str, secrecy::SecretString)]` so callers
    /// can hand the write-back path the same `SecretString` they
    /// received from [`SecretSource::fetch`] without an extra
    /// clone.
    async fn update(
        &self,
        user_id: Uuid,
        service: &str,
        fields: &[(&str, secrecy::SecretString)],
    ) -> Result<(), AgentError>;
}

/// What an agent needs from the documents subtree to fetch a single
/// uploaded document. The crate boundary must not let agents see
/// the cache directory layout; only the document store implements
/// this and exposes the read-by-name projection.
#[async_trait]
pub trait DocumentSource: Send + Sync {
    /// Fetch a document by `(user_id, chat_session_id, name)`.
    /// Returns `Err(AgentError::AgentFailed)` when the document is
    /// missing or not yet extracted; the agent surfaces the error
    /// verbatim to the LLM.
    async fn read(
        &self,
        user_id: Uuid,
        chat_session_id: Uuid,
        name: &str,
    ) -> Result<DocumentPayload, AgentError>;

    /// Truncation cap the agent applies to the returned text. The
    /// server reads its `[documents].max_extracted_chars` knob and
    /// surfaces it through this method so the agent does not have
    /// to know about the server config surface.
    fn max_extracted_chars(&self) -> usize;

    /// Per-call page-range read entry point. Implementations
    /// decrypt the requested pages from the per-doc encrypted
    /// `<uuid>/pages/` directory and cap the response at
    /// `max_pages_per_call` / `max_page_chars_per_call`. The
    /// default implementation falls back to [`Self::read`] +
    /// truncate, which keeps the trait extensible for downstream
    /// `DocumentSource` impls that have not yet ported to the
    /// per-page store.
    ///
    /// Returning `Ok(DocumentPayload::Range { .. })` is the
    /// preferred response; the default delegates to
    /// [`Self::read`] and packages the full text as a single-page
    /// range so the existing wire shape still carries the
    /// "showing X-Y of N" hint.
    async fn read_with_request(
        &self,
        user_id: Uuid,
        chat_session_id: Uuid,
        request: DocumentReadRequest,
    ) -> Result<DocumentPayload, AgentError> {
        let _ = request; // not used in the legacy path
        self.read(user_id, chat_session_id, &request.name).await
    }

    /// Resolve a document identifier (UUID or original filename)
    /// and read it. The default implementation is the same as
    /// [`Self::read_with_request`] — UUID-only contract, no
    /// filename fallback — to stay backwards-compatible with trait
    /// impls that have not opted in. The server-side
    /// [`StoreDocumentSource`](crate) overrides this to also match
    /// `(user, session, original_name)` so the LLM can pass the
    /// filename shown in the chat UI attachment card without
    /// having to discover the UUID first.
    ///
    /// Resolution order when overridden:
    /// 1. If `name_or_filename` parses as a UUID, look it up by
    ///    `(user, session, id)` — the existing path.
    /// 2. Otherwise, look it up by `(user, session, original_name)`
    ///    exact match. Multiple matches resolve to the most
    ///    recently uploaded row (deterministic by
    ///    `created_at DESC, id DESC`).
    /// 3. No match → `AgentError::InvalidArguments` with a hint
    ///    naming both valid inputs.
    ///
    /// `page_range` is forwarded verbatim; the override does not
    /// reinterpret it.
    async fn resolve_and_read(
        &self,
        user_id: Uuid,
        chat_session_id: Uuid,
        name_or_filename: &str,
        page_range: Option<PageRange>,
    ) -> Result<DocumentPayload, AgentError> {
        self.read_with_request(
            user_id,
            chat_session_id,
            DocumentReadRequest {
                name: name_or_filename.to_string(),
                page_range,
            },
        )
        .await
    }

    /// Hard cap on the number of pages one range-mode read may
    /// return. Configured by `[documents].max_pages_per_call`.
    fn max_pages_per_call(&self) -> u32;

    /// Hard cap on the total characters one range-mode read may
    /// return. Configured by `[documents].max_page_chars_per_call`.
    fn max_page_chars_per_call(&self) -> usize;
}

/// Parsed page range applied to a [`DocumentSource::read_with_request`]
/// call. Lives at the agents layer so the `DocumentSource` trait
/// can reference the type unconditionally — implementations that
/// have not migrated to the per-page store can simply ignore it
/// (the default `read_with_request` does exactly that).
///
/// Both bounds are 1-indexed to match the LLM-facing
/// `page_range` argument shape (`"3"`, `"3-7"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentReadRequest {
    pub name: String,
    pub page_range: Option<PageRange>,
}

/// Inclusive `[start, end]` 1-indexed page range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRange {
    pub start: u32,
    pub end_inclusive: u32,
}

/// Document payload returned by [`DocumentSource::read`] and
/// [`DocumentSource::read_with_request`].
///
/// Lives at the `agents` module (not under `read_document`) so the
/// `DocumentSource` trait can reference the type unconditionally —
/// the trait is compiled even when the `read-document-agent` cargo
/// feature is off.
///
/// Variants:
///
/// - `Overview` — full document summary returned when the LLM
///   calls `read_document(name)` with no `page_range`. Carries the
///   real `page_count`, a short `preview` (first ~2 000 chars),
///   and an optional table of contents. The LLM is told to make
///   follow-up calls with `page_range` to fetch specific pages.
/// - `Range` — the joined text of the requested pages plus the
///   applied range, capped at `max_pages_per_call` pages and
///   `max_page_chars_per_call` characters. The agent's response
///   envelope surfaces `pages X-Y of N` so the LLM knows how
///   much of the document is still unread.
/// - `FullText` — legacy mode used by the default
///   [`DocumentSource::read_with_request`] impl; the full document
///   text is returned verbatim (existing behaviour for
///   `.txt`/`.md`/`.log` files where pagination does not apply).
#[derive(Debug, Clone)]
pub struct DocumentPayload {
    pub id: Uuid,
    pub original_name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub page_count: Option<u32>,
    pub extracted_chars: u64,
    /// Number of pages whose text extraction failed at upload
    /// time (e.g. an unparseable ToUnicode CMap). Always 0 for
    /// plain-text rows. Surfaced in the overview envelope so
    /// the LLM can tell when a document is entirely unreadable
    /// and the preview is therefore empty.
    pub unreadable_pages: u32,
    pub shape: DocumentShape,
}

impl DocumentPayload {
    /// Build a `FullText` payload with the legacy shape — the
    /// extracted text is returned verbatim. Used by the default
    /// [`DocumentSource::read`] path and by `.txt`/`.md`/`.log`
    /// rows that have no per-page store.
    pub fn full_text(
        id: Uuid,
        original_name: String,
        mime: String,
        size_bytes: u64,
        page_count: Option<u32>,
        extracted_chars: u64,
        text: String,
    ) -> Self {
        Self {
            id,
            original_name,
            mime,
            size_bytes,
            page_count,
            extracted_chars,
            unreadable_pages: 0,
            shape: DocumentShape::FullText(text),
        }
    }

    /// Re-shape the payload while keeping the metadata fields.
    /// The agent side picks `Overview` / `Range` based on whether
    /// the LLM requested a `page_range`; the document store hands
    /// back a `FullText` payload first and then narrows it down
    /// once the encryption round-trip has succeeded.
    pub fn with_shape(mut self, shape: DocumentShape) -> Self {
        self.shape = shape;
        self
    }

    /// Mark the payload as carrying N unreadable pages (PDF
    /// only). The agent's overview envelope surfaces this count
    /// so the LLM knows when a document is entirely
    /// unparseable.
    pub fn with_unreadable_pages(mut self, unreadable: u32) -> Self {
        self.unreadable_pages = unreadable;
        self
    }

    /// Borrow the returned text regardless of the underlying
    /// shape. Range and FullText both carry the joined text;
    /// Overview carries the preview text in the same field.
    pub fn joined_text(&self) -> &str {
        match &self.shape {
            DocumentShape::FullText(s) | DocumentShape::Range(s) | DocumentShape::Overview(s) => s,
        }
    }
}

/// Underlying shape of a [`DocumentPayload`]. See the type-level
/// docs on [`DocumentPayload`] for the per-variant contract.
#[derive(Debug, Clone)]
pub enum DocumentShape {
    /// Overview-only payload. `String` is the short preview
    /// (~2 000 chars). The agent's response envelope surfaces the
    /// page count and the table-of-contents alongside this text.
    Overview(String),
    /// Range payload. `String` is the joined pages with per-page
    /// separators (`--- page N ---`). The agent's response
    /// envelope surfaces the applied range so the LLM knows what
    /// it received.
    Range(String),
    /// Full-document payload. `String` is the entire extracted
    /// text. The agent's response envelope surfaces `truncated`
    /// when the truncation cap fires.
    FullText(String),
}

/// What an agent needs from the memory subtree to read / write /
/// list / forget per-user long-term memories.
///
/// The crate boundary is the same shape as the other capability
/// traits: the agents crate never sees the raw `nagent_db::Db` or
/// the AES-GCM key. The implementation lives in `nagent-server`
/// (`UserDbMemorySource`, which holds an `Arc<CredentialsKey>` and
/// wraps `nagent_db::memories::Memories`).
///
/// Recall returns `DecryptedMemory` so the agents receive the
/// plaintext `value` / `notes` inside a `SecretString`; the per-
/// request plaintext lifetime is bounded by the calling scope
/// (the `UserContext::Drop` impl zeroises the secret cache, and the
/// `DecryptedMemory` itself is held only for the duration of the
/// `Agent::invoke` call).
#[async_trait]
pub trait MemorySource: Send + Sync {
    /// Persist one (plaintext) memory for `user_id`. The
    /// implementation encrypts `value` + `notes` with the server-
    /// side `[auth.credentials].key` (reusing the existing AES-256-
    /// GCM helpers from `nagent_server::credentials::crypto`) and
    /// upserts the row through `nagent_db::memories::Memories`.
    /// Returns the new (or pre-existing, on `(subject, predicate)`
    /// collision) memory id.
    async fn store(&self, user_id: Uuid, request: MemoryWriteRequest) -> Result<Uuid, AgentError>;

    /// Decrypt + return up to `limit` memories for `user_id`,
    /// optionally filtered by `subject` / `predicate` / `tags`
    /// (case-insensitive `LIKE` patterns with `%` wildcards).
    /// `limit` is hard-capped at the repository level
    /// (`memories::RECALL_HARD_LIMIT = 64`) so a corrupt row cannot
    /// drive unbounded decrypt work.
    async fn recall(
        &self,
        user_id: Uuid,
        subject: Option<&str>,
        predicate: Option<&str>,
        tags: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecryptedMemory>, AgentError>;

    /// List metadata for `user_id`, newest first. Metadata-only —
    /// the encrypted bytes are NOT returned (the SPA renders the
    /// Settings tab Memory list with `subject` / `predicate` /
    /// `tags` / `confidence` and a "Forget" button).
    async fn list_meta(&self, user_id: Uuid, limit: usize) -> Result<Vec<MemoryMeta>, AgentError>;

    /// Forget one memory by id. Cross-user attempts return
    /// `AgentError::AgentFailed("memory: cross-user forget refused")`
    /// so the LLM cannot tell "exists but other user" from "does
    /// not exist".
    async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<(), AgentError>;
}

/// Per-user skills source. Every
/// method takes the `user_id` first, so a cross-user access is
/// impossible by construction; the server-side adapter
/// (`UserDbSkillSource`) scopes the repository with
/// `store.for_user(user_id)`.
///
/// Skills are plaintext user-authored markdown (not a credential,
/// AGENTS.md §6); the adapter's audit rows carry the skill name
/// only, never the body.
#[async_trait]
pub trait SkillSource: Send + Sync {
    /// Enabled skills' metadata for `user_id`, in list order — the
    /// per-round injected block renders these.
    async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<SkillMeta>, AgentError>;

    /// Full skill for `user_id` + `name`. `Ok(None)` when absent or
    /// foreign-owned (indistinguishable, like the memory forget).
    async fn load(&self, user_id: Uuid, name: &str) -> Result<Option<Skill>, AgentError>;

    /// Persist one skill for `user_id`. `SaveSkillOutcome::Conflict`
    /// when the name is taken and the caller did not ask to
    /// overwrite.
    async fn save(&self, user_id: Uuid, skill: SkillWrite) -> Result<SaveSkillOutcome, AgentError>;
}

/// Metadata of one enabled skill — the per-round block lists
/// `name — description` pairs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillMeta {
    pub name: String,
    pub description: String,
}

/// Full skill row as returned by `load_skill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
}

/// Plaintext write input to [`SkillSource::save`]. Lives at the
/// agents layer (not under `nagent_db`) for the same layering reason
/// as [`MemoryWriteRequest`].
#[derive(Debug, Clone)]
pub struct SkillWrite {
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    /// `true` replaces an existing skill with the same name.
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveSkillOutcome {
    Created,
    Replaced,
    Conflict,
}

/// Plaintext input to [`MemorySource::store`].
///
/// Lives at the agents layer (not under `nagent_db`) because the
/// agents crate must not depend on `nagent_db` (the "agents do not
/// see the DB" layering rule, see `docs/architecture.md`
/// §Workspace layout). The `nagent-server` adapter encrypts each
/// `SecretString` field with the server-side
/// `[auth.credentials].key` and forwards the ciphertext to
/// `nagent_db::memories::Memories::upsert` as a
/// `nagent_db::NewMemoryRequest`.
#[derive(Clone)]
pub struct MemoryWriteRequest {
    pub subject: String,
    pub predicate: String,
    pub value: secrecy::SecretString,
    pub notes: Option<secrecy::SecretString>,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
}

impl std::fmt::Debug for MemoryWriteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryWriteRequest")
            .field("subject", &self.subject)
            .field("predicate", &self.predicate)
            .field("value", &"<redacted SecretString>")
            .field(
                "notes",
                &self.notes.as_ref().map(|_| "<redacted SecretString>"),
            )
            .field("tags", &self.tags)
            .field("confidence", &self.confidence)
            .field("source_session_id", &self.source_session_id)
            .field("source_kind", &self.source_kind)
            .finish()
    }
}

/// Decrypted view of one memory row. Returned by
/// [`MemorySource::recall`].
///
/// The `value` and `notes` fields are `SecretString` so the
/// plaintext buffer zeroises on drop. The struct itself is `Debug`
/// but the `Display` impl (and the `tracing` "value" field)
/// intentionally never prints the plaintext — same posture as
/// `BasicAuth::Debug`.
#[derive(Clone)]
pub struct DecryptedMemory {
    pub id: Uuid,
    pub subject: String,
    pub predicate: String,
    pub value: secrecy::SecretString,
    pub notes: Option<secrecy::SecretString>,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl std::fmt::Debug for DecryptedMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecryptedMemory")
            .field("id", &self.id)
            .field("subject", &self.subject)
            .field("predicate", &self.predicate)
            .field("value", &"<redacted SecretString>")
            .field(
                "notes",
                &self.notes.as_ref().map(|_| "<redacted SecretString>"),
            )
            .field("tags", &self.tags)
            .field("confidence", &self.confidence)
            .field("source_session_id", &self.source_session_id)
            .field("source_kind", &self.source_kind)
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Metadata-only view of a memory row. Returned by
/// [`MemorySource::list_meta`]. Mirrors the `nagent_db::MemoryMeta`
/// row shape verbatim; the `nagent-server` adapter does the trivial
/// field-for-field conversion so the agents crate never depends on
/// `nagent-db` (the "agents do not depend on nagent-db" layering
/// rule, see `docs/architecture.md` §"Workspace layout").
#[derive(Debug, Clone)]
pub struct MemoryMeta {
    pub id: Uuid,
    pub subject: String,
    pub predicate: String,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Per-project learned-memory source.
/// Every method takes the `user_id` first, so a cross-user access is
/// impossible by construction; the server-side adapter scopes the
/// repository with `store.for_user(user_id)`.
///
/// The content is encrypted at rest with the server-side
/// `[auth.credentials].key` (a secret stored in project memory is a
/// secret at rest, AGENTS.md §6); decryption happens in-process in
/// the adapter. The `project_key` identifies the project (a
/// normalized remote URL or a canonical path) and is resolved
/// server-side — the agents crate never shells out to git.
#[async_trait]
pub trait ProjectMemorySource: Send + Sync {
    /// Persist one (plaintext) learned fact for `user_id` under
    /// `project_key`. The implementation encrypts `content` and
    /// appends the row through `nagent_db::project_memories`. Returns
    /// the new memory id.
    async fn store(
        &self,
        user_id: Uuid,
        request: ProjectMemoryWriteRequest,
    ) -> Result<Uuid, AgentError>;

    /// Decrypt + return up to `limit` learned facts for `user_id`
    /// under `project_key`, optionally filtered by `kind`. When
    /// `query` is `Some`, the adapter BM25-ranks the decrypted
    /// entries against it (the `project_recall` agent); when `None`,
    /// the entries come back in `confidence DESC, last_used_at DESC`
    /// order (the auto-injected block). `limit` is hard-capped at the
    /// repository level (`project_memories::RECALL_HARD_LIMIT`).
    async fn recall(
        &self,
        user_id: Uuid,
        project_key: &str,
        query: Option<&str>,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecryptedProjectMemory>, AgentError>;

    /// The auto-injected-block recall (plan 1797586592010 §3.3):
    /// identical ordering + freshness bump to [`Self::recall`], but
    /// `kind = "digest"` rows are excluded — digests have their own
    /// fenced `<project_session_digest>` block and must not crowd
    /// out facts / gotchas inside the `<project_memory>` block.
    async fn recall_injectable(
        &self,
        user_id: Uuid,
        project_key: &str,
        limit: usize,
    ) -> Result<Vec<DecryptedProjectMemory>, AgentError>;

    /// The latest digest of `project_key` whose `source_session_id`
    /// differs from `exclude_session_id` — the cross-session handoff
    /// lookup (plan §3.3). Ordering is the digest revision (not
    /// confidence), so decay never hides the latest handoff.
    /// `Ok(None)` when the project has no other-session digest.
    async fn latest_digest(
        &self,
        user_id: Uuid,
        project_key: &str,
        exclude_session_id: Option<&str>,
    ) -> Result<Option<DecryptedProjectMemory>, AgentError>;

    /// Forget one project memory by id. Cross-user attempts return
    /// `AgentError::AgentFailed` so the LLM cannot tell "exists but
    /// other user" from "does not exist".
    async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<(), AgentError>;
}

/// Plaintext input to [`ProjectMemorySource::store`]. Lives at the
/// agents layer (not under `nagent_db`) for the same layering reason
/// as [`MemoryWriteRequest`]; the `nagent-server` adapter encrypts
/// `content` with the server-side `[auth.credentials].key`.
#[derive(Clone)]
pub struct ProjectMemoryWriteRequest {
    pub project_key: String,
    /// One of `fact` / `gotcha` / `decision` / `digest`.
    pub kind: String,
    pub content: secrecy::SecretString,
    pub confidence: f32,
    pub source_session_id: Option<String>,
}

impl std::fmt::Debug for ProjectMemoryWriteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectMemoryWriteRequest")
            .field("project_key", &self.project_key)
            .field("kind", &self.kind)
            .field("content", &"<redacted SecretString>")
            .field("confidence", &self.confidence)
            .field("source_session_id", &self.source_session_id)
            .finish()
    }
}

/// Decrypted view of one project memory row. Returned by
/// [`ProjectMemorySource::recall`]. The `content` field is a
/// `SecretString` so the plaintext buffer zeroises on drop; the
/// `Debug` impl never prints it (same posture as [`DecryptedMemory`]).
#[derive(Clone)]
pub struct DecryptedProjectMemory {
    pub id: Uuid,
    pub project_key: String,
    pub kind: String,
    pub content: secrecy::SecretString,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl std::fmt::Debug for DecryptedProjectMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecryptedProjectMemory")
            .field("id", &self.id)
            .field("project_key", &self.project_key)
            .field("kind", &self.kind)
            .field("content", &"<redacted SecretString>")
            .field("confidence", &self.confidence)
            .field("source_session_id", &self.source_session_id)
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// One reminder row as the agents layer sees it. The server-side [`ReminderSource`] adapter maps the
/// `nagent_db::reminders` row onto this shape; the agents crate never
/// touches the DB directly.
#[derive(Debug, Clone)]
pub struct ReminderItem {
    pub id: Uuid,
    /// The bubble text the user will see when the reminder fires
    /// ("call Alice").
    pub message: String,
    pub fire_at: chrono::DateTime<chrono::Utc>,
    /// `pending` / `fired` / `cancelled`.
    pub status: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub fired_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Persistent reminder store capability.
/// Implemented server-side over the `reminders` table; the agents crate only sees this trait, keeping the crate
/// boundary clean (same pattern as [`MemorySource`]). Every method is
/// scoped to `user_id`.
#[async_trait]
pub trait ReminderSource: Send + Sync {
    /// Persist one fresh `pending` reminder for `user_id`. The
    /// implementation enforces the per-user pending cap and the
    /// message-length cap (the agent layer validates the arguments
    /// first; the adapter is the last line of defence). Returns the
    /// new row.
    async fn set(
        &self,
        user_id: Uuid,
        message: &str,
        fire_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<ReminderItem, AgentError>;

    /// The user's reminders for the activity center / the
    /// `reminder_list` agent. Cancelled rows stay hidden unless
    /// `include_cancelled`.
    async fn list(
        &self,
        user_id: Uuid,
        include_cancelled: bool,
    ) -> Result<Vec<ReminderItem>, AgentError>;

    /// Cancel one `pending` reminder. `Ok(false)` covers "already
    /// fired", "already cancelled" AND "not your row" — a probing
    /// caller cannot tell the cases apart (the cross-user pattern
    /// [`MemorySource::forget`] uses).
    async fn cancel(&self, user_id: Uuid, id: Uuid) -> Result<bool, AgentError>;
}

/// One in-memory timer as the agents layer sees it. Timers are deliberately NOT persisted in v1: the plan
/// keeps them server-side in memory ("the user is on the same
/// browser"), so a server restart drops them — the same trade-off the
/// plan accepted for v1.
#[derive(Debug, Clone)]
pub struct TimerItem {
    pub id: Uuid,
    pub message: String,
    pub fire_at: chrono::DateTime<chrono::Utc>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// In-memory timer capability. Implemented
/// server-side by the `TimerStore` shared by the agents, the boot
/// supervisor and the activity-center routes; the agents crate only
/// sees this trait. Every method is scoped to `user_id`.
#[async_trait]
pub trait TimerSource: Send + Sync {
    /// Register one timer for `user_id`. The implementation enforces
    /// the per-user timer cap and the message-length cap. Returns the
    /// new entry.
    async fn set(
        &self,
        user_id: Uuid,
        message: &str,
        fire_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<TimerItem, AgentError>;

    /// The user's live timers (not yet fired, not cancelled).
    async fn list(&self, user_id: Uuid) -> Result<Vec<TimerItem>, AgentError>;

    /// Cancel one timer. `Ok(false)` when the id is unknown or owned
    /// by another user (indistinguishable, same posture as
    /// [`ReminderSource::cancel`]).
    async fn cancel(&self, user_id: Uuid, id: Uuid) -> Result<bool, AgentError>;
}

/// Outcome of [`Agent::requires_confirmation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationDecision {
    /// The call is allowed without an extra confirmation step.
    Allow,
    /// The call needs an explicit user confirmation before it can
    /// proceed. The message is surfaced to the LLM verbatim as the
    /// `role: "tool"` content; the LLM is expected to ask the user
    /// in plain text and the next round will see `Allow`.
    NeedsConfirmation { reason: String },
}

impl ConfirmationDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, ConfirmationDecision::Allow)
    }
}

/// Declarative baseline for an agent's confirmation policy.
/// Declared on the [`AgentDescriptor`] via the `confirm:` clause of
/// the `agent_descriptor!` macro; the agent's `requires_confirmation`
/// impl reads it through [`baseline_confirmation`] as the default and
/// refines on top when the policy is argument-aware
/// ([`ConfirmPolicy::OnArgs`]). The declaration site is the single
/// reviewable policy surface: `descriptor_table_tests` asserts the
/// declaration and the enforcement never drift for any registered
/// agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmPolicy {
    /// Never ask — the call is side-effect-free or trivially
    /// reversible. Examples: calculate, unit_convert, get_datetime,
    /// search_tools.
    Never,
    /// Always ask — every call parks for explicit user approval.
    /// Examples: email_send, save_skill, local_delete_file.
    Always,
    /// Ask on read — reading sensitive data requires confirmation.
    /// Examples: email_list_inbox, caldav_list_events, memory_recall.
    OnRead,
    /// Ask on write — mutating state requires confirmation.
    /// Examples: caldav_create_event, memory_store.
    OnWrite,
    /// The policy depends on the call arguments — the agent keeps a
    /// custom `requires_confirmation` impl that refines on top.
    /// Examples: web_fetch (host allowlist), local_exec (argv check),
    /// GitHub account pickers.
    OnArgs,
}

impl ConfirmPolicy {
    /// Wire name used by `GET /v1/agents` (`"never"` etc.).
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfirmPolicy::Never => "never",
            ConfirmPolicy::Always => "always",
            ConfirmPolicy::OnRead => "on_read",
            ConfirmPolicy::OnWrite => "on_write",
            ConfirmPolicy::OnArgs => "on_args",
        }
    }
}

/// Build a [`ConfirmationDecision`] from a descriptor's declarative
/// baseline. Used by agents whose confirmation policy is fully
/// described by their [`ConfirmPolicy`] — no argument-aware refinement
/// needed. Agents that keep a custom impl (the `OnArgs` posture) do
/// not call this.
pub fn baseline_confirmation(policy: ConfirmPolicy, agent_name: &str) -> ConfirmationDecision {
    match policy {
        ConfirmPolicy::Never => ConfirmationDecision::Allow,
        ConfirmPolicy::Always => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} requires explicit user approval"),
        },
        ConfirmPolicy::OnRead => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} reads sensitive data — confirm to proceed"),
        },
        ConfirmPolicy::OnWrite => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} modifies state — confirm to proceed"),
        },
        ConfirmPolicy::OnArgs => ConfirmationDecision::NeedsConfirmation {
            reason: "default-deny: argument-aware policy — see agent impl".into(),
        },
    }
}

/// One registered chat agent.
///
/// `Send + Sync` is required because `AppState` is cloned into every
/// axum handler task; the registry is shared across all of them.
///
/// the LLM-facing surface is now a single
/// meta-agent ([`crate::agents::tool_search::ToolSearchAgent`])
/// plus a per-round BM25 pre-selection (see
/// [`crate::tools_router::ToolsRouter`]) plus the per-session
/// discovered-tools set on the server. All other registered
/// agents are reached through `search_tools` (or directly when
/// the router pre-selects them on a clear-fit query). The trait
/// shape is unchanged: a new agent just adds a descriptor entry,
/// and the round-level builder picks it up automatically.
#[async_trait]
pub trait Agent: Send + Sync {
    /// Stable, lowercase name used in the `tools[].function.name`
    /// field. Must be unique
    /// per registry instance.
    fn name(&self) -> &str;

    /// One-line human-readable description of what the agent does.
    /// Sent to the LLM as `tools[].function.description`.
    fn description(&self) -> &str;

    /// JSON-Schema describing the agent's arguments. Sent to the LLM
    /// as `tools[].function.parameters`. The shape should be the
    /// standard `{ "type": "object", "properties": {...}, "required":
    /// [...] }`; OpenAI-compatible models expect this format
    /// verbatim.
    fn parameters_schema(&self) -> Value;

    /// v2 typed blueprint ports: JSON
    /// Schema describing the agent's result, used by the blueprint
    /// runtime to derive the `tool.<agent>` node's typed output
    /// ports. The shape is `{ "properties": { port: {type, ...} },
    /// "x-extract": { port: "<json-pointer>" } }` where each pointer
    /// is resolved (RFC 6901) against the agent's `{ok, data}` result
    /// envelope after `invoke`; a pointer that misses (schema drift)
    /// drops that port and falls back to the text output + a recorded
    /// warning. `None` (the default) = no typed output ports — the
    /// node keeps its single text `out` channel.
    fn output_schema(&self) -> Option<Value> {
        None
    }

    /// Execute the agent with the supplied arguments and return a
    /// JSON-encoded string. The string is fed back to the LLM as
    /// `role: "tool"` `content` — JSON keeps it parseable, lets the
    /// LLM pick the fields it cares about, and matches what
    /// OpenAI's Python SDK produces for a tool result.
    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError>;

    /// Per-call policy: should the LLM tool loop refuse to dispatch
    /// this call without an extra user confirmation step? Default
    /// is `NeedsConfirmation` for every agent — `web_fetch` overrides
    /// this to enforce the indirect prompt-injection rule (plan #10).
    ///
    /// Stage 2 (descriptor policy): descriptor-registered agents
    /// declare their baseline on `AgentDescriptor::confirm`
    /// ([`ConfirmPolicy`]) and read it through [`baseline_confirmation`];
    /// argument-aware agents (`OnArgs`) keep a custom impl that
    /// refines on top. Agents pushed outside the descriptor table
    /// keep the default-deny posture below.
    ///
    /// this is now strictly per-call — every
    /// gated call requires a fresh user click. The previous
    /// two-step pattern (first call refuses, same-turn re-call
    /// allows) is closed at every override. The only click-skip
    /// path is the session-wide "Toujours pour cette session"
    /// override, and that bypass lives in the tool loop's
    /// `force_allow` check (which consults
    /// [`Agent::allow_session_override`] first so a tool can opt
    /// out of the bypass — e.g. `email_send`).
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "default-deny: every tool call requires explicit user approval".into(),
        }
    }

    /// Whether the session-wide override set ("Toujours pour
    /// cette session" on the approval card) is allowed to skip
    /// the inline approval card for this tool. Default = `true`.
    /// `SendAgent` overrides to `false` so `email_send` keeps the
    /// always-ask pin even after the user has clicked "Toujours
    /// pour cette session" — the server's `force_allow` short-
    /// circuit honours this flag.
    fn allow_session_override(&self) -> bool {
        true
    }

    /// Whether the **permanent** override (the per-user
    /// `tool_permissions` row persisted by the "Toujours autoriser"
    /// button) is allowed to skip the inline
    /// approval card for this tool across all future sessions.
    /// Default = `true`. `SendAgent` and destructive MCP tools
    /// override to `false` so they stay pinned to always-ask —
    /// the server's `force_allow` short-circuit honours this flag
    /// before consulting the persisted grant set.
    fn allow_permanent_override(&self) -> bool {
        true
    }

    /// Whether this agent's output is untrusted (default `true`).
    /// The LLM tool loop uses this to decide whether the agent's
    /// returned JSON should be wrapped in an untrusted-input fence
    /// before being sent back to the model. Agents that produce
    /// structured, deterministic output (date math, unit conversion)
    /// declare `untrusted: false` on their [`agent_descriptor`]
    /// registration and implement this method as
    /// `Self::DESCRIPTOR.untrusted_output` — the descriptor const
    /// is the single declaration site, and `descriptor_table_tests` locks the two together
    /// for every registered agent. Agents pushed outside the
    /// descriptor table (`push_agent_boxed`) keep a hand-written
    /// override.
    fn untrusted_output(&self) -> bool {
        true
    }

    /// Extra indexable terms the BM25 pre-selection router should
    /// associate with this agent. Default = empty. Agents whose
    /// `name()` and `description()` already cover the obvious
    /// search terms (e.g. `get_weather`, `wikipedia`) leave this
    /// alone; agents whose canonical name does not match the
    /// natural-language query ("weather", "météo") list a few
    /// synonyms here so the router pre-selects them without
    /// forcing the LLM through `search_tools` first.
    fn keywords(&self) -> &'static [&'static str] {
        &[]
    }

    /// Post-build wiring hook called once per agent right after
    /// the registry is built. Default = no-op. The
    /// [`ToolSearchAgent`](crate::agents::tool_search::ToolSearchAgent)
    /// overrides this to attach the [`crate::tools_router::ToolsRouter`]
    /// the registry was indexed against, so its `invoke` can do
    /// the actual BM25 walk. The default keeps the trait free of
    /// any router / wiring concept for the (large) majority of
    /// agents that never need it.
    fn wire_router(&self, _router: std::sync::Arc<crate::tools_router::ToolsRouter>) {}
}

/// Per-call context handed to every [`Agent::invoke`]. Cheap to
/// construct (the `SecretCache` allocates one DashMap); the `Drop`
/// impl zeroises the cache so plaintexts never outlive the request.
///
/// Constructed once per LLM tool round so each call has its own
/// cache — no long-lived plaintext cache anywhere in the process.
pub struct UserContext {
    user_id: Uuid,
    services: Arc<ServiceRegistry>,
    /// `None` for `for_tests()` contexts (no resolver wired) and
    /// for any agent path that has not been wired with a resolver.
    /// When `None`, [`UserContext::secret`] returns
    /// `CredentialsMissing` without touching the DB.
    resolver: Option<Arc<dyn SecretSource>>,
    /// `None` for `for_tests()` contexts and any agent path that
    /// has not been wired with a sink. When
    /// `None`, [`UserContext::update_secret`] returns
    /// `AgentFailed("credential sink not wired in this context")`
    /// so refresh-style agents fail closed outside the chat-session
    /// constructor.
    sink: Option<Arc<dyn SecretSink>>,
    /// `None` for `for_tests()` contexts and any path that has
    /// not been wired with a memory source (the LLM tool loop
    /// outside the chat-session constructor, integration tests
    /// that do not exercise the memory subsystem). When `None`, the memory
    /// agents fail closed with
    /// `AgentError::AgentFailed("memory: source not wired in this
    /// context")`.
    ///
    /// Mirrors the `resolver` / `sink` pattern: production code
    /// that owns a `MemorySource` attaches it once at the chat
    /// boundary, and the four memory agents (`memory_store`,
    /// `memory_recall`, `memory_list`, `memory_forget`) reach for
    /// it through [`UserContext::memories`].
    memories: Option<Arc<dyn MemorySource>>,
    /// Per-user skills source, attached
    /// by the tool loop the same way as `memories`. `None` when the
    /// subsystem is killed (`SKILLS_ENABLED=false` /
    /// `LLM_ALLOW_USER_SKILLS=false`); the `load_skill` /
    /// `save_skill` agents then fail closed.
    skills: Option<Arc<dyn SkillSource>>,
    /// Per-project learned-memory source, attached by the tool loop the same way as `memories`.
    /// `None` when the subsystem is killed
    /// (`LLM_ALLOW_USER_MEMORY=false`) or no credentials key / DB is
    /// wired; the `project_memory_*` / `project_recall` agents then
    /// fail closed.
    project_memories: Option<Arc<dyn ProjectMemorySource>>,
    /// Resolved `project_key` for the request's attached sandbox
    /// : a normalized remote URL
    /// (`git:<host>/<owner>/<repo>`) or `path:<canonical root>` for
    /// non-git roots. Resolved server-side (the agents crate has no
    /// git helpers) and attached by the tool loop; `None` when no
    /// sandbox is attached or the project cannot be identified.
    project_key: Option<String>,
    cache: crate::agents::credential_cache::SecretCache,
    /// Active chat session id, when the agent was invoked from the
    /// `/v1/chat/completions` tool loop. The id is propagated from
    /// the browser's `X-Chat-Session-Id` header; agents that are
    /// scoped to a single conversation (currently `read_document`)
    /// read it via [`UserContext::chat_session_id`].
    ///
    /// `None` for test contexts (no invoke route exists in any
    /// build, AGENTS.md §9); the `read_document` agent panics with a
    /// clear error when this is `None`.
    chat_session_id: Option<Uuid>,
    /// Per-turn list of agent names invoked earlier. Cleared at the
    /// start of every chat-completions turn by the LLM tool loop;
    /// `web_fetch`'s `requires_confirmation` impl uses it to enforce
    /// the indirect prompt-injection rule.
    invoked_this_turn: Vec<String>,
    /// Active per-user dev sandbox root for this request/run (plan
    /// 1796759253278), resolved + ownership-checked server-side from
    /// the client-sent sandbox id. `None` when no sandbox is attached.
    /// The `local_*` agents extend their `FsSandbox` with this root
    /// and may default `root` to it when the caller omits the arg.
    sandbox_root: Option<std::path::PathBuf>,
    /// Effective write capability inside the active sandbox (global
    /// lock ?? user pref ?? default true — resolved server-side).
    sandbox_write: bool,
    /// Effective exec capability inside the active sandbox.
    sandbox_exec: bool,
    /// Optional per-user disk-quota checker:
    /// write tools consult it before writing inside the active
    /// sandbox. `None` in test contexts — writes then skip the quota
    /// check (the confinement layers still apply).
    sandbox_quota: Option<Arc<dyn SandboxQuotaSource>>,
    /// Chat-session worktree lifecycle, attached by the tool loop the same way as the
    /// sandbox. `None` when `[sandboxes]` is off or the build has no
    /// auth DB — the `local_git_worktree` tool then fails closed with
    /// a clear error.
    chat_worktrees: Option<Arc<dyn ChatWorktreeSource>>,
    /// Spec-first-loop document source,
    /// attached by the tool loop the same way as `chat_worktrees`.
    /// `None` when `[specs]` is off or the sandboxes/auth subsystems
    /// are off — the `spec_write` tool then fails closed with a clear
    /// error.
    specs: Option<Arc<dyn SpecSource>>,
    /// Persistent reminder store,
    /// attached by the tool loop the same way as `memories`. `None`
    /// when `[reminders].enabled = false` or no auth DB is wired —
    /// the `reminder_*` agents then fail closed with a clear error.
    reminders: Option<Arc<dyn ReminderSource>>,
    /// In-memory timer store, attached by
    /// the tool loop next to `reminders`. `None` in the same cases —
    /// the `timer_*` agents then fail closed.
    timers: Option<Arc<dyn TimerSource>>,
    /// Per-request subtask LLM source, attached by the tool loop and the approval intercept
    /// over the caller's resolved upstream. `None` outside a chat
    /// turn — the `task_spawn` agent then fails closed with a clear
    /// error.
    subtask_llm: Option<Arc<dyn SubtaskLlmSource>>,
    /// Per-request subtask model resolver, attached by the tool loop
    /// and the approval intercept next to [`UserContext::subtask_llm`].
    /// `None` outside a chat turn — a `task_spawn` call carrying a
    /// `model` argument then fails closed, and a call without one
    /// falls back to the parent runner above.
    subtask_resolver: Option<Arc<dyn SubtaskLlmResolver>>,
}

/// Per-user disk-quota check for writes inside a dev sandbox (plan
/// 1796759253278). Implemented server-side over the `sandboxes` table
/// + `base_dir`; the agents crate only sees this trait, keeping the
/// crate boundary clean (same pattern as [`SecretSource`]).
#[async_trait]
pub trait SandboxQuotaSource: Send + Sync {
    /// Refuse when writing `incoming_bytes` more would push the user
    /// over their total sandbox quota. `Err(reason)` is surfaced to
    /// the LLM as a tool error (sizes only, never paths content).
    async fn check_write(&self, user_id: Uuid, incoming_bytes: u64) -> Result<(), String>;
}

/// Chat-session worktree lifecycle.
/// Implemented server-side over `sandboxes/chat_worktree.rs` — the
/// agents crate only sees this trait, keeping the crate boundary
/// clean (same pattern as [`SandboxQuotaSource`]). Every method is
/// scoped to `(user_id, session_id)` and resolves the sandbox from
/// the session's own binding server-side: the LLM never sends a
/// sandbox id, a worktree path, or a git argv — only a repo `dest`
/// (validated against the clone list) and an optional `base` ref.
#[async_trait]
pub trait ChatWorktreeSource: Send + Sync {
    /// Create the chat worktree of `session_id` from the clone `dest`
    /// (based on `base`, default the clone HEAD). Metadata envelope
    /// only — never file contents.
    async fn create(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        dest: &str,
        base: Option<&str>,
    ) -> Result<Value, AgentError>;

    /// The chat worktrees of the session's sandbox, each with its
    /// session binding, plus the repos available as `dest`.
    async fn list(&self, user_id: Uuid, session_id: Uuid) -> Result<Value, AgentError>;

    /// Remove the session's chat worktree (local verbs only, never
    /// pushed) and clear its binding row.
    async fn remove(&self, user_id: Uuid, session_id: Uuid) -> Result<Value, AgentError>;
}

/// Spec-first-loop document writes.
/// Implemented server-side over the `specs` table + the session's
/// worktree — the agents crate only sees this trait, keeping the crate
/// boundary clean (same pattern as [`ChatWorktreeSource`]). Every
/// method is scoped to `(user_id, session_id)` and the document path
/// is built server-side (`.nagent/specs/<id>.md` inside the session's
/// OWN worktree): the LLM never sends a path, a sandbox id or a stage,
/// and the stage machine (including the approved-section lock) is
/// enforced server-side.
#[async_trait]
pub trait SpecSource: Send + Sync {
    /// Write one section (`spec` | `plan` | `tasks`) of a spec
    /// document, creating the spec when `spec_id` is `None` (then
    /// `title` + `intake` are required), and opening the matching
    /// human review gate when `request_review` is set and the
    /// section's draft stage is open. Returns the envelope
    /// `{ok, spec_id, title, stage, path, review_opened}`.
    #[allow(clippy::too_many_arguments)]
    async fn write(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        spec_id: Option<Uuid>,
        title: &str,
        intake: Option<&str>,
        section: &str,
        body: &str,
        request_review: bool,
    ) -> Result<Value, AgentError>;
}

/// One non-streaming completion round for a nested subtask loop
/// (the `task_spawn` agent).
/// Implemented server-side over the CALLER's resolved upstream (same
/// provider, model and key as the parent turn): the agents crate has
/// no LLM plumbing, so the `task_spawn` agent reaches it through the
/// [`UserContext`] the same way it reaches credentials or memories.
/// The implementation owns the provider shaping (body adaptation and
/// the Anthropic wire translation); the agent only supplies the
/// messages + `tools=[]` and consumes the returned assistant message.
#[async_trait]
pub trait SubtaskLlmSource: Send + Sync {
    /// Run one non-streaming completion against the resolved
    /// upstream. `messages` is the subtask's isolated history (its
    /// own system prompt + task + tool exchanges — never the parent
    /// conversation); `tools` is the read-only tool surface. Returns
    /// the parsed assistant message object (`{role, content,
    /// tool_calls?}`).
    async fn complete(&self, messages: &[Value], tools: &[Value]) -> Result<Value, AgentError>;
}

/// One resolved subtask runner: the completion source plus the
/// effective `provider/model` full id it will run on (surfaced on the
/// approval card and in the fenced report).
pub struct SubtaskRunner {
    pub source: Arc<dyn SubtaskLlmSource>,
    pub model: String,
}

/// Per-spawn subtask model selection, attached to the [`UserContext`]
/// by the server (which owns the provider catalog, the per-user
/// preferences and the operator config — the agents crate has no LLM
/// plumbing). The implementation applies the selection ladder
/// (tool argument > per-user preference > operator default > parent
/// turn's model) and the operator allowlist; `Err` fails the spawn
/// closed with a tool error.
#[async_trait]
pub trait SubtaskLlmResolver: Send + Sync {
    /// Resolve the runner for one spawn. `model_hint` is the optional
    /// `model` tool argument (a `provider/model` full id or a bare
    /// model id meaning the `internal` provider).
    async fn resolve(&self, model_hint: Option<&str>) -> Result<SubtaskRunner, AgentError>;
}

impl std::fmt::Debug for UserContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserContext")
            .field("user_id", &self.user_id)
            .field("services", &self.services)
            .field("resolver", &self.resolver.as_ref().map(|_| "<resolver>"))
            .field("sink", &self.sink.as_ref().map(|_| "<sink>"))
            .field(
                "memories",
                &self.memories.as_ref().map(|_| "<memory source>"),
            )
            .field("skills", &self.skills.as_ref().map(|_| "<skill source>"))
            .field(
                "project_memories",
                &self
                    .project_memories
                    .as_ref()
                    .map(|_| "<project memory source>"),
            )
            .field("project_key", &self.project_key)
            .field("cache_entries", &self.cache.len())
            .field("chat_session_id", &self.chat_session_id)
            .field(
                "chat_worktrees",
                &self
                    .chat_worktrees
                    .as_ref()
                    .map(|_| "<chat worktree source>"),
            )
            .field("specs", &self.specs.as_ref().map(|_| "<spec source>"))
            .field(
                "reminders",
                &self.reminders.as_ref().map(|_| "<reminder source>"),
            )
            .field("timers", &self.timers.as_ref().map(|_| "<timer source>"))
            .field(
                "subtask_llm",
                &self.subtask_llm.as_ref().map(|_| "<subtask llm source>"),
            )
            .field(
                "subtask_resolver",
                &self
                    .subtask_resolver
                    .as_ref()
                    .map(|_| "<subtask llm resolver>"),
            )
            .field("invoked_this_turn", &self.invoked_this_turn)
            .finish()
    }
}

impl UserContext {
    /// Build a fresh context for one request. The caller owns the
    /// `ServiceRegistry` and `SecretSource` for the lifetime of the
    /// process (both live in `AppState`); we clone the `Arc`s into
    /// the per-request ctx.
    pub fn new(
        user_id: Uuid,
        services: Arc<ServiceRegistry>,
        resolver: Arc<dyn SecretSource>,
    ) -> Self {
        Self {
            user_id,
            services,
            resolver: Some(resolver),
            sink: None,
            memories: None,
            skills: None,
            project_memories: None,
            project_key: None,
            cache: crate::agents::credential_cache::SecretCache::new(),
            chat_session_id: None,
            invoked_this_turn: Vec::new(),
            sandbox_root: None,
            sandbox_write: true,
            sandbox_exec: true,
            sandbox_quota: None,
            chat_worktrees: None,
            specs: None,
            reminders: None,
            timers: None,
            subtask_llm: None,
            subtask_resolver: None,
        }
    }

    /// Test-only constructor that omits the credential resolver.
    ///
    /// Existing agent unit tests that ignore `ctx` (the vast
    /// majority) call this and keep working without a database.
    /// Tests that exercise `ctx.secret(...)` must use the real
    /// [`UserContext::new`] with a wired resolver.
    pub fn for_tests(user_id: Uuid, services: Arc<ServiceRegistry>) -> Self {
        Self {
            user_id,
            services,
            resolver: None,
            sink: None,
            memories: None,
            skills: None,
            project_memories: None,
            project_key: None,
            cache: crate::agents::credential_cache::SecretCache::new(),
            chat_session_id: None,
            invoked_this_turn: Vec::new(),
            sandbox_root: None,
            sandbox_write: true,
            sandbox_exec: true,
            sandbox_quota: None,
            chat_worktrees: None,
            specs: None,
            reminders: None,
            timers: None,
            subtask_llm: None,
            subtask_resolver: None,
        }
    }

    /// Constructor used by the LLM tool loop for one chat-completion
    /// request. `chat_session_id` is propagated from the browser's
    /// `X-Chat-Session-Id` header so per-session agents (currently
    /// `read_document`) can scope their queries.
    pub fn for_chat_session(
        user_id: Uuid,
        services: Arc<ServiceRegistry>,
        resolver: Option<Arc<dyn SecretSource>>,
        sink: Option<Arc<dyn SecretSink>>,
        chat_session_id: Uuid,
    ) -> Self {
        Self {
            user_id,
            services,
            resolver,
            sink,
            memories: None,
            skills: None,
            project_memories: None,
            project_key: None,
            cache: crate::agents::credential_cache::SecretCache::new(),
            chat_session_id: Some(chat_session_id),
            invoked_this_turn: Vec::new(),
            sandbox_root: None,
            sandbox_write: true,
            sandbox_exec: true,
            sandbox_quota: None,
            chat_worktrees: None,
            specs: None,
            reminders: None,
            timers: None,
            subtask_llm: None,
            subtask_resolver: None,
        }
    }

    /// Chat-session constructor with the [`MemorySource`] attached.
    /// The memory subsystem is
    /// optional — a build without the `memory-agent` cargo feature
    /// (or with the operator kill-switch
    /// `LLM_ALLOW_USER_MEMORY=false`) calls
    /// [`UserContext::for_chat_session`] and the `memory_*` agents
    /// simply never run. With the source wired, the four memory
    /// agents read / write the per-user encrypted store through
    /// [`UserContext::memories`].
    pub fn for_chat_session_with_memories(
        user_id: Uuid,
        services: Arc<ServiceRegistry>,
        resolver: Option<Arc<dyn SecretSource>>,
        sink: Option<Arc<dyn SecretSink>>,
        memory_source: Arc<dyn MemorySource>,
        chat_session_id: Uuid,
    ) -> Self {
        Self {
            user_id,
            services,
            resolver,
            sink,
            memories: Some(memory_source),
            skills: None,
            project_memories: None,
            project_key: None,
            cache: crate::agents::credential_cache::SecretCache::new(),
            chat_session_id: Some(chat_session_id),
            invoked_this_turn: Vec::new(),
            sandbox_root: None,
            sandbox_write: true,
            sandbox_exec: true,
            sandbox_quota: None,
            chat_worktrees: None,
            specs: None,
            reminders: None,
            timers: None,
            subtask_llm: None,
            subtask_resolver: None,
        }
    }

    /// Record that `name` was invoked in the current round. The
    /// two-step "first call refuses, second allows" pattern that
    /// used to read this back via `was_invoked` was closed by plan
    /// 1791834996882 (the same-tool shortcut was an LLM-mediated
    /// bypass); the field now only feeds the audit/debug trail.
    pub fn record_invocation(&mut self, name: &str) {
        if !self.invoked_this_turn.iter().any(|n| n == name) {
            self.invoked_this_turn.push(name.to_string());
        }
    }

    /// Active chat session id when the agent was invoked from the
    /// LLM tool loop. `None` for test contexts (no invoke route
    /// exists in any build, AGENTS.md §9).
    pub fn chat_session_id(&self) -> Option<Uuid> {
        self.chat_session_id
    }

    /// Active per-user dev sandbox root for this request (plan
    /// 1796759253278), resolved + ownership-checked server-side.
    /// `None` when no sandbox is attached to the session/task.
    pub fn sandbox_root(&self) -> Option<&std::path::Path> {
        self.sandbox_root.as_deref()
    }

    /// Whether writes inside the active sandbox are allowed for
    /// this user (global lock ?? user pref ?? default true).
    pub fn sandbox_write_allowed(&self) -> bool {
        self.sandbox_write
    }

    /// Whether exec inside the active sandbox is allowed.
    pub fn sandbox_exec_allowed(&self) -> bool {
        self.sandbox_exec
    }

    /// Attach the active sandbox to this context (server-side call
    /// after resolving the client-sent sandbox id).
    pub fn set_sandbox(
        &mut self,
        root: std::path::PathBuf,
        write: bool,
        exec_: bool,
        quota: Option<Arc<dyn SandboxQuotaSource>>,
    ) {
        self.sandbox_root = Some(root);
        self.sandbox_write = write;
        self.sandbox_exec = exec_;
        self.sandbox_quota = quota;
    }

    /// Quota check for a write of `incoming_bytes` inside the active
    /// sandbox. No-op when no quota source is wired (test contexts)
    /// or no sandbox is active — confinement still applies regardless.
    pub async fn check_sandbox_write_quota(&self, incoming_bytes: u64) -> Result<(), AgentError> {
        if let (Some(quota), Some(_root)) = (&self.sandbox_quota, &self.sandbox_root) {
            quota
                .check_write(self.user_id, incoming_bytes)
                .await
                .map_err(AgentError::SandboxDenied)?;
        }
        Ok(())
    }

    /// Chat-session worktree lifecycle. `None` when `[sandboxes]` is off or no auth DB is wired —
    /// the `local_git_worktree` tool fails closed in that case.
    pub fn chat_worktrees(&self) -> Option<&dyn ChatWorktreeSource> {
        self.chat_worktrees.as_deref()
    }

    /// Attach the chat-worktree lifecycle source (server-side call,
    /// same pattern as [`UserContext::set_sandbox`]).
    pub fn set_chat_worktrees(&mut self, source: Option<Arc<dyn ChatWorktreeSource>>) {
        self.chat_worktrees = source;
    }

    /// Borrow the wired spec-first-loop source. `None` when `[specs]` is off or the sandboxes/auth
    /// subsystems are off — the `spec_write` tool fails closed.
    pub fn specs(&self) -> Option<&dyn SpecSource> {
        self.specs.as_deref()
    }

    /// Attach the spec-first-loop source (server-side call, same
    /// pattern as [`UserContext::set_chat_worktrees`]).
    pub fn set_specs(&mut self, source: Option<Arc<dyn SpecSource>>) {
        self.specs = source;
    }

    /// Borrow the wired persistent-reminder store. `None` when the subsystem is not wired in this
    /// context (`[reminders].enabled = false` / no auth DB) — the
    /// `reminder_*` agents fail closed in that case.
    pub fn reminders(&self) -> Option<&dyn ReminderSource> {
        self.reminders.as_deref()
    }

    /// Attach the persistent-reminder source (server-side call, same
    /// pattern as [`UserContext::set_skills`]).
    pub fn set_reminders(&mut self, source: Option<Arc<dyn ReminderSource>>) {
        self.reminders = source;
    }

    /// Borrow the wired in-memory timer store. `None` in the same cases as [`UserContext::reminders`]
    /// — the `timer_*` agents fail closed.
    pub fn timers(&self) -> Option<&dyn TimerSource> {
        self.timers.as_deref()
    }

    /// Attach the in-memory timer source (server-side call, same
    /// pattern as [`UserContext::set_skills`]).
    pub fn set_timers(&mut self, source: Option<Arc<dyn TimerSource>>) {
        self.timers = source;
    }

    /// Borrow the wired [`SubtaskLlmSource`]. `None` outside a chat turn with a resolved upstream —
    /// the `task_spawn` agent fails closed.
    pub fn subtask_llm(&self) -> Option<&dyn SubtaskLlmSource> {
        self.subtask_llm.as_deref()
    }

    /// Attach the per-request subtask LLM source (server-side call,
    /// same pattern as [`UserContext::set_skills`]).
    pub fn set_subtask_llm(&mut self, source: Option<Arc<dyn SubtaskLlmSource>>) {
        self.subtask_llm = source;
    }

    /// Borrow the wired [`SubtaskLlmResolver`]. `None` outside a chat
    /// turn — see [`UserContext::subtask_resolver`].
    pub fn subtask_resolver(&self) -> Option<&dyn SubtaskLlmResolver> {
        self.subtask_resolver.as_deref()
    }

    /// Attach the per-request subtask model resolver (server-side
    /// call, same pattern as [`UserContext::set_subtask_llm`]).
    pub fn set_subtask_resolver(&mut self, resolver: Option<Arc<dyn SubtaskLlmResolver>>) {
        self.subtask_resolver = resolver;
    }

    /// The calling user's UUID. Agents can use it for audit rows
    /// outside the credential path (the credential resolver
    /// already records its own rows).
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub fn service_def(&self, id: &str) -> Option<&'static ServiceDef> {
        self.services.get(id)
    }

    /// Iterate every registered service (used by the LLM prompt to
    /// emit the configured-only integrations block).
    pub fn services(&self) -> &'static [ServiceDef] {
        self.services.list()
    }

    /// Resolve a single credential field for the calling user.
    ///
    /// Returns:
    /// - `Ok(Some(plaintext))` on hit (subsequent calls within the
    ///   same request hit the cache);
    /// - `Err(AgentError::CredentialsMissing)` when the field has
    ///   not been configured OR when no resolver is wired (test
    ///   contexts);
    /// - `Err(AgentError::CredentialsDecryptFailed)` when AES-GCM
    ///   authentication fails.
    pub async fn secret(
        &self,
        service: &str,
        field: &str,
    ) -> Result<Option<secrecy::SecretString>, AgentError> {
        let Some(resolver) = &self.resolver else {
            return Err(AgentError::CredentialsMissing {
                service: service.to_string(),
                field: field.to_string(),
            });
        };
        // First consult the per-request cache (mirrors the
        // historical behaviour so agent code can make multiple
        // `secret()` calls in one invocation without a DB round
        // trip).
        if let Some(cached) = self.cache.get(service, field) {
            return Ok(Some(cached));
        }
        match resolver.fetch(self.user_id, service, field).await {
            Ok(Some(plaintext)) => {
                self.cache.insert(service, field, plaintext.clone());
                Ok(Some(plaintext))
            }
            Ok(None) => Err(AgentError::CredentialsMissing {
                service: service.to_string(),
                field: field.to_string(),
            }),
            Err(e @ AgentError::CredentialsDecryptFailed { .. }) => Err(e),
            Err(other) => Err(other),
        }
    }

    /// Write back one or more `(field, plaintext)` rows under
    /// `service` for the calling user. The companion of [`Self::user`]; the impl is
    /// the inverse direction of [`SecretSource`] and lives next to
    /// it on the server side.
    ///
    /// Returns:
    /// - `Ok(())` after the new field set is persisted + audited;
    /// - `Err(AgentError::AgentFailed("credential sink not wired in
    ///   this context"))` when no sink is wired (test contexts);
    ///   the agent should surface the error
    ///   verbatim so the LLM tells the user to reconnect X via
    ///   `/settings/integrations`;
    /// - `Err(AgentError::AgentFailed)` for encrypt / DB errors
    ///   surfaced by the server-side impl.
    pub async fn update_secret(
        &self,
        service: &str,
        fields: &[(&str, secrecy::SecretString)],
    ) -> Result<(), AgentError> {
        let Some(sink) = &self.sink else {
            return Err(AgentError::AgentFailed(
                "credential sink not wired in this context".into(),
            ));
        };
        sink.update(self.user_id, service, fields).await
    }

    /// Borrow the wired [`MemorySource`].
    /// Returns `None` for any context that was not built with a
    /// memory source — test contexts and chat contexts where the
    /// operator disabled memory at boot
    /// (`LLM_ALLOW_USER_MEMORY=false`).
    ///
    /// The `memory_store` / `memory_list` / `memory_recall` /
    /// `memory_forget` agents refuse to run with
    /// `AgentError::AgentFailed("memory: source not wired in this
    /// context")` when this returns `None`, so the chat UI shows a
    /// clear "memory subsystem disabled" error rather than a
    /// confusing 500.
    pub fn memories(&self) -> Option<&dyn MemorySource> {
        self.memories.as_deref()
    }

    /// Borrow the wired [`SkillSource`]. `None` when the subsystem is not wired in this context —
    /// the `load_skill` / `save_skill` agents fail closed.
    pub fn skills(&self) -> Option<&dyn SkillSource> {
        self.skills.as_deref()
    }

    /// Attach the per-user skills source. Called by the LLM tool
    /// loop right after the context is built (same pattern as
    /// [`UserContext::set_sandbox`]).
    pub fn set_skills(&mut self, source: Option<Arc<dyn SkillSource>>) {
        self.skills = source;
    }

    /// Borrow the wired [`ProjectMemorySource`]. `None` when the subsystem is not wired in this
    /// context — the `project_memory_store` / `project_recall` /
    /// `project_memory_forget` agents fail closed.
    pub fn project_memories(&self) -> Option<&dyn ProjectMemorySource> {
        self.project_memories.as_deref()
    }

    /// The resolved `project_key` for the request's attached sandbox
    /// : a normalized remote URL
    /// (`git:<host>/<owner>/<repo>`) or `path:<canonical root>`.
    /// `None` when no sandbox is attached or the project cannot be
    /// identified — the project-memory agents then fail closed with a
    /// clear error instead of writing to an anonymous bucket.
    pub fn project_key(&self) -> Option<&str> {
        self.project_key.as_deref()
    }

    /// Attach the per-project learned-memory source + the resolved
    /// project key. Called by the LLM tool loop right after the
    /// context is built (same pattern as [`UserContext::set_skills`]).
    pub fn set_project_memories(
        &mut self,
        source: Option<Arc<dyn ProjectMemorySource>>,
        project_key: Option<String>,
    ) {
        self.project_memories = source;
        self.project_key = project_key;
    }
}

impl Drop for UserContext {
    fn drop(&mut self) {
        // Zeroise the in-memory plaintext cache. The
        // `SecretString::Drop` impl already wipes each entry;
        // clearing the inner map drives the `Drop` for every entry.
        self.cache.zeroize();
    }
}

/// Registry of every agent exposed by this server.
///
/// Cheap to clone (`Arc` inside) so it lives directly in `AppState`.
#[derive(Clone, Default)]
pub struct AgentRegistry {
    inner: Arc<AgentRegistryInner>,
}

#[derive(Default)]
struct AgentRegistryInner {
    /// Write-locked so agents can be registered / removed after
    /// the registry was shared into `AppState` (plan
    /// 1796030114001: per-user MCP servers are materialised into
    /// the global registry at CRUD time). All critical sections
    /// are short and never held across an `.await`.
    agents: std::sync::RwLock<Vec<Arc<dyn Agent>>>,
}

impl AgentRegistryInner {
    fn read_agents(&self) -> std::sync::RwLockReadGuard<'_, Vec<Arc<dyn Agent>>> {
        self.agents.read().expect("agent registry lock poisoned")
    }

    fn write_agents(&self) -> std::sync::RwLockWriteGuard<'_, Vec<Arc<dyn Agent>>> {
        self.agents.write().expect("agent registry lock poisoned")
    }
}

impl std::fmt::Debug for AgentRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentRegistry")
            .field(
                "agents",
                &self
                    .inner
                    .read_agents()
                    .iter()
                    .map(|a| a.name())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl AgentRegistry {
    /// Empty registry. Used when the `AGENTS_ENABLED` flag is off, the
    /// `web-agent` feature is off, or both — calling `.tools_schema()`
    /// on this returns `[]` so the proxy injects no `tools` field,
    /// and `/v1/agents` returns `[]`.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build a registry from the plain per-agent configs. The
    /// static [`AGENT_DESCRIPTORS`] table is walked per descriptor,
    /// each gated by its own cargo feature so a slim build drops
    /// the heavy machinery (one cargo feature per agent).
    ///
    /// `enabled` is the operator-controlled master switch; when
    /// `false` the function returns `Self::empty()` so the LLM
    /// proxy injects no `tools` field.
    ///
    /// `pool` is the shared `reqwest::Client` pool — every network
    /// agent is built with `EgressClient::from_shared_client(...)`
    /// against one of the pool's clients, so the connection pool
    /// and TLS roots stay warm across agents of the same policy
    /// class.
    ///
    /// A descriptor that returns `Err` from its `build` closure
    /// is logged at `warn` and skipped — the rest of the registry
    /// still loads. Several descriptors validate their config this
    /// way (local-fs / local-exec refuse an empty `allowed_roots`,
    /// skills refuse when `[skills].enabled = false`, and the
    /// Twelve Data stock agent refuses an empty `api_key`).
    pub fn from_config(
        cfgs: &crate::config::AgentConfigs,
        enabled: bool,
        pool: &EgressPool,
    ) -> Self {
        if !enabled {
            return Self::empty();
        }
        let mut registry = Self::empty();
        for descriptor in AGENT_DESCRIPTORS {
            match (descriptor.build)(cfgs, pool) {
                Ok(agent) => registry.push_agent_boxed(agent),
                Err(e) => {
                    tracing::warn!(
                        agent = descriptor.id,
                        feature = descriptor.feature,
                        error = %e,
                        "skipping agent descriptor: build failed"
                    );
                }
            }
        }
        registry
    }

    /// Push an additional agent that was constructed outside the
    /// static per-feature factory table (e.g. `read_document`, which
    /// needs a server-built `DocumentSource`, or the `mcp_*` agents
    /// materialised when a user registers a remote MCP server). The
    /// boxed trait object is converted to an `Arc<dyn Agent>` and
    /// appended under the write lock, so the mutation lands even
    /// when the registry was already shared (cloned into `AppState`).
    pub fn push_agent_boxed(&mut self, agent: Box<dyn Agent>) {
        let agent: Arc<dyn Agent> = Arc::from(agent);
        self.inner.write_agents().push(agent);
    }

    /// Remove every agent whose name starts with `prefix`, returning
    /// the number of agents removed. Used when a per-user MCP server
    /// is deleted and its `mcp_<server>_*` agents must leave the
    /// global registry.
    pub fn remove_prefix(&mut self, prefix: &str) -> usize {
        let mut agents = self.inner.write_agents();
        let before = agents.len();
        agents.retain(|a| !a.name().starts_with(prefix));
        before - agents.len()
    }

    /// Convenience wrapper that boxes a concrete agent and appends
    /// it. Used by [`Self::from_config`] for every per-feature agent
    /// and by the server-side glue layer for the `read_document`
    /// agent.
    pub fn push_agent<A: Agent + 'static>(&mut self, agent: A) {
        self.push_agent_boxed(Box::new(agent));
    }

    /// Snapshot every registered agent (cloned `Arc`s). Used by the
    /// test helpers, the boot log line, and the BM25 router build.
    /// Returns an owned `Vec` because the inner list now lives behind
    /// a `RwLock` (post-boot registration).
    pub fn iter(&self) -> Vec<Arc<dyn Agent>> {
        self.inner.read_agents().clone()
    }

    /// Post-build wiring hook. Walks every registered agent
    /// and hands it a clone of `router` so any meta-agent that
    /// consults a BM25 index (today: [`crate::agents::tool_search::ToolSearchAgent`])
    /// has the index in scope by the time the first
    /// `/v1/chat/completions` round starts. Agents that do not
    /// override [`Agent::wire_router`] receive the call as a
    /// no-op — the trait default keeps the trait free of any
    /// router concept for the (large) majority of agents that
    /// never need it. `None` for an empty registry (the loop is
    /// a no-op).
    pub fn wire_router(&self, router: std::sync::Arc<crate::tools_router::ToolsRouter>) {
        for agent in self.iter() {
            agent.wire_router(router.clone());
        }
    }

    /// Concise description used by `GET /v1/agents`. Schema details
    /// are intentionally omitted — the LLM sees the schema via the
    /// `tools` array, not the browser.
    pub fn list(&self) -> Vec<AgentSummary> {
        self.inner
            .read_agents()
            .iter()
            .map(|a| {
                let dummy_ctx =
                    UserContext::for_tests(Uuid::nil(), ServiceRegistry::empty().into_arc());
                // The descriptor table is the single declaration site
                // for the confirmation policy; agents pushed outside
                // the table have no declaration to surface. The
                // `name() == id` invariant is enforced by
                // `descriptor_table_tests`, so the join is exact.
                let confirm_policy = AGENT_DESCRIPTORS
                    .iter()
                    .find(|d| d.id == a.name())
                    .map(|d| d.confirm.as_str().to_string());
                AgentSummary {
                    name: a.name().to_string(),
                    description: a.description().to_string(),
                    untrusted_output: a.untrusted_output(),
                    requires_confirmation: !a
                        .requires_confirmation(&dummy_ctx, &Value::Null)
                        .is_allowed(),
                    confirm_policy,
                }
            })
            .collect()
    }

    /// Look up an agent by name. Returns `None` for unknown names so
    /// the proxy can synthesise a `role: "tool"` error message and let
    /// the LLM recover gracefully.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Agent>> {
        self.inner
            .read_agents()
            .iter()
            .find(|a| a.name() == name)
            .map(Arc::clone)
    }

    /// OpenAI-compatible `tools` array suitable for direct injection
    /// into the LLM request body. Empty when no agents are registered.
    pub fn tools_schema(&self) -> Vec<Value> {
        self.inner
            .read_agents()
            .iter()
            .map(|a| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": a.name(),
                        "description": a.description(),
                        "parameters": a.parameters_schema(),
                    },
                })
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.read_agents().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.read_agents().is_empty()
    }
}

/// Subset of an agent's metadata surfaced to the browser via
/// `GET /v1/agents`. The full JSON schema is intentionally not sent:
/// it is large, model-specific, and would needlessly leak LLM internals
/// to the UI layer.
#[derive(Debug, Clone, Serialize)]
pub struct AgentSummary {
    pub name: String,
    pub description: String,
    pub untrusted_output: bool,
    pub requires_confirmation: bool,
    /// Declarative confirmation policy name (`"never"` / `"always"` /
    /// `"on_read"` / `"on_write"` / `"on_args"`) from the agent's
    /// descriptor. `None` for agents pushed outside the descriptor
    /// table (`push_agent_boxed`): there is no declaration to surface.
    pub confirm_policy: Option<String>,
}

// One line per agent. Adding a new agent is:
//
// 1. create `crates/nagent-agents/src/agents/<name>.rs`,
// 2. add the agent's per-feature config to `crate::config::AgentConfigs`,
// 3. add the agent's `mod <name>;` declaration (cargo-feature gated)
//    to the sub-modules section below,
// 4. in the agent's own file, call [`agent_descriptor`] with the
//    agent type, its id, its cargo feature and its build closure —
//    this defines `Type::DESCRIPTOR`. Non-fenced (deterministic)
//    output declares `untrusted: false` on the same invocation;
//    the agent's `untrusted_output` impl then reads
//    `Self::DESCRIPTOR.untrusted_output` instead of a literal.
// 5. add one `Type::DESCRIPTOR` line (with its `#[cfg(feature)]`)
//    to [`AGENT_DESCRIPTORS`] below,
// 6. add the new agent's feature to the crate's `[features]` section
//    in `Cargo.toml` and to the `all-agents` meta-feature.
//
// The descriptor's `build` closure is invoked by
// [`AgentRegistry::from_config`] under the same `enabled`
// master switch as the historical hand-rolled `if cfg!(...)`
// chain, so a slim build that drops a feature compiles
// straight through the remaining descriptors.

/// Boxed error returned by an [`AgentDescriptor::build`] when the
/// agent's config is invalid. Lives as a type alias so the
/// signature of [`AgentDescriptor::build`] stays readable.
pub type AgentBuildError = Box<dyn std::error::Error + Send + Sync>;

/// Factory signature for [`AgentDescriptor::build`]. Kept as a type
/// alias so the field type stays readable (clippy::type_complexity).
pub type AgentBuildFn =
    fn(&crate::config::AgentConfigs, &EgressPool) -> Result<Box<dyn Agent>, AgentBuildError>;

/// Defines an agent's registration descriptor next to its own
/// `impl Agent` block: the agent owns its id, cargo feature and
/// build closure, and [`AGENT_DESCRIPTORS`] only references
/// `Type::DESCRIPTOR`.
///
/// The fencing policy is declared on the same invocation:
/// `agent_descriptor!(Type, id, "feature", untrusted: false, …)`
/// records `untrusted_output: false` on the descriptor. The agent's
/// `Agent::untrusted_output` implementation then reads the const
/// (`fn untrusted_output(&self) -> bool { Self::DESCRIPTOR.untrusted_output }`)
/// instead of hardcoding a literal, so the registration site stays
/// the single reviewable policy surface. Omitting the `untrusted:`
/// clause declares the trait default (`true` — output fenced).
///
/// Stage 2 adds the confirmation baseline the same way:
/// `agent_descriptor!(Type, id, "feature", confirm: never, …)` records
/// `confirm: ConfirmPolicy::Never` on the descriptor. Agents whose
/// policy is fully declarative read it through
/// [`baseline_confirmation`]; `OnArgs` agents keep a custom
/// `requires_confirmation` impl that refines on top. Omitting the
/// `confirm:` clause defaults to [`ConfirmPolicy::OnArgs`] — the
/// safest default, since it preserves the existing custom impls
/// (and the trait default-deny) unchanged.
macro_rules! agent_descriptor {
    ($agent:ident, $id:literal, $feature:literal, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, true, OnArgs, |$cfgs, $pool| $body }
    };
    ($agent:ident, $id:literal, $feature:literal, untrusted: $untrusted:literal, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, $untrusted, OnArgs, |$cfgs, $pool| $body }
    };
    ($agent:ident, $desc:ident, $id:literal, $feature:literal, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, $desc, $id, $feature, true, OnArgs, |$cfgs, $pool| $body }
    };
    ($agent:ident, $id:literal, $feature:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, true, $confirm, |$cfgs, $pool| $body }
    };
    ($agent:ident, $id:literal, $feature:literal, untrusted: $untrusted:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, $untrusted, $confirm, |$cfgs, $pool| $body }
    };
    ($agent:ident, $desc:ident, $id:literal, $feature:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, $desc, $id, $feature, true, $confirm, |$cfgs, $pool| $body }
    };
    ($agent:ident, $desc:ident, $id:literal, $feature:literal, untrusted: $untrusted:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, $desc, $id, $feature, $untrusted, $confirm, |$cfgs, $pool| $body }
    };
    ($agent:ident, $desc:ident, $id:literal, $feature:literal, $untrusted:literal, $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        impl $agent {
            pub const $desc: $crate::agents::AgentDescriptor = {
                fn build(
                    $cfgs: &$crate::config::AgentConfigs,
                    $pool: &$crate::egress::EgressPool,
                ) -> ::std::result::Result<
                    ::std::boxed::Box<dyn $crate::agents::Agent>,
                    $crate::agents::AgentBuildError,
                > {
                    $body
                }
                $crate::agents::AgentDescriptor {
                    id: $id,
                    feature: $feature,
                    untrusted_output: $untrusted,
                    confirm: $crate::agents::ConfirmPolicy::$confirm,
                    build,
                }
            };
        }
    };
}
pub(crate) use agent_descriptor;

/// Factory + identity for one agent. Owned by the agent itself as
/// `Type::DESCRIPTOR` (see the `agent_descriptor` macro);
/// [`AGENT_DESCRIPTORS`] only references those consts, so each
/// entry has no allocation cost.
pub struct AgentDescriptor {
    /// Agent id. Must match the `Agent::name()` of the
    /// constructed instance — the LLM tool loop uses it as the
    /// `function.name` in the OpenAI `tools` payload.
    pub id: &'static str,
    /// Cargo feature that must be on for this agent to compile.
    /// Surfaced for the `get_log` debug helper; not enforced
    /// at runtime because the table itself is `cfg`-gated.
    pub feature: &'static str,
    /// Declared fencing policy: whether this agent's output is wrapped in the
    /// untrusted-input fence before it goes back to the model.
    /// This is the single declaration site — the agent's
    /// `Agent::untrusted_output` implementation reads this const
    /// (`Self::DESCRIPTOR.untrusted_output`), and
    /// `descriptor_table_tests` asserts the two never drift for
    /// any registered agent. Agents pushed outside the table
    /// (`push_agent_boxed`: read_document, todo_write, task_spawn,
    /// MCP tools) declare the policy in their own impl block —
    /// there is no descriptor to read.
    pub untrusted_output: bool,
    /// Declarative confirmation baseline (stage 2): the posture the
    /// agent's `requires_confirmation` impl reads through
    /// [`baseline_confirmation`]. `OnArgs` (the default arm) means the
    /// policy is argument-aware and the agent keeps a custom impl —
    /// same posture as the trait default-deny, so an agent that never
    /// migrated is unaffected. `descriptor_table_tests` asserts the
    /// declaration and the enforcement never drift.
    pub confirm: ConfirmPolicy,
    /// Build a boxed instance from the global agent configs and
    /// the shared [`EgressPool`]. Returning `Err` is for agents
    /// whose config is invalid (a missing API key, an unparseable
    /// base URL, an empty allow-list); the registry skips the agent
    /// and logs a warning instead of exposing a tool that would
    /// fail every invoke. Descriptors that validate their config:
    /// local-fs / local-exec (empty `allowed_roots`), skills
    /// (`[skills].enabled = false`), and the Twelve Data stock agent
    /// (empty `api_key`).
    pub build: AgentBuildFn,
}

/// Static registry of every agent's own `DESCRIPTOR` const. Walked
/// by [`AgentRegistry::from_config`]; every entry is gated by its
/// own cargo feature so a slim build drops the heavy machinery
/// (one cargo feature per agent).
pub static AGENT_DESCRIPTORS: &[AgentDescriptor] = &[
    #[cfg(feature = "web-agent")]
    web_fetch::WebFetchAgent::DESCRIPTOR,
    // Plan B5: `link_preview` rides on the same `web-agent`
    // feature, the same `WebFetchAgentConfig` knobs, and the
    // same strict egress pool as `web_fetch` — it only reads
    // the first 256 KiB and extracts OG/Twitter meta.
    #[cfg(feature = "web-agent")]
    link_preview::LinkPreviewAgent::DESCRIPTOR,
    #[cfg(feature = "datetime-agent")]
    datetime_agent::DateTimeAgent::DESCRIPTOR,
    #[cfg(feature = "weather-agent")]
    weather_agent::WeatherAgent::DESCRIPTOR,
    #[cfg(feature = "stock-agent")]
    stock_agent::StockAgent::DESCRIPTOR,
    #[cfg(all(feature = "stock-agent-stooq", not(feature = "stock-agent")))]
    stock_agent_stooq::StockAgent::DESCRIPTOR,
    #[cfg(feature = "calculate-agent")]
    calculate_agent::CalculateAgent::DESCRIPTOR,
    #[cfg(feature = "unit-convert-agent")]
    unit_convert_agent::UnitConvertAgent::DESCRIPTOR,
    #[cfg(feature = "wikipedia-agent")]
    wikipedia_agent::WikipediaAgent::DESCRIPTOR,
    #[cfg(feature = "dictionary-agent")]
    dictionary_agent::DictionaryAgent::DESCRIPTOR,
    // the CalDAV plugin
    // ships six LLM tools (list / get / create / update /
    // delete / suggest_slots). They share the same `CalDavAgentConfig` and the
    // same per-call `CalDavClient` shape — built inside `invoke`
    // because credentials must be fresh per request.
    // `caldav_list_calendars` is NOT registered: it stays a
    // setup-only HTTP endpoint, so the LLM tool loop returns
    // "unknown tool" if it tries.
    #[cfg(feature = "caldav-agent")]
    caldav::list_events::ListEventsAgent::DESCRIPTOR,
    #[cfg(feature = "caldav-agent")]
    caldav::get_event::GetEventAgent::DESCRIPTOR,
    #[cfg(feature = "caldav-agent")]
    caldav::create_event::CreateEventAgent::DESCRIPTOR,
    #[cfg(feature = "caldav-agent")]
    caldav::update_event::UpdateEventAgent::DESCRIPTOR,
    #[cfg(feature = "caldav-agent")]
    caldav::delete_event::DeleteEventAgent::DESCRIPTOR,
    // `caldav_suggest_slots` — read-only gap computation
    // over the existing events; never writes (plan P2-7).
    #[cfg(feature = "caldav-agent")]
    caldav::suggest_slots::SuggestSlotsAgent::DESCRIPTOR,
    // X timeline agent. Read-only v1; refresh
    // is handled inside the agent itself when X returns 401
    // (locked decision). The shared client is `pool.public()`
    // because `api.x.com` is a public host (with the agent's
    // `allowlist` enforcing exactly that host).
    #[cfg(feature = "x-agent")]
    x_timeline::XTimelineAgent::DESCRIPTOR,
    // four memory agents (memory_store /
    // memory_recall / memory_list / memory_forget). They share the
    // `MemoryAgentConfig` knob (currently just `recalled_top_k`)
    // and the `MemorySource` capability (the per-request adapter
    // is wired by the chat-session constructor on the server
    // side). The agents themselves are stateless — every
    // store / recall / forget round-trips through the trait.
    #[cfg(feature = "memory-agent")]
    memory::MemoryStoreAgent::DESCRIPTOR,
    #[cfg(feature = "memory-agent")]
    memory::MemoryRecallAgent::DESCRIPTOR,
    #[cfg(feature = "memory-agent")]
    memory::MemoryListAgent::DESCRIPTOR,
    #[cfg(feature = "memory-agent")]
    memory::MemoryForgetAgent::DESCRIPTOR,
    // the three per-project learned-memory
    // agents (`project_memory_store` / `project_recall` /
    // `project_memory_forget`). Stateless — every round-trip goes
    // through `UserContext::project_memories()` + the resolved
    // `project_key`. Gated on the `LLM_ALLOW_USER_MEMORY` kill-switch
    // server-side (the source is simply not wired when off).
    #[cfg(feature = "project-memory-agent")]
    project_memory::ProjectMemoryStoreAgent::DESCRIPTOR,
    #[cfg(feature = "project-memory-agent")]
    project_memory::ProjectRecallAgent::DESCRIPTOR,
    #[cfg(feature = "project-memory-agent")]
    project_memory::ProjectMemoryForgetAgent::DESCRIPTOR,
    // the six reminder / timer chat agents
    // (`reminder_set` / `reminder_list` / `reminder_cancel` /
    // `timer_set` / `timer_list` / `timer_cancel`). Stateless — every
    // call round-trips through `UserContext::reminders()` /
    // `UserContext::timers()`. Gated on `[reminders].enabled`
    // server-side (the sources are simply not wired when off, and the
    // agents then fail closed).
    #[cfg(feature = "reminders-agent")]
    reminders::ReminderSetAgent::DESCRIPTOR,
    #[cfg(feature = "reminders-agent")]
    reminders::ReminderListAgent::DESCRIPTOR,
    #[cfg(feature = "reminders-agent")]
    reminders::ReminderCancelAgent::DESCRIPTOR,
    #[cfg(feature = "reminders-agent")]
    reminders::TimerSetAgent::DESCRIPTOR,
    #[cfg(feature = "reminders-agent")]
    reminders::TimerListAgent::DESCRIPTOR,
    #[cfg(feature = "reminders-agent")]
    reminders::TimerCancelAgent::DESCRIPTOR,
    // the two skill meta-agents
    // (`load_skill` read-only / `save_skill` confirm-on-write). Both
    // are stateless — every call round-trips through
    // `UserContext::skills()`. When `[skills].enabled = false`
    // (`SKILLS_ENABLED=false`) the build refuses so the registry
    // skips them (same warn-and-skip path as an invalid config).
    #[cfg(feature = "skills-agent")]
    skills::LoadSkillAgent::DESCRIPTOR,
    #[cfg(feature = "skills-agent")]
    skills::SaveSkillAgent::DESCRIPTOR,
    // `search_tools` meta-agent. The router
    // is wired post-construction by the server's boot path
    // (`AgentRegistry::wire_router`); the descriptor table only
    // shapes the agent's config and registers the name. The
    // tool loop treats it like every other agent — the generic
    // `agents.get(&name)` dispatch is unchanged.
    #[cfg(feature = "tool-search-agent")]
    tool_search::ToolSearchAgent::DESCRIPTOR,
    // IMAP/SMTP email agent family. v1 ships
    // six LLM tools (read + flag-set + draft + send). The wire
    // clients (`client_imap` / `client_smtp`) and the capability
    // traits are implemented; `nagent-server` installs the
    // per-process `EmailImap` / `EmailSmtp` impls at boot via
    // `set_email_imap_impl` / `set_email_smtp_impl`.
    //
    // The agents are constructed with `imap: None` /
    // `smtp: None` because the per-user secret resolver + the
    // `EmailImap` / `EmailSmtp` capability wiring lives in
    // `nagent-server`; the descriptor-level factory cannot
    // reach it. The agents read the process-wide impl slots at
    // invoke time, so an unwired build returns
    // `AgentError::AgentFailed("email: ... capability not wired
    // in this context")` — a clear, actionable error instead of
    // a silent success.
    #[cfg(feature = "email-agent")]
    email::list_inbox::ListInboxAgent::DESCRIPTOR,
    #[cfg(feature = "email-agent")]
    email::get_message::GetMessageAgent::DESCRIPTOR,
    #[cfg(feature = "email-agent")]
    email::search::SearchAgent::DESCRIPTOR,
    #[cfg(feature = "email-agent")]
    email::send::SendAgent::DESCRIPTOR,
    #[cfg(feature = "email-agent")]
    email::mark_read::MarkReadAgent::DESCRIPTOR,
    // `email_draft_reply` — saves a reply as an IMAP
    // draft (`APPEND`), never sends. Kept off the
    // `email_send` always-ask pin: a draft is reversible.
    #[cfg(feature = "email-agent")]
    email::draft_reply::DraftReplyAgent::DESCRIPTOR,
    // ten read-only GitHub tools. All share
    // the `GithubAgentConfig` and drain the shared
    // `pool.public()` client; each descriptor builds its own
    // `GithubClient` (own cache, same reqwest pool). Write
    // tools (create issue / PR / comment) are deliberately NOT
    // registered — the tool loop returns "unknown tool".
    #[cfg(feature = "github-agent")]
    github::me::MeAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_repos::ListReposAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_repo::GetRepoAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_issues::ListIssuesAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_issue::GetIssueAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_prs::ListPrsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_pr::GetPrAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_notifications::ListNotificationsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::search_issues::SearchIssuesAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::read_file::ReadFileAgent::DESCRIPTOR,
    // `github_list_accounts` — vault-only
    // account discovery (name / username / scopes / is_default,
    // never tokens) so the LLM can pick an `account` argument
    // for the other `github_*` tools.
    #[cfg(feature = "github-agent")]
    github::list_accounts::ListAccountsAgent::DESCRIPTOR,
    // nine more read-only tools for
    // real project analysis — PR files / diff / commits /
    // reviews / comments, repo tree, code search, org repos,
    // commit detail. Same config, same shared pool, same
    // per-call confirmation posture as the eleven above.
    #[cfg(feature = "github-agent")]
    github::get_pr_files::GetPrFilesAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_pr_diff::GetPrDiffAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_pr_commits::ListPrCommitsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_pr_reviews::ListPrReviewsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_pr_comments::ListPrCommentsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_repo_tree::GetRepoTreeAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::search_code::SearchCodeAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::list_org_repos::ListOrgReposAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_commit::GetCommitAgent::DESCRIPTOR,
    // HL12: the PR review bundle — one call returning the detail +
    // diff + files plus a `review_prompt` for the LLM.
    #[cfg(feature = "github-agent")]
    github::review_pr::ReviewPrAgent::DESCRIPTOR,
    // CI observability (read-only,
    // `actions:read` scope) so the dev loop can read its own CI
    // failures.
    #[cfg(feature = "github-agent")]
    github::list_workflow_runs::ListWorkflowRunsAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::get_job_log::GetJobLogAgent::DESCRIPTOR,
    // the scope-limited write tools.
    // Confirm-on-write, never L3 (`allow_session_override` = false),
    // and `github_create_pr` is hardcoded to draft — the agent never
    // opens a mergeable PR and never pushes (AGENTS.md §7).
    #[cfg(feature = "github-agent")]
    github::create_issue::CreateIssueAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::create_comment::CreateIssueCommentAgent::DESCRIPTOR,
    #[cfg(feature = "github-agent")]
    github::create_comment::CreateIssueCommentAgent::DESCRIPTOR_PR,
    #[cfg(feature = "github-agent")]
    github::create_pr::CreatePrAgent::DESCRIPTOR,
    // `query_metrics` (HL13 — ask-your-metrics): read-only PromQL
    // queries over the CALLER's own Prometheus / VictoriaMetrics
    // endpoints (per-user vault config). Fail-closed egress policy
    // mirrors the MCP agent; the agent issues GETs only.
    #[cfg(feature = "metrics-agent")]
    metrics::QueryMetricsAgent::DESCRIPTOR,
    // the read-only Shortcut tools plus
    // `shortcut_list_teams` / `shortcut_list_templates` (local
    // vault read) / `shortcut_create_story` (the first write
    // tool). All share the `ShortcutAgentConfig` and drain the
    // shared `pool.public()` client; each descriptor builds its
    // own `ShortcutClient` (own cache, same reqwest pool). The
    // comment-creation wire (`add_story_comment`) is ready in
    // `nagent-shortcut` but no `shortcut_add_comment` agent is
    // registered yet — the tool loop returns "unknown tool".
    #[cfg(feature = "shortcut-agent")]
    shortcut::me::MeAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_workflows::ListWorkflowsAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_projects::ListProjectsAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_epics::ListEpicsAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::get_epic::GetEpicAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_iterations::ListIterationsAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::search_stories::SearchStoriesAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_backlog::ListBacklogAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::get_story::GetStoryAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_labels::ListLabelsAgent::DESCRIPTOR,
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_teams::ListTeamsAgent::DESCRIPTOR,
    // Local read of the per-user `story_templates` vault field —
    // no Shortcut API call, so no client is needed.
    #[cfg(feature = "shortcut-agent")]
    shortcut::list_templates::ListTemplatesAgent::DESCRIPTOR,
    // First Shortcut WRITE tool: POST /stories with template /
    // default_team / owner / auto-epic resolution. Strict
    // per-call confirmation; the session-wide override is
    // allowed (trait default).
    #[cfg(feature = "shortcut-agent")]
    shortcut::create_story::CreateStoryAgent::DESCRIPTOR,
    // the local-fs read-only
    // tools. Both are gated on the `local-fs-agent` feature AND
    // on a non-empty `allowed_roots` — an empty list disables
    // the feature, so the build closure refuses and the registry
    // skips the agents with a warning instead of exposing a
    // tool that could read the whole disk.
    #[cfg(feature = "local-fs-agent")]
    local_fs::ListFilesAgent::DESCRIPTOR,
    #[cfg(feature = "local-fs-agent")]
    local_fs::ReadFileAgent::DESCRIPTOR,
    // `local_find` / `local_grep` — basename
    // glob search and literal content search, read-only, same
    // gating as the other local-fs tools.
    #[cfg(feature = "local-fs-agent")]
    local_fs::FindFileAgent::DESCRIPTOR,
    #[cfg(feature = "local-fs-agent")]
    local_fs::GrepFileAgent::DESCRIPTOR,
    // Roadmap P0-4: the sandboxed WRITE tools `local_write_file` /
    // `local_edit_file`, reusing the same FsSandbox confinement as
    // the read tools (writes to new targets go through
    // `FsSandbox::resolve_new_target`). Gated on the
    // `local-write-agent` feature (part of `all-agents`) AND on a
    // non-empty `allowed_roots` (or `[sandboxes]` enabled), same
    // fail-closed posture. Writes always require per-call
    // confirmation.
    #[cfg(feature = "local-write-agent")]
    local_fs::WriteFileAgent::DESCRIPTOR,
    #[cfg(feature = "local-write-agent")]
    local_fs::EditFileAgent::DESCRIPTOR,
    // `local_delete_file` — delete one file
    // (dirs and symlinks refused), same write-feature gating as the
    // other write tools.
    #[cfg(feature = "local-write-agent")]
    local_fs::DeleteFileAgent::DESCRIPTOR,
    // `local_git_worktree` — the
    // chat-session worktree lifecycle over the server-side
    // `ChatWorktreeSource`; same write-feature gating, fails closed
    // when no source is wired or no sandbox is attached to the
    // session.
    #[cfg(feature = "local-write-agent")]
    chat_worktree::GitWorktreeAgent::DESCRIPTOR,
    // `spec_write` — the governed
    // spec-first-loop write over the server-side `SpecSource`; it
    // joins Plan mode's toolset next to `todo_write` and fails closed
    // when the source is not wired or no chat session is bound.
    #[cfg(feature = "spec-write-agent")]
    spec_write::SpecWriteAgent::DESCRIPTOR,
    // `local_exec` — run ONE allowlisted
    // command (argv array, no shell) inside the same `allowed_roots`
    // sandbox. Gated on the `local-exec-agent` feature (part of
    // `all-agents`) AND on a non-empty `allowed_roots` (or
    // `[sandboxes]` enabled), same fail-closed posture as local-fs.
    #[cfg(feature = "local-exec-agent")]
    local_exec::ExecAgent::DESCRIPTOR,
];

#[cfg(test)]
mod descriptor_table_tests;

/// Trait-level invariant test: a stub
/// agent that used the historical "first call refuses, second
/// allows" pattern (`was_invoked(self.name())`) must NOT
/// short-circuit on the second call once the bypass is removed.
/// Each gated tool's own test file also asserts this — this module
/// is the single place that locks the invariant at the
/// [`Agent::requires_confirmation`] trait level so a future
/// agent added to the registry is forced to think about it.
#[cfg(test)]
mod confirmation_invariant_tests;

/// Egress posture lock tests (P2-5 maintainability bundle): the
/// per-agent SSRF pins (host allow-list, timeout floor, response cap,
/// User-Agent) are load-bearing security posture — this module locks
/// each agent's resulting [`EgressConfig`] so a future refactor of
/// `egress_config_for` cannot silently move a pin.
#[cfg(test)]
mod egress_lock_tests;

/// Per-request plaintext credential cache. Lives inside
/// [`UserContext`]; same shape as the historical server-side cache.
pub mod credential_cache;

#[cfg(any(
    feature = "dictionary-agent",
    feature = "stock-agent",
    feature = "stock-agent-stooq",
    feature = "weather-agent",
    feature = "wikipedia-agent"
))]
pub(crate) mod egress_util;

/// Plain per-agent *Config structs (defaults only).
pub mod config_doc;
pub mod link_preview;
pub mod web_fetch;

#[cfg(feature = "caldav-agent")]
pub mod caldav;

#[cfg(feature = "email-agent")]
pub mod email;

/// ten read-only `github_*` tools over the
/// GitHub REST API (per-user personal access token). One cargo
/// feature gates the whole family.
#[cfg(feature = "github-agent")]
pub mod github;

/// `query_metrics` (HL13 — ask-your-metrics): read-only PromQL
/// queries over the caller's own per-user-configured metrics
/// endpoints.
#[cfg(feature = "metrics-agent")]
pub mod metrics;

/// ten read-only `shortcut_*` tools over the
/// Shortcut REST API v3 (per-user API token). One cargo feature
/// gates the whole family.
#[cfg(feature = "shortcut-agent")]
pub mod shortcut;

#[cfg(feature = "calculate-agent")]
pub mod calculate_agent;
/// `local_git_worktree` — the
/// chat-session worktree lifecycle (create / list / remove) over the
/// server-side [`ChatWorktreeSource`] capability trait. Gated on
/// `local-write-agent` (it creates and removes directories); the
/// runtime fail-closed gate is the attached source + the session's
/// own sandbox binding.
#[cfg(feature = "local-write-agent")]
pub mod chat_worktree;
#[cfg(feature = "datetime-agent")]
pub mod datetime_agent;
#[cfg(feature = "dictionary-agent")]
pub mod dictionary_agent;
/// `local_exec` — run one allowlisted
/// command (argv array, no shell) inside the same `allowed_roots`
/// sandbox. `local-exec-agent` is part of `all-agents`; the runtime
/// fail-closed gate (`allowed_roots` non-empty or `[sandboxes]` on)
/// still applies.
#[cfg(feature = "local-exec-agent")]
pub mod local_exec;
/// `local_list_files` /
/// `local_read_file` — read-only local-filesystem tools confined to
/// the operator-configured `allowed_roots` sandbox.
#[cfg(feature = "local-fs-agent")]
pub mod local_fs;
/// remote MCP servers (streamable HTTP) projected
/// into the registry as `mcp_<server>_<tool>` agents. Client half of
/// the official `rmcp` SDK; the per-user server rows resolve through
/// the [`crate::agents::mcp::McpServerSource`] capability trait.
#[cfg(feature = "mcp-agent")]
pub mod mcp;
#[cfg(feature = "memory-agent")]
pub mod memory;
/// per-project learned memory. The three
/// `project_memory_*` / `project_recall` agents reach the encrypted
/// store through the [`crate::agents::ProjectMemorySource`] capability
/// trait + the resolved `project_key` on the context.
#[cfg(feature = "project-memory-agent")]
pub mod project_memory;
#[cfg(feature = "read-document-agent")]
pub mod read_document;
/// the six `reminder_*` / `timer_*` chat
/// agents. They reach the persistent store through the
/// [`crate::agents::ReminderSource`] capability and the in-memory
/// timers through [`crate::agents::TimerSource`]; both are wired
/// server-side only when `[reminders].enabled = true` + an auth DB.
#[cfg(feature = "reminders-agent")]
pub mod reminders;
#[cfg(feature = "skills-agent")]
pub mod skills;
/// Spec-first-loop document write over the
/// server-side [`SpecSource`] capability trait. Gated on
/// `spec-write-agent`; the runtime fail-closed gates are the attached
/// source + the session's own chat worktree.
#[cfg(feature = "spec-write-agent")]
pub mod spec_write;
#[cfg(feature = "stock-agent")]
pub mod stock_agent;
/// Legacy Stooq backend for `get_stock_quote`: preserved verbatim, non-default. Registration prefers
/// the Twelve Data backend when both features are on — the two never
/// share the agent id at the same time.
#[cfg(feature = "stock-agent-stooq")]
pub mod stock_agent_stooq;
/// In-memory per-session todo store. Deliberately NOT feature-gated: the server builds
/// one store per process unconditionally (the `LlmState` field + the
/// `build_registry` parameter reference it in every feature
/// configuration); the `todo-write-agent` feature gates only the
/// [`todo_write`] agent that consumes it.
pub mod todo_store;
/// the per-session
/// `todo_write` task-progress tool. The agent is pushed via
/// `AgentRegistry::push_agent_boxed` in the server's
/// `agents::build_registry` (it needs the shared [`todo_store::TodoStore`]),
/// not the descriptor table.
#[cfg(feature = "todo-write-agent")]
pub mod todo_write;
/// `search_tools` meta-agent. The BM25
/// router it consults lives in `crate::tools_router`. The
/// `tool-search-agent` feature follows the one-feature-per-
/// agent convention so a slim build drops both the agent and
/// its (small) router if it does not need tool discovery.
#[cfg(feature = "tool-search-agent")]
pub mod tool_search;
#[cfg(feature = "unit-convert-agent")]
pub mod unit_convert_agent;
#[cfg(feature = "weather-agent")]
pub mod weather_agent;
#[cfg(feature = "wikipedia-agent")]
pub mod wikipedia_agent;
#[cfg(feature = "x-agent")]
pub mod x_timeline;

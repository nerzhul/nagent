//! Row types shared between `nagent-db` and the auth / HTTP layers.
//!
//! These types used to live in `stt-server::auth::store` and
//! `stt-server::auth::session`. They now live with the repositories
//! that own them so `nagent-db` does not have to depend on the
//! server crate.
//!
//! The server crate re-exports them from this module so existing
//! call sites (`crate::auth::store::AuthUserRecord`,
//! `crate::auth::session::SessionRecord`) keep resolving.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Length (in bytes) of the random session token. 32 bytes = 256
/// bits of entropy, comfortably above the OWASP 2025 guidance
/// for session identifiers.
pub const SESSION_TOKEN_BYTES: usize = 32;

/// Length (in bytes) of the SHA-256 hash that is persisted in the
/// `sessions.token_hash` column. Always equal to the SHA-256
/// output size.
pub const SESSION_HASH_BYTES: usize = 32;

/// SHA-256 hash of a session token. Used as the primary key in
/// `sessions.token_hash`. Held in stack-allocated arrays so the
/// hot path (every authenticated request) never touches the heap.
pub type SessionTokenHash = [u8; SESSION_HASH_BYTES];

/// A row from the `sessions` table. Internal — handlers never see
/// the raw row, they get a higher-level auth-user struct.
#[derive(Debug, Clone)]
pub struct SessionRecord {
    /// SHA-256 hash of the opaque token
    /// Stored in `sessions.token_hash` and used as the primary
    /// key. The plaintext token is never persisted and never
    /// reflected back from a `lookup_*` — it is only returned at
    /// creation time via the `plaintext_token` field, which the
    /// caller is expected to consume immediately.
    pub token_hash: SessionTokenHash,
    pub user_id: Uuid,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    /// Plaintext session token — set ONLY at the moment of creation.
    /// Reads leave this as `None`.
    pub plaintext_token: Option<String>,
}

impl SessionRecord {
    pub fn take_plaintext_token(&mut self) -> Option<String> {
        self.plaintext_token.take()
    }
}

/// Generate a new opaque session token. Returns the 32-byte OS-RNG
/// token (base64url-no-pad) plus the SHA-256 hash that is persisted
/// in `sessions.token_hash`.
pub fn new_session_token() -> (String, SessionTokenHash) {
    use rand::RngCore;
    let mut bytes = [0u8; SESSION_TOKEN_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let hash = sha256_of(&bytes);
    let encoded = URL_SAFE_NO_PAD.encode(bytes);
    (encoded, hash)
}

pub fn sha256_of(bytes: &[u8]) -> SessionTokenHash {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut hash = [0u8; SESSION_HASH_BYTES];
    hash.copy_from_slice(&out);
    hash
}

pub fn decode_session_token(token: &str) -> Option<[u8; SESSION_TOKEN_BYTES]> {
    let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
    if raw.len() != SESSION_TOKEN_BYTES {
        return None;
    }
    let mut out = [0u8; SESSION_TOKEN_BYTES];
    out.copy_from_slice(&raw);
    Some(out)
}

pub fn new_csrf_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Public-facing user record. Mirrors the row in the `users` table
/// minus the password hash (which stays inside the store).
#[derive(Debug, Clone)]
pub struct AuthUserRecord {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub provider: String,
    pub created_at: DateTime<Utc>,
    /// `password_hash` is exposed only to the password backend —
    /// other callers should not see it (defence in depth).
    pub password_hash: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct NewPasskeyRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub counter: u32,
    pub transports: String,
    pub aaguid: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct PasskeyRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub counter: u32,
    pub transports: String,
}

#[derive(Debug, Clone, Default)]
pub struct NewAuthEvent {
    pub user_id: Option<Uuid>,
    pub kind: String,
    pub provider: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub target_service: Option<String>,
}

impl NewAuthEvent {
    /// Build a non-credential audit row.
    pub fn auth(
        user_id: Option<Uuid>,
        kind: impl Into<String>,
        provider: impl Into<String>,
    ) -> Self {
        Self {
            user_id,
            kind: kind.into(),
            provider: provider.into(),
            ..Default::default()
        }
    }
}

/// One row of the `auth_events` table: an append-only audit trail
/// entry. Mirrors the schema verbatim; the row carries event names,
/// providers and timestamps — never credentials (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct AuthEventRow {
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub kind: String,
    pub provider: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub target_service: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UserCredentialRow {
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

// Plaintext view of the `memories` table.
// `value_nonce` / `value_ciphertext` and `notes_nonce` /
// `notes_ciphertext` are AES-256-GCM outputs; the encryption key
// lives in `nagent-server` (`[auth.credentials].key`). The
// decryption lives in the `MemorySource` adapter on the server
// side, and the agents crate sees only the zeroising
// `DecryptedMemory` variant (kept in `nagent-agents` to preserve
// the "agents do not depend on nagent-db" rule, mirroring
// `DocumentPayload`).

/// One row from the `memories` table. Mirrors the schema verbatim;
/// callers that need the decrypted view use the `MemorySource`
/// adapter in `nagent-server` and receive the agents-side
/// `DecryptedMemory` type.
#[derive(Debug, Clone)]
pub struct MemoryRow {
    pub id: Uuid,
    pub subject: String,
    pub predicate: String,
    pub value_nonce: Vec<u8>,
    pub value_ciphertext: Vec<u8>,
    pub notes_nonce: Option<Vec<u8>>,
    pub notes_ciphertext: Option<Vec<u8>>,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revision: String,
}

/// Metadata-only view of a memory row (no ciphertext, no value).
/// Returned by the `GET /api/memories` and the `memory_list`
/// agent so the browser and the LLM never see the encrypted bytes
/// outside the auto-injected system block.
#[derive(Debug, Clone)]
pub struct MemoryMeta {
    pub id: Uuid,
    pub subject: String,
    pub predicate: String,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
    pub created_at: DateTime<Utc>,
    pub revision: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Parameters for `Memories::update` (browser edit
/// path). The caller encrypts `value` / `notes` before constructing
/// this struct; `subject` / `predicate` / `tags` / `confidence` are
/// stored verbatim. Provenance (`source_session_id`, `source_kind`)
/// is immutable through the browser API and is not part of the
/// request.
#[derive(Debug, Clone)]
pub struct MemoryUpdateRequest {
    pub subject: String,
    pub predicate: String,
    pub tags: String,
    pub value_nonce: Vec<u8>,
    pub value_ciphertext: Vec<u8>,
    pub notes_nonce: Option<Vec<u8>>,
    pub notes_ciphertext: Option<Vec<u8>>,
    pub confidence: f32,
}

/// Parameters for `Memories::store`. The caller (the
/// `MemorySource` adapter in `nagent-server`) encrypts `value`
/// and `notes` before constructing this struct; the repository
/// stores the bytes verbatim.
#[derive(Debug, Clone)]
pub struct NewMemoryRequest {
    pub subject: String,
    pub predicate: String,
    pub value_nonce: Vec<u8>,
    pub value_ciphertext: Vec<u8>,
    pub notes_nonce: Option<Vec<u8>>,
    pub notes_ciphertext: Option<Vec<u8>>,
    pub tags: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub source_kind: String,
}

/// One per-project learned-memory row. `content_nonce` / `content_ciphertext` are the AES-256-GCM
/// sealed fact; decryption happens in the `nagent-server`
/// `ProjectMemorySource` adapter, never here. `project_key` and
/// `kind` are plaintext so the recall query stays an index scan.
#[derive(Debug, Clone)]
pub struct ProjectMemoryRow {
    pub id: Uuid,
    pub project_key: String,
    pub kind: String,
    /// Migration 0050: `manual` (agent- or user-authored, the default)
    /// or `automatic` (written by the digest service). Validated in
    /// Rust, never by a DB CHECK.
    pub origin: String,
    pub content_nonce: Vec<u8>,
    pub content_ciphertext: Vec<u8>,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Migration 0050: set by digest refreshes / browser edits.
    pub updated_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    /// Opaque optimistic-concurrency token: the raw
    /// `COALESCE(updated_at, created_at)` column value (same
    /// contract as [`MemoryMeta::revision`]).
    pub revision: String,
}

/// Parameters for `ProjectMemories::store`. The caller (the
/// `ProjectMemorySource` adapter in `nagent-server`) encrypts the
/// content before constructing this struct; the repository stores the
/// bytes verbatim. `kind` is one of `fact` / `gotcha` / `decision` /
/// `digest` (validated at the agent layer). Rows stored through this
/// request are `origin = 'manual'`; the automatic-digest upsert has
/// its own request type ([`NewAutomaticDigest`]).
#[derive(Debug, Clone)]
pub struct NewProjectMemory {
    pub project_key: String,
    pub kind: String,
    pub content_nonce: Vec<u8>,
    pub content_ciphertext: Vec<u8>,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Parameters for `ProjectMemories::upsert_automatic_digest`
///. The row is always `kind = 'digest'` +
/// `origin = 'automatic'`; the partial unique index on
/// `(user_id, project_key, source_session_id)` makes repeated
/// refreshes for the same session update the one existing row instead
/// of appending duplicates. `source_session_id` is required — an
/// automatic digest without a source session would fall outside the
/// unique index.
#[derive(Debug, Clone)]
pub struct NewAutomaticDigest {
    pub project_key: String,
    pub content_nonce: Vec<u8>,
    pub content_ciphertext: Vec<u8>,
    pub confidence: f32,
    pub source_session_id: Uuid,
}

/// Parameters for `ProjectMemories::update` (browser
/// edit path). `project_key` / `source_session_id` are immutable
/// through the browser API; every browser edit also flips `origin` to
/// `manual` so a later automatic refresh inserts a fresh row instead
/// of overwriting the curated edit.
#[derive(Debug, Clone)]
pub struct ProjectMemoryUpdateRequest {
    pub kind: String,
    pub content_nonce: Vec<u8>,
    pub content_ciphertext: Vec<u8>,
    pub confidence: f32,
}

/// Metadata-only view of a project memory row (no ciphertext). Powers
/// the X5 browser list queries (`GET /api/project-memories`).
#[derive(Debug, Clone)]
pub struct ProjectMemoryMeta {
    pub id: Uuid,
    pub project_key: String,
    pub kind: String,
    pub origin: String,
    pub confidence: f32,
    pub source_session_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    /// Opaque revision token (same contract as
    /// [`MemoryMeta::revision`]).
    pub revision: String,
}

/// One per-project summary row for the browser's project selector
/// (`GET /api/project-memories/projects`): the distinct `project_key`
/// values the user has memories under, with counts and the latest
/// activity timestamp. No content.
#[derive(Debug, Clone)]
pub struct ProjectSummary {
    pub project_key: String,
    pub count: i64,
    pub latest_created_at: DateTime<Utc>,
}

/// One reminder row.
/// `status` is one of `pending` / `fired` / `cancelled` (validated at
/// the repository + agent layers, never by a DB CHECK — same posture
/// as `project_memories.kind`). Timestamps are `TIMESTAMPTZ` on
/// postgres and RFC 3339 UTC TEXT on sqlite, bound by the Rust code.
#[derive(Debug, Clone)]
pub struct ReminderRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub message: String,
    pub fire_at: DateTime<Utc>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub fired_at: Option<DateTime<Utc>>,
    pub delivered_at: Option<DateTime<Utc>>,
}

/// Parameters for `Reminders::create`. The supervisor owns the
/// `pending` → `fired` transition; callers only ever insert a fresh
/// `pending` row.
#[derive(Debug, Clone)]
pub struct NewReminder {
    pub message: String,
    pub fire_at: DateTime<Utc>,
}

/// One notification row (N7 notification center). `kind` is one of
/// `reminder` / `schedule_report` in v1 (the two EventHub events the
/// server persists); `source_id` links the row back to its origin
/// (reminder id, run id) as TEXT so both engines store the same
/// shape. Timestamps are `TIMESTAMPTZ` on postgres and RFC 3339 UTC
/// TEXT on sqlite, bound by the Rust code.
#[derive(Debug, Clone)]
pub struct NotificationRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub read: bool,
    pub created_at: DateTime<Utc>,
    pub source_id: Option<String>,
}

/// Parameters for `Notifications::insert`. The id and `created_at`
/// are minted server-side; callers only supply the content.
#[derive(Debug, Clone)]
pub struct NewNotification {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub source_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UserPreferences {
    pub share_location_enabled: bool,
    pub share_timezone_enabled: bool,
    /// Language the assistant should reply in (`None` = "Auto", i.e.
    /// match the user's input language). Drives both the LLM
    /// system-message injection in `llm::proxy::chat_completions`
    /// (server-side, via the `USER_REPLY_LANGUAGE_MARKER` block) and
    /// the TTS voice selection in `chat.js::resolveTtsVoice`
    /// (browser-side). Stored as a BCP-47 primary subtag (e.g.
    /// `"fr"`, `"en"`, `"es"`) so the supported list can grow without
    /// another migration.
    pub reply_language: Option<String>,
    /// Free-form additional system prompt the user appended to the
    /// server's default. `chat.js` reads it from the Settings tab
    /// textarea and prepends it after the admin-controlled
    /// `LLM_SYSTEM_PROMPT`. `None` (NULL) means "user has not
    /// customised the LLM" — the proxy still applies the default
    /// system prompt.
    pub additional_instructions: Option<String>,
    /// Per-turn sampling temperature (`Some(v)` means "use this
    /// value"; `None` means "fall back to the upstream model
    /// default"). Range is not enforced at the DB layer; the
    /// Settings-tab `<input type="number" min="0" max="2">`
    /// contract does the client-side clamp.
    pub temperature: Option<f32>,
    /// Opt-in flag for the LLM-driven long-term memory subsystem.
    /// Defaults to `false` so a user
    /// who never opens Settings → Memory is never auto-injected
    /// and the LLM is told to refuse `memory_store` calls.
    pub memory_enabled: bool,
    /// Per-user dev-sandbox write capability.
    /// `None` (NULL) = no opinion; the effective capability is
    /// `[sandboxes].write_enabled` (global lock) ?? this ?? `true`.
    pub sandbox_write: Option<bool>,
    /// Per-user dev-sandbox exec capability. Same tri-state as
    /// `sandbox_write`, driven by `[sandboxes].exec_enabled`.
    pub sandbox_exec: Option<bool>,
    /// Default model for `task_spawn` subtasks (`None` = no user
    /// preference: the ladder falls through to the operator
    /// `[llm].subtask_model` default, then the parent turn's model).
    /// A `provider/model` full id, or a bare model id meaning the
    /// `internal` provider. Validated at spawn time against the
    /// instance allowlist and the resolvable upstream.
    pub subtask_model: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Writable subset of [`UserPreferences`]: every field except
/// `updated_at`, which the database sets itself on each write.
/// Bundling the fields keeps `Preferences::upsert` under the
/// too-many-arguments lint without losing the atomic-replace
/// contract.
#[derive(Debug, Clone, Default)]
pub struct UserPreferencesUpdate {
    pub share_location_enabled: bool,
    pub share_timezone_enabled: bool,
    pub reply_language: Option<String>,
    pub additional_instructions: Option<String>,
    pub temperature: Option<f32>,
    pub memory_enabled: bool,
    /// per-user sandbox capability knobs.
    /// `None` stores NULL ("no opinion" — the global lock or the
    /// `true` default decides).
    pub sandbox_write: Option<bool>,
    pub sandbox_exec: Option<bool>,
    /// per-user default subtask model (`None` = no preference).
    pub subtask_model: Option<String>,
}

/// Subset of the `uploaded_documents` row the agent needs. Keeps
/// the DB layer's UUID / RFC 3339 string handling out of the
/// higher-level agent module.
#[derive(Debug, Clone)]
pub struct DocumentRow {
    pub id: Uuid,
    pub original_name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub extracted_chars: u64,
    pub page_count: Option<u32>,
    pub disk_path: std::path::PathBuf,
    /// Absolute path to the per-page directory the upload route
    /// writes (`<disk>/pages/`), or `None` for pre-migration rows
    /// that predate the encrypted-at-rest per-page index. `None`
    /// triggers the legacy on-the-fly re-extraction path on read.
    pub pages_dir: Option<std::path::PathBuf>,
}

/// One row of the `blueprints` table: a user-authored node graph
/// (UE5/Comfy-style pipeline) stored as JSON in `graph`.
#[derive(Debug, Clone)]
pub struct BlueprintRow {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    /// JSON text: `{version, nodes[], edges[]}` (validated by
    /// `nagent-blueprints` before it reaches the repository).
    pub graph: String,
    /// JSON array of skill slugs attached as this graph's runbooks
    ///; `None` or
    /// `[]` = no runbook attached. Array order is the attachment
    /// order. Validated against the caller's skills at save time; a
    /// deleted skill leaves the reference dangling until the next
    /// save.
    pub skills: Option<String>,
    pub position: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewBlueprint {
    pub name: String,
    pub description: String,
    pub graph: String,
    /// Runbook attachments — JSON array of skill slugs (see
    /// [`BlueprintRow::skills`]); `None` = no runbook.
    pub skills: Option<String>,
}

/// One row of the `tasks` table: a named reference to a blueprint.
/// `params` is the JSON object `{node_id: {field: value}}` of stored
/// values for the blueprint's `input.*` nodes, reused on every run.
#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: Uuid,
    pub name: String,
    pub blueprint_id: Uuid,
    pub params: String,
    /// Sandbox attached to the task. Resolved at run time; precedence task > chat session.
    pub sandbox_id: Option<Uuid>,
    /// Gate the HL2 scoped-grant auto-approvals on green CI (plan
    /// 1797854580000 phase 4): the runtime withholds
    /// a task's scoped grants while it is set (the head branch is not
    /// human-pushed yet at approval time, so CI cannot be verified —
    /// fail closed). Informational in v1; approvals stay human.
    pub require_green_ci: bool,
    pub position: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewTask {
    pub name: String,
    pub blueprint_id: Uuid,
    pub params: String,
    pub sandbox_id: Option<Uuid>,
    pub require_green_ci: bool,
}

/// One row of the `blueprint_runs` table: one execution of a
/// blueprint. `result` holds the capped per-node outputs JSON and is
/// never logged (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct BlueprintRunRow {
    pub id: Uuid,
    pub blueprint_id: Uuid,
    /// `"running"` | `"ok"` | `"failed"`.
    pub status: String,
    /// JSON object `{node_id: text}` of run-time input overrides.
    pub inputs: String,
    /// Capped JSON of per-node outputs, `None` while running.
    pub result: Option<String>,
    pub error: Option<String>,
    /// What started the run: `"manual"` (browser SSE) | `"schedule"` |
    /// `"webhook"` | `"poll"` (`poll` added by the P1-4
    /// monitors).
    pub source: String,
    /// Set when `source = "schedule"`; NULLed when the schedule is
    /// deleted (the run history outlives the schedule).
    pub schedule_id: Option<Uuid>,
    /// Set when `source = "webhook"`: the triggering
    /// `webhook_events` row. NULLed when the event is deleted (the run
    /// history outlives the event).
    pub webhook_event_id: Option<Uuid>,
    /// Sandbox the run executes in; `None` for runs
    /// with no sandbox attached.
    pub sandbox_id: Option<Uuid>,
    /// Per-run git worktree path relative to the sandbox root
    /// (`runs/<run_id>`);
    /// `None` = the run executed directly in the sandbox root.
    pub worktree: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewBlueprintRun {
    pub blueprint_id: Uuid,
    pub inputs: String,
    pub source: String,
    pub schedule_id: Option<Uuid>,
    /// Triggering `webhook_events` row; `None` for
    /// every source other than `"webhook"`.
    pub webhook_event_id: Option<Uuid>,
    /// Sandbox the run executes in; `None` for bare
    /// runs with no sandbox attached.
    pub sandbox_id: Option<Uuid>,
}

/// One recent run across all of a user's blueprints, joined with the
/// blueprint's name and — when a task is bound to that blueprint — the
/// task's name. Feeds the tasks view's "recent runs" list; `inputs` and
/// `result` are deliberately left out (the per-blueprint `get_run`
/// endpoint serves the full row).
#[derive(Debug, Clone)]
pub struct RecentRunRow {
    pub id: Uuid,
    pub blueprint_id: Uuid,
    pub blueprint: String,
    pub task: Option<String>,
    /// `"manual"` | `"schedule"` | `"webhook"`.
    pub source: String,
    /// `"running"` | `"ok"` | `"failed"`.
    pub status: String,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// One row of the `mcp_servers` table: a user-registered remote MCP
/// server. The bearer token is NOT here — it lives in the credentials
/// vault under service `mcp_<name>`, field `access_token`.
#[derive(Debug, Clone)]
pub struct McpServerRow {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    /// `"none"` | `"bearer"` — mirrors the wire enum.
    pub auth_kind: String,
    pub enabled: bool,
    /// JSON array of MCP tool names, stored as TEXT (`"[]"` = all).
    pub tool_allowlist: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewMcpServer {
    pub name: String,
    pub url: String,
    pub auth_kind: String,
    pub enabled: bool,
    pub tool_allowlist: String,
}

/// One row of the `skills` table: a per-user named bundle of markdown instructions. Plaintext
/// by design — a skill is user-authored content, not a credential
/// (AGENTS.md §6), so errors and audit rows carry the name only.
#[derive(Debug, Clone)]
pub struct SkillRow {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    pub position: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewSkill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    pub position: i64,
}

/// One row of the `tool_permissions` table: a tool the user
/// permanently allowed from the approval card ("Toujours autoriser",
/// sentinel `[APPROVE_PERMANENT:…]`). Only the snake_case agent
/// name is stored — never a credential (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct ToolPermissionRow {
    pub id: Uuid,
    pub tool_name: String,
    /// Scoped grant (HL2): the task this grant
    /// belongs to. `None` = the original permanent per-user grant
    /// ("Toujours autoriser"). A scoped grant auto-approves one tool
    /// for that task's runs only — never a session or permanent
    /// override; deleting the task cascades the grant away.
    pub task_id: Option<Uuid>,
    /// v1 argument pattern: an exact `key=value` match against one
    /// string arg of the call; `None` = any args.
    pub arg_pattern: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// One row of the `llm_providers` table. The API key is NOT stored
/// here — it lives in the credentials vault under service
/// `llm_provider_<name>`, field `api_key` (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct LlmProviderRow {
    pub id: Uuid,
    pub name: String,
    /// `"openai"` | `"anthropic"` | `"mistral"` | `"ollama"`.
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    /// Raw JSON text: `"all"` or `["model-id", …]` — display filter only.
    pub visible_models: String,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewLlmProvider {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    pub visible_models: String,
    pub enabled: bool,
}

/// One row of the `github_cache` table — the persistent second
/// tier of the GitHub response cache, keyed by
/// `(user_id, account, tool, args_hash)`.
///
/// `payload` is the already-projected LLM-shaped response (never a
/// raw upstream body, never a credential — AGENTS.md §6). `etag`
/// is the upstream `ETag` kept for `If-None-Match` revalidation
/// after a restart.
#[derive(Debug, Clone)]
pub struct GithubCacheRow {
    pub user_id: Uuid,
    pub account: String,
    pub tool: String,
    pub args_hash: String,
    pub payload: String,
    pub etag: Option<String>,
    pub fetched_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Parameters for [`crate::github_cache::GithubCache::put`] — the
/// upsert entry. `fetched_at` is set by the caller (the moment the
/// upstream answered); `expires_at` is
/// `fetched_at + cache_persist_ttl_secs`.
#[derive(Debug, Clone)]
pub struct NewGithubCacheEntry {
    pub user_id: Uuid,
    pub account: String,
    pub tool: String,
    pub args_hash: String,
    pub payload: String,
    pub etag: Option<String>,
    pub fetched_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Public-facing identity attached to every authenticated request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthUser {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub provider: String,
    pub roles: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub csrf_token: String,
    pub session_expires_at: DateTime<Utc>,
    #[serde(skip_serializing)]
    pub session_token_hash: SessionTokenHash,
    pub session_source: SessionSource,
}

/// Origin of the credential that authenticated a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionSource {
    /// Authenticated via the session cookie. CSRF must be enforced
    /// on state-changing verbs.
    Cookie,
    /// Authenticated via the `Authorization: Bearer …` header.
    /// CSRF does not apply.
    Bearer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRow {
    pub version: i64,
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct MigrationStatus {
    pub applied: Vec<MigrationRow>,
    pub pending: Vec<MigrationRow>,
    pub highest_applied: Option<i64>,
}

impl MigrationStatus {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.applied.is_empty()
    }
}

/// One row of the `schedules` table: a cron schedule bound to one
/// task. `next_run_at` is the supervisor's due-cursor, precomputed
/// by the server in UTC (`TIMESTAMPTZ` on postgres, `YYYY-MM-DD
/// HH:MM:SS` TEXT on sqlite).
#[derive(Debug, Clone)]
pub struct ScheduleRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub task_id: Uuid,
    /// 5-field cron expression (see `nagent_support::cron`).
    pub cron: String,
    pub enabled: bool,
    /// `"l0"`..`"l3"` autonomy level of scheduled runs.
    pub autonomy: String,
    /// Report channel: `"chat_session"` | `"none"`.
    pub report: String,
    pub next_run_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_run_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewSchedule {
    pub task_id: Uuid,
    pub cron: String,
    pub enabled: bool,
    pub autonomy: String,
    pub report: String,
    pub next_run_at: DateTime<Utc>,
}

/// One row of the `pending_approvals` table: a headless tool call
/// parked for human consent. `args_summary`
/// is capped + redacted by the caller before insert — never a
/// credential (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct PendingApprovalRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub run_id: Uuid,
    pub tool_name: String,
    pub args_summary: String,
    /// `"pending"` | `"approved"` | `"denied"`.
    pub status: String,
    pub decided_at: Option<DateTime<Utc>>,
    /// Who decided the call (P0-1 / HL2): `None` =
    /// the human session decision; `Some("scoped_grant")` = the
    /// runtime auto-approved it on the task's scoped grant. The audit
    /// trail of an autonomous approval.
    pub decided_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewPendingApproval {
    pub run_id: Uuid,
    pub tool_name: String,
    pub args_summary: String,
}

/// One row of the `run_events` table: a persisted `RunEvent` of one blueprint run, as
/// JSON (`{"event": <name>, ...payload}`). `seq` is the per-run
/// monotonic sequence the poll endpoint (`?after=<seq>`) reads.
/// Event bodies inherit the existing output caps + redaction — never
/// a credential (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct RunEventRow {
    pub id: Uuid,
    pub run_id: Uuid,
    pub user_id: Uuid,
    pub seq: i64,
    pub ts: DateTime<Utc>,
    pub event: String,
}

#[derive(Debug, Clone)]
pub struct NewRunEvent {
    pub run_id: Uuid,
    pub seq: i64,
    pub event: String,
}

/// One row of the `run_artifacts` table: a named run
/// output (`result.json`, `error.txt`, …). `body` is TEXT in v1 and
/// capped at insert time by the caller.
#[derive(Debug, Clone)]
pub struct RunArtifactRow {
    pub id: Uuid,
    pub run_id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub kind: String,
    pub content_type: String,
    pub size: i64,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewRunArtifact {
    pub run_id: Uuid,
    pub name: String,
    pub kind: String,
    pub content_type: String,
    pub body: String,
}

/// One row of the `project_maps` table (plan
/// 1797854520000 phase 2 H2): the cached detected project map of one
/// canonical project root (a sandbox clone or subdir). `map` /
/// `manifests` are JSON; paths are the user's own sandbox paths and
/// stay `for_user`-scoped (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct ProjectMapRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub project_root: String,
    pub repo: Option<String>,
    pub ecosystem: String,
    pub map: String,
    pub manifests: String,
    pub detected_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewProjectMap {
    pub project_root: String,
    pub repo: Option<String>,
    pub ecosystem: String,
    pub map: String,
    pub manifests: String,
    /// Cache TTL in seconds; `expires_at = now + ttl_secs`.
    pub ttl_secs: i64,
}

/// New row for the `webhook_events` table — one inbound provider
/// delivery.
/// The raw payload and the signature are never persisted (AGENTS.md
/// §6); only the payload hash is stored. `event_summary` is the bounded,
/// whitelisted JSON excerpt of the structured event facts — never free text, never a secret.
#[derive(Debug, Clone)]
pub struct NewWebhookEvent {
    pub id: Uuid,
    pub source: String,
    pub delivery_id: String,
    pub payload_sha256: String,
    pub event_summary: Option<String>,
}

/// One row of the `webhook_events` table.
#[derive(Debug, Clone)]
pub struct WebhookEventRow {
    pub id: Uuid,
    pub source: String,
    pub delivery_id: String,
    pub event: Option<String>,
    pub repo: Option<String>,
    pub payload_sha256: String,
    pub user_id: Option<Uuid>,
    /// `"pending"` | `"processing"` | `"processed"` | `"failed"` |
    /// `"ignored"` (adds `"processing"` + `"ignored"`).
    pub status: String,
    pub received_at: DateTime<Utc>,
    pub processed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    /// Bounded JSON excerpt of the structured event facts; `None` = no excerpt.
    pub event_summary: Option<String>,
    /// The run the drain launched for this event;
    /// `None` until drained.
    pub run_id: Option<Uuid>,
}

/// One row of the `webhook_bindings` table: the task
/// a matching inbound delivery launches. A binding names a TASK (never
/// a bare blueprint), so the task's stored `params` are part of the run
/// — same shape as [`ScheduleRow`]. `repo` is `owner/repo` or the `*`
/// wildcard; `event` is an event name or `*`.
#[derive(Debug, Clone)]
pub struct WebhookBindingRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub source: String,
    pub repo: String,
    pub event: String,
    pub task_id: Uuid,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewWebhookBinding {
    pub source: String,
    pub repo: String,
    pub event: String,
    pub task_id: Uuid,
    pub enabled: bool,
}

/// New row for the `outbound_webhooks` table — one per-user delivery
/// target (X13). `hmac_secret` is the AES-256-GCM sealed secret as
/// JSON (`{"nonce":"<hex>","ciphertext":"<hex>"}`), sealed with the
/// vault key — `None` = no signature. The plaintext secret never
/// reaches this struct from a request path unencrypted (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct NewOutboundWebhook {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub hmac_secret: Option<String>,
    /// JSON array of event names (`["run.finished"]` by default).
    pub events: String,
}

/// One row of the `outbound_webhooks` table. `hmac_secret` carries the
/// sealed ciphertext only — the delivery path decrypts it in memory;
/// no API surface returns it (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct OutboundWebhookRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub hmac_secret: Option<String>,
    pub events: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One row of the `monitors` table: a change-based
/// sibling of [`ScheduleRow`]. `cursor` is the persisted JSON state the
/// supervisor compares against each poll (v1: `{"max_number": N}` for
/// `github_prs`); `next_check_at` is the supervisor's due-cursor in
/// the same shape as `schedules.next_run_at` (`TIMESTAMPTZ` on
/// postgres, UTC `YYYY-MM-DD HH:MM:SS` TEXT on sqlite).
#[derive(Debug, Clone)]
pub struct MonitorRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    /// `"github_prs"` in v1.
    pub kind: String,
    pub repo: String,
    pub interval_secs: i64,
    pub cursor: String,
    pub enabled: bool,
    pub task_id: Uuid,
    pub next_check_at: DateTime<Utc>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_run_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewMonitor {
    pub name: String,
    pub kind: String,
    pub repo: String,
    pub interval_secs: i64,
    pub task_id: Uuid,
    pub enabled: bool,
    pub next_check_at: DateTime<Utc>,
}

/// One row of the `specs` table: the lifecycle record of a spec-first-loop document. The
/// document content lives only in the session worktree
/// (`.nagent/specs/<id>.md`) — the row never carries section content.
/// `stage` is the human-gated state machine
/// `spec_draft → spec_review → plan_draft → plan_review →
/// tasks_draft → tasks_review → tasked` (a reject from any `*_review`
/// returns to the matching `*_draft`).
#[derive(Debug, Clone)]
pub struct SpecRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub session_id: Option<Uuid>,
    pub sandbox_id: Option<Uuid>,
    pub title: String,
    /// The bounded original ask (16 KiB enforced server-side).
    pub intake: String,
    pub stage: String,
    /// `.nagent/specs/<id>.md`, worktree-relative; server-built.
    pub spec_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewSpec {
    /// Caller-generated: the document path (`.nagent/specs/<id>.md`)
    /// must be known before the row exists.
    pub id: Uuid,
    pub session_id: Option<Uuid>,
    pub sandbox_id: Option<Uuid>,
    pub title: String,
    pub intake: String,
    pub stage: String,
    pub spec_path: String,
}

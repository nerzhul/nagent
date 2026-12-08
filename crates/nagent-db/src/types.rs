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

// ---- Session primitives --------------------------------------------------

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
    /// SHA-256 hash of the opaque token (security plan #7).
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
    /// Move the plaintext session token out of the record.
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

/// SHA-256 of `bytes`.
pub fn sha256_of(bytes: &[u8]) -> SessionTokenHash {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut hash = [0u8; SESSION_HASH_BYTES];
    hash.copy_from_slice(&out);
    hash
}

/// Base64url-no-pad-decode the wire-format session token into the
/// raw 32 bytes the hash is computed over.
pub fn decode_session_token(token: &str) -> Option<[u8; SESSION_TOKEN_BYTES]> {
    let raw = URL_SAFE_NO_PAD.decode(token).ok()?;
    if raw.len() != SESSION_TOKEN_BYTES {
        return None;
    }
    let mut out = [0u8; SESSION_TOKEN_BYTES];
    out.copy_from_slice(&raw);
    Some(out)
}

/// Generate a CSRF token: 32 bytes of OS RNG, hex-encoded.
pub fn new_csrf_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ---- Row types owned by the repositories --------------------------------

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

/// Parameters for `passkeys::insert_passkey`.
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

/// Passkey row returned by `passkeys::get_by_credential_id`.
#[derive(Debug, Clone)]
pub struct PasskeyRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub counter: u32,
    pub transports: String,
}

/// Parameters for `events::record`.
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

/// One row from the `user_credentials` table.
#[derive(Debug, Clone)]
pub struct UserCredentialRow {
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

// ---- Memory row primitives ------------------------------------------------
//
// Plaintext view of the `memories` table (plan 1791267136806).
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
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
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
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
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

/// Per-user UI preferences.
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
    /// Opt-in flag for the LLM-driven long-term memory subsystem
    /// (plan 1791267136806, §1.6). Defaults to `false` so a user
    /// who never opens Settings → Memory is never auto-injected
    /// and the LLM is told to refuse `memory_store` calls.
    pub memory_enabled: bool,
    /// Per-user dev-sandbox write capability (plan 1796759253278).
    /// `None` (NULL) = no opinion; the effective capability is
    /// `[sandboxes].write_enabled` (global lock) ?? this ?? `true`.
    pub sandbox_write: Option<bool>,
    /// Per-user dev-sandbox exec capability. Same tri-state as
    /// `sandbox_write`, driven by `[sandboxes].exec_enabled`.
    pub sandbox_exec: Option<bool>,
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
    /// Plan 1796759253278: per-user sandbox capability knobs.
    /// `None` stores NULL ("no opinion" — the global lock or the
    /// `true` default decides).
    pub sandbox_write: Option<bool>,
    pub sandbox_exec: Option<bool>,
}

// ---- Document row -------------------------------------------------------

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

// ---- Blueprints + tasks (plan 1796228370881, replaces saved_prompts) ----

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
    pub position: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parameters for [`crate::blueprints::Blueprints::create`] / `update`.
/// `graph` is the raw JSON text.
#[derive(Debug, Clone)]
pub struct NewBlueprint {
    pub name: String,
    pub description: String,
    pub graph: String,
}

/// One row of the `tasks` table: a named reference to a blueprint.
/// `params` is the JSON object `{node_id: {field: value}}` of stored
/// values for the blueprint's `input.*` nodes, reused on every run.
#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: Uuid,
    pub name: String,
    pub blueprint_id: Uuid,
    /// JSON object text (`{}` when empty).
    pub params: String,
    /// Sandbox attached to the task (plan 1796759253278, migration
    /// 0025). Resolved at run time; precedence task > chat session.
    pub sandbox_id: Option<Uuid>,
    pub position: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parameters for [`crate::tasks::Tasks::create`] / `update`.
#[derive(Debug, Clone)]
pub struct NewTask {
    pub name: String,
    pub blueprint_id: Uuid,
    /// JSON object text of stored input values (`{}` when empty).
    pub params: String,
    /// Sandbox attached to the task (plan 1796759253278).
    pub sandbox_id: Option<Uuid>,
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
    /// `"webhook"` (migration 0023).
    pub source: String,
    /// Set when `source = "schedule"`; NULLed when the schedule is
    /// deleted (the run history outlives the schedule).
    pub schedule_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Parameters for [`crate::blueprints::Blueprints::start_run`].
#[derive(Debug, Clone)]
pub struct NewBlueprintRun {
    pub blueprint_id: Uuid,
    pub inputs: String,
    /// See [`BlueprintRunRow::source`]; defaults to `"manual"`.
    pub source: String,
    /// See [`BlueprintRunRow::schedule_id`].
    pub schedule_id: Option<Uuid>,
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
    /// `"manual"` | `"schedule"` | `"webhook"` (migration 0023).
    pub source: String,
    /// `"running"` | `"ok"` | `"failed"`.
    pub status: String,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

// ---- Per-user MCP servers (plan 1796030114001 phase 2) -----------------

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

/// Parameters for [`crate::mcp_servers::McpServers::create`] /
/// `update`. `tool_allowlist` is the raw JSON array text.
#[derive(Debug, Clone)]
pub struct NewMcpServer {
    pub name: String,
    pub url: String,
    pub auth_kind: String,
    pub enabled: bool,
    pub tool_allowlist: String,
}

// ---- Per-user permanent tool permissions (plan 1796470390095) -----------

/// One row of the `tool_permissions` table: a tool the user
/// permanently allowed from the approval card ("Toujours autoriser",
/// sentinel `[APPROVE_PERMANENT:…]`). Only the snake_case agent
/// name is stored — never a credential (AGENTS.md §6).
#[derive(Debug, Clone)]
pub struct ToolPermissionRow {
    pub id: Uuid,
    pub tool_name: String,
    pub created_at: DateTime<Utc>,
}

// ---- Per-user LLM providers (plan 1796220971384 phase 1) ----------------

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

/// Parameters for [`crate::llm_providers::LlmProviders::create`] /
/// `update`. `visible_models` is the raw JSON text (`"all"` or an array).
#[derive(Debug, Clone)]
pub struct NewLlmProvider {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    pub visible_models: String,
    pub enabled: bool,
}

// ---- GitHub L2 cache (plan 1795894436141 residual §1) ------------------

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

// ---- AuthUser (request identity) ---------------------------------------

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

// ---- Migration primitives ---------------------------------------------

/// One row of the migration status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRow {
    pub version: i64,
    pub description: String,
}

/// Snapshot of the migration state at one point in time.
#[derive(Debug, Clone, Default)]
pub struct MigrationStatus {
    pub applied: Vec<MigrationRow>,
    pub pending: Vec<MigrationRow>,
    pub highest_applied: Option<i64>,
}

impl MigrationStatus {
    /// True when at least one migration is pending.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// True when no migration is applied (fresh DB).
    pub fn is_empty(&self) -> bool {
        self.applied.is_empty()
    }
}

// ---- Schedules + headless approvals (migration 0023) ------------------

/// One row of the `schedules` table: a cron schedule bound to one
/// task (plan 1796658886857 Axis 3). `next_run_at` is the supervisor's
/// due-cursor, precomputed by the server in UTC `YYYY-MM-DD HH:MM:SS`.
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

/// Parameters for [`crate::schedules::Schedules::create`] / `update`.
/// `next_run_at` is computed by the caller from `cron`.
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
/// parked for human consent (plan 1796658886857 §3.3). `args_summary`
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
    pub created_at: DateTime<Utc>,
}

/// Parameters for [`crate::pending_approvals::PendingApprovals::create`].
#[derive(Debug, Clone)]
pub struct NewPendingApproval {
    pub run_id: Uuid,
    pub tool_name: String,
    pub args_summary: String,
}

/// New row for the `webhook_events` table — one inbound provider
/// delivery (plan 1796658886857 Axis 3 §3.4 item 1, migration 0024).
/// The raw payload and the signature are never persisted (AGENTS.md
/// §6); only the payload hash is stored.
#[derive(Debug, Clone)]
pub struct NewWebhookEvent {
    pub id: Uuid,
    pub source: String,
    pub delivery_id: String,
    pub payload_sha256: String,
}

/// One row of the `webhook_events` table (migration 0024).
#[derive(Debug, Clone)]
pub struct WebhookEventRow {
    pub id: Uuid,
    pub source: String,
    pub delivery_id: String,
    pub event: Option<String>,
    pub repo: Option<String>,
    pub payload_sha256: String,
    pub user_id: Option<Uuid>,
    /// `"pending"` | `"processed"` | `"failed"` | `"ignored"`.
    pub status: String,
    pub received_at: DateTime<Utc>,
    pub processed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

//! `memory_browser` — the server-side state + shared helpers behind
//! the X5 Settings → Memory browser (plan 1797586592010 §5.4).
//!
//! The browser exposes BOTH memory families over HTTP under one
//! privacy contract:
//!
//! - List / search responses are **metadata-only** — plaintext
//!   `value` / `notes` / `content` is returned only by an explicit
//!   id-addressed detail request, never as a bulk list side effect.
//! - Search decrypts a BOUNDED candidate set server-side for BM25
//!   ([`nagent_support::bm25`]) but returns ids, taxonomy, rank and
//!   timestamps only; the user opens a result to reveal its content.
//! - Detail / edit / export run the high-confidence credential scan
//!   ([`nagent_agents::secret_scan`]): detail + edit refuse with a
//!   safe error, export substitutes `<redacted>`. Errors and audit
//!   rows never contain the matched value or any memory plaintext.
//! - Management routes stay usable when automatic memory injection is
//!   disabled (`LLM_ALLOW_USER_MEMORY` only kills the LLM path); a
//!   missing vault key disables plaintext detail / edit / export with
//!   a clear 503 while the metadata list keeps working.
//!
//! The state is deliberately tiny (DB + key) and HTTP-only: browser
//! operations never enter the `nagent-agents` capability traits.

use std::sync::Arc;

use nagent_db::types::{MemoryMeta, MemoryRow, ProjectMemoryMeta, ProjectMemoryRow};
use nagent_db::{Db, NewAuthEvent};
use secrecy::ExposeSecret;
use uuid::Uuid;

use crate::credentials::crypto::{EncryptedSecret, decrypt, encrypt};
use crate::credentials::key::CredentialsKey;

/// The browser state: the owner-scoped DB handle + the vault key
/// (`None` when no key is configured — plaintext surfaces then refuse
/// with 503, metadata stays available).
#[derive(Clone)]
pub struct MemoryBrowserState {
    pub db: Db,
    pub key: Option<Arc<CredentialsKey>>,
}

impl std::fmt::Debug for MemoryBrowserState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryBrowserState")
            .field("db", &"<nagent_db::Db>")
            .field("key", &self.key.as_ref().map(|_| "<CredentialsKey>"))
            .finish()
    }
}

/// Hard caps (plan §5.4): query length, page size, candidate
/// decryption, detail size, export size.
pub const QUERY_MAX_CHARS: usize = 100;
pub const PAGE_SIZE_MAX: usize = 100;
pub const PAGE_SIZE_DEFAULT: usize = 50;
pub const OFFSET_MAX: i64 = 10_000;
/// Detail bodies are capped so a pathological row cannot stream an
/// unbounded response (the encrypted column is bounded by the writer,
/// but the decrypted text gets one more cap here).
pub const DETAIL_MAX_CHARS: usize = 16 * 1024;
/// Export bounds (phase 5): one-time download, read-only.
pub const EXPORT_MAX_ROWS: usize = 500;
pub const EXPORT_MAX_BYTES: usize = 256 * 1024;

/// Normalize the browser query parameters: trim + cap the query,
/// clamp the page size / offset. Returns `(q, limit, offset)`.
pub fn normalize_params(
    q: Option<&str>,
    limit: Option<i64>,
    offset: Option<i64>,
) -> (Option<String>, usize, usize) {
    let q = q
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(QUERY_MAX_CHARS).collect::<String>());
    let limit = limit
        .unwrap_or(PAGE_SIZE_DEFAULT as i64)
        .clamp(1, PAGE_SIZE_MAX as i64) as usize;
    let offset = offset.unwrap_or(0).clamp(0, OFFSET_MAX) as usize;
    (q, limit, offset)
}

/// Decrypt one personal memory row's `value` (+ optional `notes`),
/// capped at [`DETAIL_MAX_CHARS`]. The key is required — the caller
/// maps a missing key to 503 before calling.
pub fn decrypt_personal(
    key: &CredentialsKey,
    row: &MemoryRow,
) -> Result<(String, Option<String>), crate::credentials::crypto::CryptoError> {
    let value = decrypt(
        key,
        &EncryptedSecret::from_parts(row.value_nonce.clone(), row.value_ciphertext.clone()),
    )?
    .expose_secret()
    .to_string();
    let notes = match (&row.notes_nonce, &row.notes_ciphertext) {
        (Some(nonce), Some(ct)) => Some(
            decrypt(key, &EncryptedSecret::from_parts(nonce.clone(), ct.clone()))?
                .expose_secret()
                .to_string(),
        ),
        _ => None,
    };
    Ok((
        value.chars().take(DETAIL_MAX_CHARS).collect(),
        notes.map(|n| n.chars().take(DETAIL_MAX_CHARS).collect()),
    ))
}

/// Decrypt one project memory row's `content`, capped at
/// [`DETAIL_MAX_CHARS`].
pub fn decrypt_project(
    key: &CredentialsKey,
    row: &ProjectMemoryRow,
) -> Result<String, crate::credentials::crypto::CryptoError> {
    decrypt(
        key,
        &EncryptedSecret::from_parts(row.content_nonce.clone(), row.content_ciphertext.clone()),
    )
    .map(|s| s.expose_secret().chars().take(DETAIL_MAX_CHARS).collect())
}

/// Encrypt edited plaintext for the browser edit paths (the routes
/// scan the plaintext BEFORE calling this — a refused edit never
/// reaches the DB).
pub fn seal(key: &CredentialsKey, plaintext: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let sealed = encrypt(key, plaintext).map_err(|_| "encryption failed".to_string())?;
    Ok((sealed.nonce, sealed.ciphertext))
}

/// The credential-scan gate for detail / edit (plan §3.2): `Err`
/// carries the detector label — never the matched value — and the
/// route maps it to a safe refusal. Export uses the same gate but
/// substitutes `<redacted>` instead of refusing.
pub fn scan_content(text: &str) -> Result<(), &'static str> {
    match nagent_agents::secret_scan::detect_secret_kind(text) {
        Some(_) => Err("a credential marker"),
        None => Ok(()),
    }
}

/// One browser search hit: the metadata row + its BM25 rank.
#[derive(Debug, Clone)]
pub struct SearchHit<T> {
    pub meta: T,
    pub rank: f64,
}

/// BM25 search over the bounded decrypted candidate set (plan §3.2):
/// fetch up to
/// [`nagent_db::project_memories::SEARCH_CANDIDATE_HARD_LIMIT`]
/// newest-first rows, decrypt them, rank the taxonomy plus the value
/// (and notes) against `q`, drop zero-score rows, and paginate
/// IN MEMORY (the candidate set is the bounded universe — the plan's
/// "bounded search"). [`nagent_support::bm25::bm25_scores`] already
/// returns rank-descending, non-zero-only pairs. Returns the page
/// plus the total match count.
pub async fn search_personal(
    db: &Db,
    key: &CredentialsKey,
    user_id: Uuid,
    q: &str,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchHit<MemoryMeta>>, usize), nagent_db::Error> {
    let rows = db
        .for_user(user_id)
        .memories()
        .list_rows_capped(nagent_db::project_memories::SEARCH_CANDIDATE_HARD_LIMIT)
        .await?;
    let mut metas: Vec<MemoryMeta> = Vec::with_capacity(rows.len());
    let mut docs: Vec<String> = Vec::with_capacity(rows.len());
    for row in &rows {
        let (value, notes) = match decrypt_personal(key, row) {
            Ok(v) => v,
            // An undecryptable row simply does not match — the
            // candidate set is best-effort by design.
            Err(_) => continue,
        };
        let mut doc = format!("{} {} {}", row.subject, row.predicate, row.tags);
        doc.push(' ');
        doc.push_str(&value);
        if let Some(notes) = notes {
            doc.push(' ');
            doc.push_str(&notes);
        }
        docs.push(doc);
        metas.push(meta_of(row));
    }
    let ranked = nagent_support::bm25::bm25_scores(q, &docs);
    let total = ranked.len();
    let hits = ranked
        .into_iter()
        .skip(offset)
        .take(limit)
        .filter_map(|(idx, score)| {
            metas.get(idx).map(|meta| SearchHit {
                meta: meta.clone(),
                rank: score,
            })
        })
        .collect();
    Ok((hits, total))
}

/// Project-memory variant of [`search_personal`]: the ranked document
/// is `kind + decrypted content`, scoped to one project when
/// `project_key` is `Some` and to one kind when `kind` is `Some` (the
/// kind filter narrows the candidate set BEFORE ranking, so the
/// filter and the search compose and `total` is the filtered match
/// count).
// The browser's search knobs (project scope, kind scope, query, page)
// are orthogonal inputs of one operation — a parameter struct would
// only obscure the single call site in the project-memories route.
#[allow(clippy::too_many_arguments)]
pub async fn search_project(
    db: &Db,
    key: &CredentialsKey,
    user_id: Uuid,
    project_key: Option<&str>,
    kind: Option<&str>,
    q: &str,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchHit<ProjectMemoryMeta>>, usize), nagent_db::Error> {
    let rows = db
        .for_user(user_id)
        .project_memories()
        .list_rows_capped(
            project_key,
            nagent_db::project_memories::SEARCH_CANDIDATE_HARD_LIMIT,
        )
        .await?;
    let mut metas: Vec<ProjectMemoryMeta> = Vec::with_capacity(rows.len());
    let mut docs: Vec<String> = Vec::with_capacity(rows.len());
    for row in &rows {
        if kind.is_some_and(|k| row.kind != k) {
            continue;
        }
        let content = match decrypt_project(key, row) {
            Ok(c) => c,
            Err(_) => continue,
        };
        docs.push(format!("{} {}", row.kind, content));
        metas.push(ProjectMemoryMeta {
            id: row.id,
            project_key: row.project_key.clone(),
            kind: row.kind.clone(),
            origin: row.origin.clone(),
            confidence: row.confidence,
            source_session_id: row.source_session_id.clone(),
            created_at: row.created_at,
            updated_at: row.updated_at,
            last_used_at: row.last_used_at,
            revision: row.revision.clone(),
        });
    }
    let ranked = nagent_support::bm25::bm25_scores(q, &docs);
    let total = ranked.len();
    let hits = ranked
        .into_iter()
        .skip(offset)
        .take(limit)
        .filter_map(|(idx, score)| {
            metas.get(idx).map(|meta| SearchHit {
                meta: meta.clone(),
                rank: score,
            })
        })
        .collect();
    Ok((hits, total))
}

/// Content-free audit row for the browser mutations (plan §5.4: the
/// audit kinds carry outcome / counts, never content).
pub fn audit(db: &Db, user_id: Uuid, kind: &'static str) {
    let ev = NewAuthEvent::auth(Some(user_id), kind, "memory_browser");
    db.admin().events.record(ev);
}

/// Map a [`MemoryMeta`] to the browser list / search JSON shape.
pub fn personal_meta_json(meta: &MemoryMeta, rank: Option<f64>) -> serde_json::Value {
    serde_json::json!({
        "id": meta.id.to_string(),
        "subject": meta.subject,
        "predicate": meta.predicate,
        "tags": meta.tags,
        "confidence": meta.confidence,
        "source_session_id": meta.source_session_id,
        "source_kind": meta.source_kind,
        "created_at": meta.created_at.to_rfc3339(),
        "revision": meta.revision,
        "last_used_at": meta.last_used_at.map(|d| d.to_rfc3339()),
        "expires_at": meta.expires_at.map(|d| d.to_rfc3339()),
        "rank": rank,
    })
}

/// Map a [`ProjectMemoryMeta`] to the browser list / search JSON
/// shape (plus the safe display label).
pub fn project_meta_json(meta: &ProjectMemoryMeta, rank: Option<f64>) -> serde_json::Value {
    serde_json::json!({
        "id": meta.id.to_string(),
        "project_key": meta.project_key,
        "project_label": crate::project_memories::identity::project_display_label(&meta.project_key),
        "kind": meta.kind,
        "origin": meta.origin,
        "confidence": meta.confidence,
        "source_session_id": meta.source_session_id,
        "created_at": meta.created_at.to_rfc3339(),
        "updated_at": meta.updated_at.map(|d| d.to_rfc3339()),
        "revision": meta.revision,
        "last_used_at": meta.last_used_at.map(|d| d.to_rfc3339()),
        "rank": rank,
    })
}

/// `MemoryRow` → metadata (the search path decrypts the value for
/// ranking but returns only the metadata half).
fn meta_of(row: &MemoryRow) -> MemoryMeta {
    MemoryMeta {
        id: row.id,
        subject: row.subject.clone(),
        predicate: row.predicate.clone(),
        tags: row.tags.clone(),
        confidence: row.confidence,
        source_session_id: row.source_session_id.clone(),
        source_kind: row.source_kind.clone(),
        created_at: row.created_at,
        revision: row.revision.clone(),
        last_used_at: row.last_used_at,
        expires_at: row.expires_at,
    }
}

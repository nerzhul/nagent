//! Per-user long-term memory HTTP surface (X5 browser, plan
//! 1797586592010 §5.4).
//!
//! Four routes share the `auth.enabled` boundary:
//!
//! - `GET /api/memories?q=&limit=&offset=` — list / bounded search
//!   of metadata rows. **Metadata only**: the encrypted bytes are not
//!   returned over HTTP. With `q`, a bounded candidate set is
//!   decrypted server-side for BM25 ranking; the response still
//!   carries ids, taxonomy, rank and timestamps only — the user opens
//!   a result to reveal its content.
//! - `GET /api/memories/{id}` — explicit plaintext detail (decrypted
//!   `value` / `notes` + `revision`). Credential-scanned: a match
//!   refuses with 422 and a safe error. Missing vault key → 503.
//! - `PATCH /api/memories/{id}` — edit with an optimistic
//!   `expected_revision` (stale → 409, foreign/missing → 404). The
//!   edited plaintext is credential-scanned before re-encryption;
//!   provenance (`source_session_id` / `source_kind`) is immutable.
//! - `DELETE /api/memories/{id}` — forget one memory by id.
//!   `ScopedMemories::forget` is filtered on `user_id`, so a
//!   cross-user attempt returns `404` (no row exists from the
//!   caller's perspective).
//!
//! All routes sit on the protected subtree so they inherit the
//! `RequireAuth` + CSRF middleware automatically. They are mounted
//! in [`crate::http::build_router`] (gated on `auth.enabled`)
//! alongside `/api/me/preferences`.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use std::sync::Arc;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::memory_browser;

/// Query parameters of `GET /api/memories`.
#[derive(Debug, Deserialize)]
pub struct ListMemoriesQuery {
    /// Case-insensitive search over the taxonomy + (decrypted) value.
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

/// `GET /api/memories` — list the authenticated user's metadata
/// rows, newest first, or a bounded BM25 search when `q` is set.
///
/// Returns 200 with `{ "data": [...], "count": N, "total": M }`.
/// Every entry is metadata-only (no plaintext), regardless of the
/// search path.
pub async fn list_memories_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(query): Query<ListMemoriesQuery>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/memories mounted without a memory browser state".into(),
    ))?;
    let (q, limit, offset) =
        memory_browser::normalize_params(query.q.as_deref(), query.limit, query.offset);
    let scoped = browser.db.for_user(user.id);

    let (data, total) = match (&q, browser.key.as_ref()) {
        // Search WITH a vault key: bounded candidate decryption +
        // BM25 (plan §3.2).
        (Some(q), Some(key)) => {
            let (hits, total) =
                memory_browser::search_personal(&browser.db, key, user.id, q, limit, offset)
                    .await
                    .map_err(|e| AuthError::Internal(format!("memory search failed: {e}")))?;
            let data: Vec<serde_json::Value> = hits
                .iter()
                .map(|h| memory_browser::personal_meta_json(&h.meta, Some(h.rank)))
                .collect();
            (data, total)
        }
        // Search WITHOUT a vault key (or no query): the repo's
        // taxonomy LIKE filter + deterministic pagination. The
        // encrypted value is never scanned — a documented degradation
        // (plan §3.2: the key-less deployment still lists + forgets).
        _ => {
            let rows = scoped
                .memories()
                .list_meta_page(q.as_deref(), limit, offset)
                .await
                .map_err(|e| AuthError::Internal(format!("memory list failed: {e}")))?;
            let total = scoped
                .memories()
                .count_meta(q.as_deref())
                .await
                .map_err(|e| AuthError::Internal(format!("memory count failed: {e}")))?;
            let data: Vec<serde_json::Value> = rows
                .iter()
                .map(|m| memory_browser::personal_meta_json(m, None))
                .collect();
            (data, total as usize)
        }
    };
    Ok(Json(json!({ "data": data, "count": data.len(), "total": total })).into_response())
}

/// Path parameter of the id-addressed memory routes.
#[derive(Debug, Deserialize)]
pub struct MemoryIdPath {
    pub id: String,
}

/// Body of `PATCH /api/memories/{id}`. `expected_revision` is the
/// opaque token the detail / list responses returned verbatim; a
/// mismatch is a 409 (two open tabs cannot silently overwrite each
/// other).
#[derive(Debug, Deserialize)]
pub struct EditMemoryBody {
    pub subject: String,
    pub predicate: String,
    #[serde(default)]
    pub tags: String,
    pub value: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub confidence: Option<f32>,
    pub expected_revision: String,
}

/// `GET /api/memories/{id}` — the explicit plaintext detail (plan
/// §3.2: plaintext is returned ONLY by this id-addressed request).
///
/// - 404 — foreign or missing id (indistinguishable).
/// - 422 — the stored content matches the credential scan (the label
///   never contains the matched value); Forget stays available.
/// - 503 — no vault key: plaintext detail is disabled, the metadata
///   list keeps working.
pub async fn get_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<MemoryIdPath>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/memories/{id} GET mounted without a memory browser state".into(),
    ))?;
    let memory_id = parse_id(&path.id)?;
    let row = browser
        .db
        .for_user(user.id)
        .memories()
        .get_detail(memory_id)
        .await
        .map_err(|e| AuthError::Internal(format!("memory detail failed: {e}")))?;
    let Some(row) = row else {
        return Err(AuthError::NotFound);
    };
    let Some(key) = browser.key.as_ref() else {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "vault key unavailable — plaintext detail disabled" })),
        )
            .into_response());
    };
    let (value, notes) = memory_browser::decrypt_personal(key, &row)
        .map_err(|_| AuthError::Internal("memory decrypt failed".into()))?;
    // Credential scan (plan §3.2): detail fails with a safe error —
    // the label never contains the matched value. Forget stays
    // available through DELETE.
    let scan = memory_browser::scan_content(&value).and_then(|()| match notes.as_deref() {
        Some(notes) => memory_browser::scan_content(notes),
        None => Ok(()),
    });
    if let Err(label) = scan {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": format!("memory content matches {label} — it was not revealed; forget it instead")
            })),
        )
            .into_response());
    }
    Ok(Json(json!({
        "id": row.id.to_string(),
        "subject": row.subject,
        "predicate": row.predicate,
        "tags": row.tags,
        "value": value,
        "notes": notes,
        "confidence": row.confidence,
        "source_session_id": row.source_session_id,
        "source_kind": row.source_kind,
        "created_at": row.created_at.to_rfc3339(),
        "revision": row.revision,
        "last_used_at": row.last_used_at.map(|d| d.to_rfc3339()),
        "expires_at": row.expires_at.map(|d| d.to_rfc3339()),
    }))
    .into_response())
}

/// `PATCH /api/memories/{id}` — edit a memory with an optimistic
/// revision check (plan §5.4).
///
/// - 400 — empty subject / predicate, out-of-range confidence, or
///   credential-like value / notes (the scan refuses BEFORE
///   re-encryption; the label never contains the matched value).
/// - 404 — foreign or missing id.
/// - 409 — stale `expected_revision`.
/// - 503 — no vault key (the edit path needs it to re-encrypt).
pub async fn edit_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<MemoryIdPath>,
    Json(body): Json<EditMemoryBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/memories/{id} PATCH mounted without a memory browser state".into(),
    ))?;
    let memory_id = parse_id(&path.id)?;
    let Some(key) = browser.key.as_ref() else {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "vault key unavailable — memory edit disabled" })),
        )
            .into_response());
    };

    let subject = body.subject.trim();
    let predicate = body.predicate.trim();
    if subject.is_empty() || subject.chars().count() > 200 {
        return Err(AuthError::BadRequest(
            "`subject` must be 1..=200 chars".into(),
        ));
    }
    if predicate.is_empty() || predicate.chars().count() > 200 {
        return Err(AuthError::BadRequest(
            "`predicate` must be 1..=200 chars".into(),
        ));
    }
    let confidence = body.confidence.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&confidence) {
        return Err(AuthError::BadRequest(
            "`confidence` must be within 0.0..=1.0".into(),
        ));
    }
    // Credential scan BEFORE re-encryption (AGENTS.md §6): the edit
    // is refused with the detector label, never the matched value.
    memory_browser::scan_content(&body.value)
        .map_err(|label| AuthError::BadRequest(format!("value matches {label} — edit refused")))?;
    if let Some(notes) = body.notes.as_deref() {
        memory_browser::scan_content(notes).map_err(|label| {
            AuthError::BadRequest(format!("notes match {label} — edit refused"))
        })?;
    }

    let (value_nonce, value_ciphertext) =
        memory_browser::seal(key, &body.value).map_err(AuthError::Internal)?;
    let (notes_nonce, notes_ciphertext) = match body.notes.as_deref() {
        Some(notes) => {
            let (n, c) = memory_browser::seal(key, notes).map_err(AuthError::Internal)?;
            (Some(n), Some(c))
        }
        None => (None, None),
    };

    let new_revision = browser
        .db
        .for_user(user.id)
        .memories()
        .update(
            memory_id,
            nagent_db::types::MemoryUpdateRequest {
                subject: subject.to_string(),
                predicate: predicate.to_string(),
                tags: body.tags.trim().to_string(),
                value_nonce,
                value_ciphertext,
                notes_nonce,
                notes_ciphertext,
                confidence,
            },
            body.expected_revision.trim(),
        )
        .await
        .map_err(|e| AuthError::Internal(format!("memory update failed: {e}")))?;
    let Some(new_revision) = new_revision else {
        // Stale revision OR foreign/missing id. Distinguish with an
        // owner-scoped detail read: a visible row means the revision
        // was stale (409); an invisible one is the indistinguishable
        // 404.
        let visible = browser
            .db
            .for_user(user.id)
            .memories()
            .get_detail(memory_id)
            .await
            .map_err(|e| AuthError::Internal(format!("memory detail failed: {e}")))?;
        if visible.is_some() {
            return Err(AuthError::Conflict(
                "stale revision — reload the memory and retry".into(),
            ));
        }
        return Err(AuthError::NotFound);
    };
    memory_browser::audit(&browser.db, user.id, "memory_update");
    Ok(Json(json!({ "id": memory_id.to_string(), "revision": new_revision })).into_response())
}

/// `DELETE /api/memories/{id}` — forget one memory. Cross-user
/// attempts return `404` (the row is invisible to the caller)
/// instead of leaking the existence of another user's row.
///
/// CSRF-protected: the `RequireAuth` middleware on the protected
/// subtree enforces the `x-csrf-token` header check on every
/// non-GET verb.
pub async fn delete_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<MemoryIdPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let memory_id = parse_id(&path.id)?;
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/memories/{id} DELETE mounted without a memory browser state".into(),
    ))?;
    let affected = browser
        .db
        .for_user(user.id)
        .memories()
        .forget(memory_id)
        .await
        .map_err(|e| AuthError::Internal(format!("memory_forget failed: {e}")))?;
    if affected == 0 {
        // Cross-user OR non-existent. Both surface as 404 — the
        // caller cannot tell which.
        return Err(AuthError::NotFound);
    }
    memory_browser::audit(&browser.db, user.id, "memory_forget");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

fn parse_id(raw: &str) -> Result<Uuid, AuthError> {
    Uuid::parse_str(raw.trim())
        .map_err(|_| AuthError::BadRequest(format!("`id` must be a UUID; received {raw:?}")))
}

/// Build the `/api/memories/*` router. Mounted on the auth-protected
/// subtree (`RequireAuth` + CSRF middleware) by
/// [`crate::http::build_router`].
pub fn build_memories_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/memories", get(list_memories_handler))
        .route(
            "/api/memories/{id}",
            get(get_memory_handler)
                .patch(edit_memory_handler)
                .delete(delete_memory_handler),
        )
}

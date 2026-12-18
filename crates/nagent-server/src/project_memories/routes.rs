//! Per-project learned-memory HTTP surface (X5 browser "Projects"
//! tab, plan 1797586592010 §5.4).
//!
//! Six routes share the `auth.enabled` boundary:
//!
//! - `GET /api/project-memories/projects` — per-project summaries
//!   (key, safe display label, counts, latest activity). No content.
//! - `GET /api/project-memories?project_key=&kind=&q=&limit=&offset=`
//!   — metadata-only list / bounded BM25 search with kind filters
//!   (digest included). Plaintext never leaves in a list response.
//! - `GET /api/project-memories/{id}` — explicit plaintext detail
//!   (decrypted `content` + `origin` + source session + `revision`),
//!   credential-scanned like the personal detail.
//! - `PATCH /api/project-memories/{id}` — edit kind / content /
//!   confidence with an optimistic `expected_revision`; every browser
//!   edit flips `origin` to `manual` (repository invariant) so a
//!   later automatic digest refresh cannot overwrite the curated
//!   edit. `project_key` / `source_session_id` are immutable.
//! - `DELETE /api/project-memories/{id}` — owner-scoped forget,
//!   indistinguishable 404, CSRF.
//! - `GET /api/project-memories/export?project_key=&format=markdown`
//!   — one-time read-only Markdown download (phase 5). Content is
//!   credential-SCANNED: a matching entry is substituted with
//!   `<redacted>` rather than exported; the DB stays the store of
//!   record.
//!
//! All routes sit on the protected subtree so they inherit the
//! `RequireAuth` + CSRF middleware automatically. Mounted beside
//! `mount_memories` in [`crate::http::build_router`].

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

/// The `kind` values the browser edit accepts (the repository /
/// agent layer validates the same set).
const EDITABLE_KINDS: &[&str] = &["fact", "gotcha", "decision", "digest"];

/// Query parameters of `GET /api/project-memories`.
#[derive(Debug, Deserialize)]
pub struct ListProjectMemoriesQuery {
    /// Scope to one project (the browser's project selector).
    #[serde(default)]
    pub project_key: Option<String>,
    /// Filter by kind (`fact` / `gotcha` / `decision` / `digest`).
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

/// Query parameters of `GET /api/project-memories/export`.
#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub project_key: String,
    /// Only `markdown` is supported in phase 5.
    #[serde(default)]
    pub format: Option<String>,
}

/// `GET /api/project-memories/projects` — the project selector
/// source: one entry per `project_key` the user has memories under.
pub async fn list_projects_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories/projects mounted without a memory browser state".into(),
    ))?;
    let summaries = browser
        .db
        .for_user(user.id)
        .project_memories()
        .project_summaries()
        .await
        .map_err(|e| AuthError::Internal(format!("project summaries failed: {e}")))?;
    let data: Vec<serde_json::Value> = summaries
        .iter()
        .map(|s| {
            json!({
                "project_key": s.project_key,
                "project_label": crate::project_memories::identity::project_display_label(&s.project_key),
                "count": s.count,
                "latest_created_at": s.latest_created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
}

/// `GET /api/project-memories` — metadata-only list / bounded search.
pub async fn list_project_memories_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(query): Query<ListProjectMemoriesQuery>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories mounted without a memory browser state".into(),
    ))?;
    let (q, limit, offset) =
        memory_browser::normalize_params(query.q.as_deref(), query.limit, query.offset);
    let project_key = query
        .project_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && EDITABLE_KINDS.contains(s));
    let scoped = browser.db.for_user(user.id);

    let (data, total) = match (&q, browser.key.as_ref()) {
        // Search WITH a vault key: bounded candidate decryption +
        // BM25 over the decrypted content (plan §3.2). The kind
        // filter narrows the candidate set inside the search so
        // `total` is the filtered match count.
        (Some(q), Some(key)) => {
            let (hits, total) = memory_browser::search_project(
                &browser.db,
                key,
                user.id,
                project_key,
                kind,
                q,
                limit,
                offset,
            )
            .await
            .map_err(|e| AuthError::Internal(format!("project memory search failed: {e}")))?;
            let data: Vec<serde_json::Value> = hits
                .iter()
                .map(|h| memory_browser::project_meta_json(&h.meta, Some(h.rank)))
                .collect();
            (data, total)
        }
        // No query (or no key): the repository's metadata list with
        // kind / project filters + deterministic pagination.
        _ => {
            let rows = scoped
                .project_memories()
                .list_meta(project_key, kind, limit, offset)
                .await
                .map_err(|e| AuthError::Internal(format!("project memory list failed: {e}")))?;
            let total = scoped
                .project_memories()
                .count_meta(project_key, kind)
                .await
                .map_err(|e| AuthError::Internal(format!("project memory count failed: {e}")))?;
            let data: Vec<serde_json::Value> = rows
                .iter()
                .map(|m| memory_browser::project_meta_json(m, None))
                .collect();
            (data, total as usize)
        }
    };
    Ok(Json(json!({ "data": data, "count": data.len(), "total": total })).into_response())
}

/// Path parameter of the id-addressed project-memory routes.
#[derive(Debug, Deserialize)]
pub struct ProjectMemoryIdPath {
    pub id: String,
}

/// Body of `PATCH /api/project-memories/{id}`.
#[derive(Debug, Deserialize)]
pub struct EditProjectMemoryBody {
    pub kind: String,
    pub content: String,
    #[serde(default)]
    pub confidence: Option<f32>,
    pub expected_revision: String,
}

/// `GET /api/project-memories/{id}` — explicit plaintext detail.
///
/// - 404 — foreign, missing, or non-digest-visible id (all
///   indistinguishable).
/// - 422 — credential scan refusal (label only).
/// - 503 — no vault key.
pub async fn get_project_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ProjectMemoryIdPath>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories/{id} GET mounted without a memory browser state".into(),
    ))?;
    let id = parse_id(&path.id)?;
    let row = browser
        .db
        .for_user(user.id)
        .project_memories()
        .get_detail(id)
        .await
        .map_err(|e| AuthError::Internal(format!("project memory detail failed: {e}")))?;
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
    let content = memory_browser::decrypt_project(key, &row)
        .map_err(|_| AuthError::Internal("project memory decrypt failed".into()))?;
    if let Err(label) = memory_browser::scan_content(&content) {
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
        "project_key": row.project_key,
        "project_label": crate::project_memories::identity::project_display_label(&row.project_key),
        "kind": row.kind,
        "origin": row.origin,
        "content": content,
        "confidence": row.confidence,
        "source_session_id": row.source_session_id,
        "created_at": row.created_at.to_rfc3339(),
        "updated_at": row.updated_at.map(|d| d.to_rfc3339()),
        "revision": row.revision,
        "last_used_at": row.last_used_at.map(|d| d.to_rfc3339()),
    }))
    .into_response())
}

/// `PATCH /api/project-memories/{id}` — edit with an optimistic
/// revision check. The repository flips `origin` to `manual` on every
/// browser edit (curated edits survive later automatic refreshes).
pub async fn edit_project_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<ProjectMemoryIdPath>,
    Json(body): Json<EditProjectMemoryBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories/{id} PATCH mounted without a memory browser state".into(),
    ))?;
    let id = parse_id(&path.id)?;
    let Some(key) = browser.key.as_ref() else {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "vault key unavailable — memory edit disabled" })),
        )
            .into_response());
    };
    let kind = body.kind.trim();
    if !EDITABLE_KINDS.contains(&kind) {
        return Err(AuthError::BadRequest(format!(
            "`kind` must be one of {EDITABLE_KINDS:?}"
        )));
    }
    let confidence = body.confidence.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&confidence) {
        return Err(AuthError::BadRequest(
            "`confidence` must be within 0.0..=1.0".into(),
        ));
    }
    // Credential scan BEFORE re-encryption (AGENTS.md §6).
    memory_browser::scan_content(&body.content).map_err(|label| {
        AuthError::BadRequest(format!("content matches {label} — edit refused"))
    })?;
    let (content_nonce, content_ciphertext) =
        memory_browser::seal(key, &body.content).map_err(AuthError::Internal)?;
    let new_revision = browser
        .db
        .for_user(user.id)
        .project_memories()
        .update(
            id,
            nagent_db::types::ProjectMemoryUpdateRequest {
                kind: kind.to_string(),
                content_nonce,
                content_ciphertext,
                confidence,
            },
            body.expected_revision.trim(),
        )
        .await
        .map_err(|e| AuthError::Internal(format!("project memory update failed: {e}")))?;
    let Some(new_revision) = new_revision else {
        // Stale revision OR foreign/missing id — distinguish with an
        // owner-scoped detail read.
        let visible = browser
            .db
            .for_user(user.id)
            .project_memories()
            .get_detail(id)
            .await
            .map_err(|e| AuthError::Internal(format!("project memory detail failed: {e}")))?;
        if visible.is_some() {
            return Err(AuthError::Conflict(
                "stale revision — reload the memory and retry".into(),
            ));
        }
        return Err(AuthError::NotFound);
    };
    memory_browser::audit(&browser.db, user.id, "project_memory_update");
    Ok(Json(json!({ "id": id.to_string(), "revision": new_revision })).into_response())
}

/// `DELETE /api/project-memories/{id}` — owner-scoped forget.
pub async fn delete_project_memory_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<ProjectMemoryIdPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let id = parse_id(&path.id)?;
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories/{id} DELETE mounted without a memory browser state".into(),
    ))?;
    let affected = browser
        .db
        .for_user(user.id)
        .project_memories()
        .forget(id)
        .await
        .map_err(|e| AuthError::Internal(format!("project memory forget failed: {e}")))?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    memory_browser::audit(&browser.db, user.id, "project_memory_forget");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// `GET /api/project-memories/export?project_key=&format=markdown` —
/// the phase-5 read-only Markdown download (plan §1: "Optional
/// read-only Markdown export … The DB remains the store of record").
///
/// - 400 — an unsupported `format`.
/// - 503 — no vault key (the export decrypts).
///
/// Content bounds: at most [`memory_browser::EXPORT_MAX_ROWS`] rows
/// and [`memory_browser::EXPORT_MAX_BYTES`] bytes; credential-like
/// entries are substituted with `<redacted>` (the scan never leaks
/// the matched value into the attachment).
pub async fn export_project_memories_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, AuthError> {
    let browser = state.memory_browser.as_ref().ok_or(AuthError::Internal(
        "/api/project-memories/export mounted without a memory browser state".into(),
    ))?;
    let format = query.format.as_deref().unwrap_or("markdown").trim();
    if format != "markdown" {
        return Err(AuthError::BadRequest("`format` must be `markdown`".into()));
    }
    let project_key = query.project_key.trim();
    if project_key.is_empty() || project_key.chars().count() > 500 {
        return Err(AuthError::BadRequest(
            "`project_key` must be 1..=500 chars".into(),
        ));
    }
    let Some(key) = browser.key.as_ref() else {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "vault key unavailable — export disabled" })),
        )
            .into_response());
    };
    let rows = browser
        .db
        .for_user(user.id)
        .project_memories()
        .list_rows_capped(Some(project_key), memory_browser::EXPORT_MAX_ROWS)
        .await
        .map_err(|e| AuthError::Internal(format!("project memory export failed: {e}")))?;

    let label = crate::project_memories::identity::project_display_label(project_key);
    let mut out = String::from("# Project memories — ");
    out.push_str(&label);
    out.push_str("\n\n");
    let mut bytes = out.len();
    let mut redacted = 0usize;
    for row in &rows {
        let kind = row.kind.clone();
        let content = match memory_browser::decrypt_project(key, row) {
            Ok(c) => c,
            Err(_) => "<undecryptable>".to_string(),
        };
        // Scan + redact (AGENTS.md §6): a credential-like entry is
        // substituted, never exported.
        let content = if memory_browser::scan_content(&content).is_err() {
            redacted += 1;
            "<redacted>".to_string()
        } else {
            content
        };
        let session = row
            .source_session_id
            .as_deref()
            .unwrap_or("(no source session)");
        let entry = format!(
            "## {kind} (origin: {}, session: {session})\n\n{content}\n\n---\n\n",
            row.origin
        );
        bytes += entry.len();
        if bytes > memory_browser::EXPORT_MAX_BYTES {
            out.push_str("_Export truncated at the size cap._\n");
            break;
        }
        out.push_str(&entry);
    }
    memory_browser::audit(&browser.db, user.id, "project_memory_export");
    if redacted > 0 {
        out.push_str(&format!(
            "_{redacted} entr{} redacted (credential scan)._\n",
            if redacted == 1 { "y" } else { "ies" }
        ));
    }
    let fid = Uuid::new_v4().simple().to_string();
    let filename = format!("project-memories-{}.md", &fid[..8]);
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/markdown; charset=utf-8".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        out,
    )
        .into_response())
}

fn parse_id(raw: &str) -> Result<Uuid, AuthError> {
    Uuid::parse_str(raw.trim())
        .map_err(|_| AuthError::BadRequest(format!("`id` must be a UUID; received {raw:?}")))
}

/// Build the `/api/project-memories/*` router. Mounted on the
/// auth-protected subtree (`RequireAuth` + CSRF middleware) by
/// [`crate::http::build_router`], beside `mount_memories`.
pub fn build_project_memories_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/project-memories/projects", get(list_projects_handler))
        .route(
            "/api/project-memories/export",
            get(export_project_memories_handler),
        )
        .route("/api/project-memories", get(list_project_memories_handler))
        .route(
            "/api/project-memories/{id}",
            get(get_project_memory_handler)
                .patch(edit_project_memory_handler)
                .delete(delete_project_memory_handler),
        )
}

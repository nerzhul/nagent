//! `/api/skills*` HTTP surface — per-user skills CRUD (plan
//! 1796053196518 phase 1, the baseline migration).
//!
//! Routes (all on the auth-protected subtree, CSRF-checked on the
//! mutating ones):
//!
//! - `GET    /api/skills`        — list the caller's skills (metadata
//!   + body: the user owns them), ordered by `position`
//! - `POST   /api/skills`        — create one (409 on duplicate name,
//!   400 on slug / cap violations); appended at the end (`position`)
//! - `PUT    /api/skills/{name}`  — replace one (rename allowed; 404
//!   when absent or foreign-owned, 409 on name collision)
//! - `DELETE /api/skills/{name}`  — delete one (204 / 404)
//!
//! Cross-user access is invisible (`404`), never a leak — same
//! contract as `memories` / `mcp_servers`. No audit rows on this HTTP
//! CRUD (non-secret user content, like `mcp_servers`); the
//! chat-driven `save_skill` agent (phase 2) writes the
//! `skill_save_ok` audit row because it is a model-initiated write.
//! Error strings carry the skill name only, never the body
//! (AGENTS.md §6).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::json;

use nagent_db::NewSkill;
use nagent_db::skills::{MAX_DESCRIPTION_BYTES, MAX_SKILL_BODY_BYTES, is_valid_skill_name};

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;

fn row_to_json(row: &nagent_db::SkillRow) -> serde_json::Value {
    json!({
        "id": row.id.to_string(),
        "name": row.name,
        "description": row.description,
        "body": row.body,
        "enabled": row.enabled,
        "position": row.position,
        "created_at": row.created_at.to_rfc3339(),
        "updated_at": row.updated_at.to_rfc3339(),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct SkillBody {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    /// Absent on create = `true`; absent on update = keep the stored
    /// value.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Absent on create = append at the end; absent on update = keep
    /// the stored value.
    #[serde(default)]
    pub position: Option<i64>,
}

/// Validate the wire body (the repository re-validates too — plan
/// §1.2 wants the caps enforced in both layers).
fn validate_body(body: &SkillBody) -> Result<(), AuthError> {
    let name = body.name.trim();
    if !is_valid_skill_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug: 1-41 chars, starting with a lowercase letter or digit, \
             then lowercase letters, digits, `-` or `_` (it becomes the `load_skill` handle)"
                .into(),
        ));
    }
    if body.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`description` exceeds {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    if body.body.is_empty() {
        return Err(AuthError::BadRequest("`body` must not be empty".into()));
    }
    if body.body.len() > MAX_SKILL_BODY_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`body` exceeds {MAX_SKILL_BODY_BYTES} bytes"
        )));
    }
    Ok(())
}

fn skills_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    state
        .auth
        .as_ref()
        .map(|a| a.store.clone())
        .ok_or_else(|| AuthError::Internal("/api/skills mounted without an auth backend".into()))
}

/// `GET /api/skills` — list the caller's skills, ordered by position.
pub async fn list_skills(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = skills_store(&state)?;
    let rows = store
        .for_user(user.id)
        .skills()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<serde_json::Value> = rows.iter().map(row_to_json).collect();
    Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
}

/// `POST /api/skills` — create one. CSRF-protected. `201` with the
/// row, `409` on duplicate name, `400` on validation.
pub async fn create_skill(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<SkillBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    validate_body(&body)?;
    let store = skills_store(&state)?;
    let scoped = store.for_user(user.id).skills();
    let position = match body.position {
        Some(p) => p,
        None => scoped.count().await.map_err(AuthError::from)?,
    };
    let req = NewSkill {
        name: body.name.trim().to_string(),
        description: body.description,
        body: body.body,
        enabled: body.enabled.unwrap_or(true),
        position,
    };
    let row = scoped.create(req).await.map_err(AuthError::from)?;
    Ok((StatusCode::CREATED, Json(row_to_json(&row))).into_response())
}

/// `PUT /api/skills/{name}` — replace one (rename allowed).
/// CSRF-protected. `404` when absent or foreign-owned, `409` on name
/// collision.
pub async fn update_skill(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<String>,
    Json(body): Json<SkillBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    validate_body(&body)?;
    let old_name = path.trim().to_string();
    if old_name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let store = skills_store(&state)?;
    let scoped = store.for_user(user.id).skills();
    let existing = scoped
        .get(&old_name)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let req = NewSkill {
        name: body.name.trim().to_string(),
        description: body.description,
        body: body.body,
        enabled: body.enabled.unwrap_or(existing.enabled),
        position: body.position.unwrap_or(existing.position),
    };
    let row = scoped
        .update(&old_name, req)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(row_to_json(&row)).into_response())
}

/// `DELETE /api/skills/{name}` — delete one. CSRF-protected. `204` on
/// success, `404` when absent or foreign-owned.
pub async fn delete_skill(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = path.trim().to_string();
    if name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let store = skills_store(&state)?;
    let affected = store
        .for_user(user.id)
        .skills()
        .delete(&name)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Build the `/api/skills*` router. Mounted on the protected subtree
/// by [`crate::http::build_router`] (only fires inside the
/// `auth.enabled` block).
pub fn build_skills_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/skills", get(list_skills).post(create_skill))
        .route(
            "/api/skills/{name}",
            axum::routing::put(update_skill).delete(delete_skill),
        )
}

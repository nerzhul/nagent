//! Per-user saved prompts HTTP surface (plan 1795894436142).
//!
//! Four CRUD routes on the auth-protected subtree (they inherit the
//! `RequireAuth` + CSRF middleware automatically):
//!
//! - `GET    /api/prompts`        — list the caller's prompts, ordered
//! - `POST   /api/prompts`        — create one (409 on duplicate name)
//! - `PUT    /api/prompts/:name`  — replace one (404 when absent /
//!   foreign-owned, 409 when the new name collides)
//! - `DELETE /api/prompts/:name`  — delete one (204, 404 when absent)
//!
//! All rows are scoped through `UserDb::saved_prompts()`, so a
//! cross-user read/write is invisible (404) rather than an error that
//! leaks the existence of another user's prompt.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension as AxumExtension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use nagent_db::saved_prompts::{is_valid_name, MAX_DESCRIPTION_BYTES, MAX_PROMPT_BYTES};
use nagent_db::NewSavedPrompt;

use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::AppState;

/// JSON shape of one prompt row, shared by GET / POST / PUT.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptBody {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub prompt: String,
    /// JSON array of placeholder names, e.g. `["repo"]`. Stored
    /// verbatim after validation.
    #[serde(default = "default_variables")]
    pub variables: serde_json::Value,
}

fn default_variables() -> serde_json::Value {
    serde_json::Value::Array(Vec::new())
}

/// Validate the wire body and convert it into a repository request.
/// Returns the canonical `variables` JSON text (`"[]"` when empty).
fn validate_body(body: &PromptBody) -> Result<NewSavedPrompt, AuthError> {
    let name = body.name.trim();
    if !is_valid_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug: 1-41 chars, starting with a lowercase letter or digit, \
             then lowercase letters, digits, `-` or `_` (it becomes the `/name` command)"
                .into(),
        ));
    }
    if body.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`description` must be at most {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    let prompt = body.prompt.trim_end();
    if prompt.is_empty() {
        return Err(AuthError::BadRequest("`prompt` must not be empty".into()));
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`prompt` must be at most {MAX_PROMPT_BYTES} bytes"
        )));
    }
    // `variables` must be an array of non-empty slug-shaped strings;
    // anything else is a 400 so a malformed placeholder list cannot
    // reach the expansion path in the composer.
    let variables = match &body.variables {
        serde_json::Value::Array(items) => {
            for item in items {
                match item.as_str() {
                    Some(v) if is_valid_name(v) => {}
                    _ => {
                        return Err(AuthError::BadRequest(
                            "`variables` must be an array of slug-shaped names".into(),
                        ))
                    }
                }
            }
            serde_json::to_string(&body.variables)
                .map_err(|e| AuthError::Internal(format!("variables encode: {e}")))?
        }
        _ => {
            return Err(AuthError::BadRequest(
                "`variables` must be a JSON array of names".into(),
            ))
        }
    };
    Ok(NewSavedPrompt {
        name: name.to_string(),
        description: body.description.trim().to_string(),
        prompt: prompt.to_string(),
        variables,
    })
}

fn prompt_to_json(p: &nagent_db::SavedPrompt) -> serde_json::Value {
    let variables: serde_json::Value =
        serde_json::from_str(&p.variables).unwrap_or(serde_json::Value::Array(Vec::new()));
    json!({
        "id": p.id.to_string(),
        "name": p.name,
        "description": p.description,
        "prompt": p.prompt,
        "variables": variables,
        "position": p.position,
        "created_at": p.created_at.to_rfc3339(),
        "updated_at": p.updated_at.to_rfc3339(),
    })
}

/// `GET /api/prompts` — list the authenticated user's prompts.
pub async fn list_prompts_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/prompts mounted without an auth backend".into(),
        ))?
        .store
        .clone();
    let rows = store
        .for_user(user.id)
        .saved_prompts()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<serde_json::Value> = rows.iter().map(prompt_to_json).collect();
    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

/// `POST /api/prompts` — create one prompt. CSRF-protected.
/// `409` when the name is already taken.
pub async fn create_prompt_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<PromptBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let req = validate_body(&body)?;
    let store = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/prompts POST mounted without an auth backend".into(),
        ))?
        .store
        .clone();
    let created = store
        .for_user(user.id)
        .saved_prompts()
        .create(req)
        .await
        .map_err(AuthError::from)?;
    Ok((StatusCode::CREATED, Json(prompt_to_json(&created))).into_response())
}

/// Path payload for `PUT` / `DELETE /api/prompts/:name`.
#[derive(Debug, Deserialize)]
pub struct PromptNamePath {
    pub name: String,
}

/// `PUT /api/prompts/:name` — replace the prompt named `:name`
/// (including a rename). CSRF-protected. `404` when absent or
/// foreign-owned, `409` when the new name collides.
pub async fn update_prompt_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<PromptNamePath>,
    Json(body): Json<PromptBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let old_name = path.name.trim().to_string();
    if old_name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let req = validate_body(&body)?;
    let store = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/prompts/:name PUT mounted without an auth backend".into(),
        ))?
        .store
        .clone();
    let updated = store
        .for_user(user.id)
        .saved_prompts()
        .update(&old_name, req)
        .await
        .map_err(AuthError::from)?;
    match updated {
        Some(p) => Ok(Json(prompt_to_json(&p)).into_response()),
        None => Err(AuthError::NotFound),
    }
}

/// `DELETE /api/prompts/:name` — delete one prompt. CSRF-protected.
/// `204` on success, `404` when absent or foreign-owned.
pub async fn delete_prompt_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<PromptNamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = path.name.trim().to_string();
    if name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let store = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/prompts/:name DELETE mounted without an auth backend".into(),
        ))?
        .store
        .clone();
    let affected = store
        .for_user(user.id)
        .saved_prompts()
        .delete(&name)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Build the `/api/prompts/*` router. Mounted on the auth-protected
/// subtree by [`crate::http::build_router`].
pub fn build_prompts_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/prompts",
            get(list_prompts_handler).post(create_prompt_handler),
        )
        .route(
            "/api/prompts/:name",
            put(update_prompt_handler).delete(delete_prompt_handler),
        )
}

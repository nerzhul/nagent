//! HTTP surface of the blueprint subsystem:
//!
//! - `GET/POST /api/blueprints`, `GET/PUT/DELETE /api/blueprints/{name}`,
//!   `POST /api/blueprints/{name}/duplicate`
//! - `GET /api/blueprints/{name}/export` — portable JSON (name,
//!   description, graph, skills; no internal id or timestamps)
//! - `POST /api/blueprints/import` — create from exported JSON, same
//!   validation as create
//! - `GET /api/blueprints/meta/node-types` — editor palette descriptors
//! - `POST /api/blueprints/{name}/run` — SSE run stream
//! - `GET /api/blueprints/{name}/runs`, `GET/DELETE …/runs/{run_id}`
//! - `GET/POST /api/tasks`, `PUT/DELETE /api/tasks/{name}`,
//!   `GET /api/tasks/{name}/blueprint`, `POST /api/tasks/{name}/run` (SSE,
//!   runs the blueprint with the task's stored input params)
//! - `GET /api/tasks/runs?limit=N` — recent runs across all blueprints,
//!   joined with blueprint/task names for the tasks view's run list
//!
//! All routes sit on the auth-protected subtree (they inherit
//! `RequireAuth` + CSRF); every handler additionally re-checks CSRF on
//! the mutating calls, exactly like the old `/api/prompts*` handlers.
//! Graph validation failures map to `400 bad request` with the
//! validator's message.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension as AxumExtension, Json, Router};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use nagent_blueprints::{Graph, RunEvent, ValidationLimits};
use nagent_db::{NewBlueprint, NewBlueprintRun, NewTask};

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::blueprints::BlueprintsState;

const MAX_NAME_LEN: usize = 41;
const MAX_DESCRIPTION_BYTES: usize = 512;
const MAX_PARAMS_BYTES: usize = 64 * 1024;
const MAX_BLUEPRINT_SKILLS: usize = 32;

fn is_valid_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > MAX_NAME_LEN {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn blueprints_state(state: &Arc<AppState>) -> Result<&BlueprintsState, AuthError> {
    state.blueprints.as_ref().ok_or_else(|| {
        AuthError::Internal("blueprints subsystem disabled (BLUEPRINTS_ENABLED=false)".into())
    })
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/blueprints mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

/// Validate a graph JSON string against the runtime's descriptors +
/// the configured limits. Returns the parsed graph.
pub(crate) fn parse_and_validate_graph(
    bp: &BlueprintsState,
    graph_raw: &str,
) -> Result<Graph, AuthError> {
    let graph: Graph = serde_json::from_str(graph_raw)
        .map_err(|e| AuthError::BadRequest(format!("invalid graph json: {e}")))?;
    let descriptors = nagent_blueprints::descriptors_with(&*bp.runtime);
    nagent_blueprints::validate_graph(
        &graph,
        &descriptors,
        &ValidationLimits {
            max_nodes: bp.cfg.max_nodes,
            max_template_bytes: bp.cfg.max_template_bytes,
            max_text_bytes: bp.cfg.max_text_bytes,
        },
    )
    .map_err(|e| AuthError::BadRequest(format!("invalid graph: {e}")))?;
    Ok(graph)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintBody {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub graph: Value,
    /// Runbook attachments: the slugs
    /// of the caller's skills documenting how to drive this graph, in
    /// attachment order. Absent / empty = no runbook; every entry must
    /// be a valid skill slug that exists for the caller (400
    /// otherwise). Duplicates are dropped; at most
    /// [`MAX_BLUEPRINT_SKILLS`] entries.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
}

async fn validate_blueprint_body(
    bp: &BlueprintsState,
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    body: &BlueprintBody,
) -> Result<NewBlueprint, AuthError> {
    let name = body.name.trim();
    if !is_valid_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug: 1-41 chars, starting with a lowercase letter or digit, \
             then lowercase letters, digits, `-` or `_`"
                .into(),
        ));
    }
    if body.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`description` must be at most {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    let graph_raw = serde_json::to_string(&body.graph)
        .map_err(|e| AuthError::Internal(format!("graph encode: {e}")))?;
    if graph_raw.len() > bp.cfg.max_graph_bytes {
        return Err(AuthError::BadRequest(format!(
            "`graph` exceeds max_graph_bytes ({})",
            bp.cfg.max_graph_bytes
        )));
    }
    parse_and_validate_graph(bp, &graph_raw)?;
    // Runbook attachments: every referenced skill must belong to the
    // caller (a foreign or missing name is a 400, never a leak — the
    // skills surface is invisible across users). Deleting a skill
    // later leaves the reference dangling until the next save.
    let skills = match body.skills.as_deref() {
        None | Some([]) => None,
        Some(list) => {
            if list.len() > MAX_BLUEPRINT_SKILLS {
                return Err(AuthError::BadRequest(format!(
                    "`skills` must have at most {MAX_BLUEPRINT_SKILLS} entries"
                )));
            }
            // Normalize: trim each entry, drop duplicates, keep the
            // attachment order.
            let mut normalized: Vec<String> = Vec::with_capacity(list.len());
            for raw in list {
                let entry = raw.trim();
                if !nagent_db::skills::is_valid_skill_name(entry) {
                    return Err(AuthError::BadRequest(
                        "`skills` entries must be skill slugs: 1-41 chars, starting with a \
                         lowercase letter or digit, then lowercase letters, digits, `-` or `_`"
                            .into(),
                    ));
                }
                if !normalized.iter().any(|existing| existing == entry) {
                    normalized.push(entry.to_string());
                }
            }
            for entry in &normalized {
                let exists = store
                    .for_user(user_id)
                    .skills()
                    .get(entry)
                    .await
                    .map_err(AuthError::from)?
                    .is_some();
                if !exists {
                    return Err(AuthError::BadRequest(format!(
                        "`skill` `{entry}` not found — create the skill first, or send an \
                         empty `skills` list to detach the runbooks"
                    )));
                }
            }
            Some(
                serde_json::to_string(&normalized)
                    .map_err(|e| AuthError::Internal(format!("skills encode: {e}")))?,
            )
        }
    };
    Ok(NewBlueprint {
        name: name.to_string(),
        description: body.description.trim().to_string(),
        graph: graph_raw,
        skills,
    })
}

fn blueprint_to_json(b: &nagent_db::BlueprintRow) -> Value {
    let graph: Value = serde_json::from_str(&b.graph).unwrap_or(json!({}));
    json!({
        "id": b.id.to_string(),
        "name": b.name,
        "description": b.description,
        "graph": graph,
        "skills": b
            .skills
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok()),
        "position": b.position,
        "created_at": b.created_at.to_rfc3339(),
        "updated_at": b.updated_at.to_rfc3339(),
    })
}

pub async fn list_blueprints_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let rows = store
        .for_user(user.id)
        .blueprints()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows.iter().map(blueprint_to_json).collect();
    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

pub async fn create_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<BlueprintBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?;
    let store = auth_store(&state)?;
    let req = validate_blueprint_body(bp, &store, user.id, &body).await?;
    let created = store
        .for_user(user.id)
        .blueprints()
        .create(req)
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "blueprint_create_ok");
    Ok((StatusCode::CREATED, Json(blueprint_to_json(&created))).into_response())
}

#[derive(Debug, Deserialize)]
pub struct NamePath {
    pub name: String,
}

pub async fn get_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(blueprint_to_json(&row)).into_response())
}

pub async fn export_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let graph: Value = serde_json::from_str(&row.graph).unwrap_or(json!({}));
    let skills: Option<Value> = row
        .skills
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let body = json!({
        "name": row.name,
        "description": row.description,
        "graph": graph,
        "skills": skills,
    });
    record_audit(&store, user.id, "blueprint_export_ok");
    Ok(Json(body).into_response())
}

pub async fn import_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<BlueprintBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?;
    let store = auth_store(&state)?;
    let req = validate_blueprint_body(bp, &store, user.id, &body).await?;
    let created = store
        .for_user(user.id)
        .blueprints()
        .create(req)
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "blueprint_import_ok");
    Ok((StatusCode::CREATED, Json(blueprint_to_json(&created))).into_response())
}

pub async fn update_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    Json(body): Json<BlueprintBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?;
    let store = auth_store(&state)?;
    let req = validate_blueprint_body(bp, &store, user.id, &body).await?;
    let old = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?;
    let updated = store
        .for_user(user.id)
        .blueprints()
        .update(path.name.trim(), req)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    // When the new graph drops `input.*` nodes, strip their stored values
    // from every task pointing at this blueprint.
    if let Some(old_row) = old {
        let old_ids = raw_graph_input_node_ids(&old_row.graph);
        let new_ids = raw_graph_input_node_ids(&updated.graph);
        let removed: Vec<String> = old_ids
            .into_iter()
            .filter(|id| !new_ids.contains(id))
            .collect();
        if !removed.is_empty() {
            let tasks = store
                .for_user(user.id)
                .tasks()
                .list()
                .await
                .map_err(AuthError::from)?;
            let mut pruned = 0u64;
            for t in tasks.iter().filter(|t| t.blueprint_id == updated.id) {
                let (next, changed) = params_without_keys(&t.params, &removed);
                if changed {
                    store
                        .for_user(user.id)
                        .tasks()
                        .set_params(&t.name, &next)
                        .await
                        .map_err(AuthError::from)?;
                    pruned += 1;
                }
            }
            if pruned > 0 {
                record_audit(&store, user.id, "task_params_pruned");
            }
        }
    }
    record_audit(&store, user.id, "blueprint_update_ok");
    Ok(Json(blueprint_to_json(&updated)).into_response())
}

pub async fn delete_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let affected = store
        .for_user(user.id)
        .blueprints()
        .delete(path.name.trim())
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "blueprint_delete_ok");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

#[derive(Debug, Deserialize)]
pub struct DuplicateBody {
    pub name: String,
}

pub async fn duplicate_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    Json(body): Json<DuplicateBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let src = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let name = body.name.trim();
    if !is_valid_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug (see create)".into(),
        ));
    }
    let created = store
        .for_user(user.id)
        .blueprints()
        .create(NewBlueprint {
            name: name.to_string(),
            description: src.description.clone(),
            graph: src.graph.clone(),
            skills: src.skills.clone(),
        })
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "blueprint_duplicate_ok");
    Ok((StatusCode::CREATED, Json(blueprint_to_json(&created))).into_response())
}

pub async fn node_types_handler(State(state): State<Arc<AppState>>) -> Result<Response, AuthError> {
    let bp = blueprints_state(&state)?;
    let descriptors = nagent_blueprints::descriptors_with(&*bp.runtime);
    let data: Vec<Value> = descriptors
        .values()
        .map(|d| {
            // Typed ports: `input_port_types` is
            // the name → type map the editor renders one pin per
            // declared port from; `output_ports` lists the typed
            // output pins (the implicit `out` text channel is not
            // repeated here). Empty for pre-typed-ports descriptors.
            let input_port_types: serde_json::Map<String, Value> = d
                .input_port_types
                .iter()
                .map(|(name, ty)| (name.clone(), Value::String(ty.as_str().to_string())))
                .collect();
            json!({
                "type": d.type_id,
                "category": d.category,
                "input_ports": d.input_ports,
                "input_port_types": input_port_types,
                "output_ports": d.output_ports,
                "has_output": d.has_output,
                "hint": d.hint,
                "schema": d.schema,
            })
        })
        .collect();
    Ok(Json(json!({ "data": data })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RunBody {
    #[serde(default)]
    pub inputs: HashMap<String, String>,
    /// Explicit sandbox for a bare run launched from the Blueprints
    /// tab (no chat-session header). Ignored when the session header
    /// already carries a sandbox; always ownership-checked.
    #[serde(default)]
    pub sandbox_id: Option<uuid::Uuid>,
    /// when true, return `202` + a
    /// JSON run handle instead of the SSE stream, and take a
    /// background (not interactive) run slot.
    #[serde(default)]
    pub async_mode: bool,
}

/// `?async=1` query alias for callers that cannot set a body field
#[derive(Debug, Deserialize)]
pub struct AsyncQuery {
    #[serde(rename = "async")]
    pub async_mode: Option<String>,
}

impl AsyncQuery {
    fn wants_async(&self) -> bool {
        matches!(self.async_mode.as_deref(), Some("1") | Some("true"))
    }
}

/// One `RunEvent` as `(sse event name, JSON payload)` — shared by the
/// SSE mapper and the persisted event log, so
/// both surfaces always agree on the wire shape.
fn run_event_parts(event: &RunEvent) -> (&'static str, Value) {
    match event {
        RunEvent::RunStarted { run_id } => ("run_started", json!({ "run_id": run_id.to_string() })),
        RunEvent::NodeAwaitingApproval {
            node_id,
            agent,
            preview,
        } => (
            "node_awaiting_approval",
            json!({ "node_id": node_id, "agent": agent, "preview": preview }),
        ),
        RunEvent::NodeStarted { node_id, node_type } => (
            "node_started",
            json!({ "node_id": node_id, "node_type": node_type }),
        ),
        RunEvent::NodeOutput { node_id, output } => (
            "node_output",
            json!({ "node_id": node_id, "text": output.text, "meta": output.meta }),
        ),
        RunEvent::NodeSkipped { node_id, reason } => (
            "node_skipped",
            json!({ "node_id": node_id, "reason": reason }),
        ),
        RunEvent::NodeError { node_id, error } => {
            ("node_error", json!({ "node_id": node_id, "error": error }))
        }
        RunEvent::RunFinished { result } => (
            "run_finished",
            json!({
                "outputs": result.outputs.iter().map(|(k, v)| (k.clone(), json!({ "text": v.text, "meta": v.meta }))).collect::<serde_json::Map<String, Value>>(),
                "warnings": result.warnings,
            }),
        ),
        RunEvent::RunFailed { error } => ("run_failed", json!({ "error": error })),
    }
}

fn run_event_to_sse(event: &RunEvent) -> String {
    let (event_name, data) = run_event_parts(event);
    format!("event: {event_name}\ndata: {data}\n\n")
}

/// Persisted form of one event: the event name
/// merged into the payload object, stored as one JSON document.
fn run_event_json(event: &RunEvent) -> Value {
    let (name, data) = run_event_parts(event);
    let mut obj = match data {
        Value::Object(m) => m,
        other => {
            let mut m = serde_json::Map::new();
            m.insert("data".into(), other);
            m
        }
    };
    obj.insert("event".into(), Value::String(name.to_string()));
    Value::Object(obj)
}

pub async fn run_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    axum::extract::Query(query): axum::extract::Query<AsyncQuery>,
    Json(body): Json<RunBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?.clone();
    let store = auth_store(&state)?;
    let row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let graph = parse_and_validate_graph(&bp, &row.graph)?;
    // A bare blueprint run (no task) gets its sandbox from the
    // chat-session header when launched from Discussion, else from
    // the explicit `body.sandbox_id` (Blueprints tab run form). Both
    // paths are ownership-checked and fail closed.
    let chat_session_id = crate::llm::client::parse_chat_session_header(&headers);
    let session_sandbox = match chat_session_id {
        Some(sid) => match bp.sandboxes.as_ref() {
            Some(sb) => match store
                .for_user(user.id)
                .chat_sessions()
                .get_sandbox(&sid.to_string())
                .await
            {
                Ok(Some(sandbox_id)) => {
                    crate::sandboxes::resolve_sandbox(sb, &store, user.id, sandbox_id)
                        .await
                        .map_err(|e| {
                            AuthError::BadRequest(format!(
                                "cannot resolve the session dev sandbox: {e}"
                            ))
                        })?
                }
                _ => None,
            },
            None => None,
        },
        None => None,
    };
    let sandbox = match session_sandbox {
        Some(s) => Some(s),
        None => match body.sandbox_id {
            Some(sid) => {
                let sb = bp.sandboxes.as_ref().ok_or_else(|| {
                    AuthError::BadRequest(
                        "a dev sandbox was requested but [sandboxes] is disabled on this server"
                            .into(),
                    )
                })?;
                let owned = store
                    .for_user(user.id)
                    .sandboxes()
                    .get(sid)
                    .await
                    .map_err(AuthError::from)?;
                if owned.is_none() {
                    return Err(AuthError::BadRequest("unknown sandbox".into()));
                }
                crate::sandboxes::resolve_sandbox(sb, &store, user.id, sid)
                    .await
                    .map_err(|e| {
                        AuthError::BadRequest(format!(
                            "cannot resolve the requested dev sandbox: {e}"
                        ))
                    })?
            }
            None => None,
        },
    };
    spawn_run(
        &store,
        &user,
        &bp,
        &row,
        graph,
        body.inputs,
        sandbox,
        None,
        body.async_mode || query.wants_async(),
    )
    .await
}

/// Handle of a started run: the persisted row id plus the event
/// channel. SSE callers drain `events`; headless callers (scheduler,
/// webhooks) drop it — the run row still records the outcome.
pub(crate) struct RunHandle {
    pub run_id: uuid::Uuid,
    pub events: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

/// Remove the on-disk worktree of a deleted/pruned run row (plan
/// 1797854580000 phase 3 lifecycle). Best effort and logged only —
/// it never fails the calling route. Local-only git, confinement
/// re-checked under the canonical sandbox root.
async fn cleanup_run_worktree(
    store: &nagent_db::Db,
    sandboxes: Option<&crate::sandboxes::SandboxesState>,
    user_id: uuid::Uuid,
    run: &nagent_db::BlueprintRunRow,
) {
    let (Some(sb), Some(_wt_rel), Some(sandbox_id)) =
        (sandboxes, run.worktree.as_deref(), run.sandbox_id)
    else {
        return;
    };
    let Ok(Some(resolved)) =
        crate::sandboxes::resolve_sandbox(sb, store, user_id, sandbox_id).await
    else {
        return;
    };
    let root = resolved.root;
    let Ok(git_canon) =
        tokio::fs::canonicalize(root.join(crate::sandboxes::clone::GIT_DIR_NAME)).await
    else {
        return;
    };
    if !git_canon.starts_with(&root) {
        return;
    }
    if let Err(e) = crate::sandboxes::worktree::remove_run_worktree(&root, &git_canon, run.id).await
    {
        tracing::warn!(run_id = %run.id, error = %e, "worktree cleanup failed");
    }
}

/// Shared run machinery: cap the input overrides, persist the run row,
/// spawn the engine task, then finish + prune + audit. Used by the SSE
/// handlers (`source = "manual"`) and by the headless scheduler /
/// webhook path (`source = "schedule"` / `"webhook"`) alike — `permit`
/// is acquired by the caller from the right semaphore (interactive
/// `run_slots` vs background slots).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_run(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    bp: &BlueprintsState,
    row: &nagent_db::BlueprintRow,
    graph: Graph,
    mut inputs: HashMap<String, String>,
    source: &str,
    schedule_id: Option<uuid::Uuid>,
    // The triggering `webhook_events` row
    // when `source = "webhook"`; `None` for every other source.
    webhook_event_id: Option<uuid::Uuid>,
    // The task that launched this run (P0-1 / HL2), when any: its id
    // and `require_green_ci` gate the scoped-grant auto-approvals of
    // the run. `None` = a manual or non-task run.
    task: Option<&nagent_db::TaskRow>,
    permit: tokio::sync::OwnedSemaphorePermit,
    sandbox: Option<crate::sandboxes::ResolvedSandbox>,
) -> Result<RunHandle, AuthError> {
    for (node_id, text) in inputs.iter_mut() {
        if text.len() > bp.cfg.max_text_bytes {
            return Err(AuthError::BadRequest(format!(
                "input override for node `{node_id}` exceeds max_text_bytes"
            )));
        }
    }
    let inputs_json = serde_json::to_string(&inputs)
        .map_err(|e| AuthError::Internal(format!("inputs encode: {e}")))?;

    let run = store
        .for_user(user_id)
        .blueprints()
        .start_run(NewBlueprintRun {
            blueprint_id: row.id,
            inputs: inputs_json,
            source: source.to_string(),
            schedule_id,
            webhook_event_id,
            sandbox_id: sandbox.as_ref().map(|s| s.id),
        })
        .await
        .map_err(AuthError::from)?;
    let run_id = run.id;
    tracing::info!(run_id = %run_id, blueprint = %row.name, source = %source, "blueprint run started");
    crate::observability::METRICS.note_run_started();

    // when the run's
    // sandbox holds git clones, execute in a per-run worktree under
    // `<sandbox_root>/runs/<run_id>` instead of the shared clone
    // working tree. Local-only git, no credential; on failure the
    // run falls back to the sandbox root and stays `isolated: false`.
    // Repo selection: the only clone when there is exactly one, else
    // an input override whose value names a clone dest.
    let mut run_worktree: Option<std::path::PathBuf> = None;
    if let Some(sandbox) = sandbox.as_ref() {
        let git_dir = sandbox.root.join(crate::sandboxes::clone::GIT_DIR_NAME);
        if let Ok(git_canon) = tokio::fs::canonicalize(&git_dir).await
            && git_canon.starts_with(&sandbox.root)
        {
            let repos = crate::sandboxes::clone::list_repos(&git_canon).await;
            let dest = if repos.len() == 1 {
                Some(repos[0].dest.clone())
            } else {
                repos
                    .iter()
                    .find(|r| inputs.values().any(|v| v.trim() == r.dest))
                    .map(|r| r.dest.clone())
            };
            if let Some(dest) = dest
                && let Ok(repo_dir) = crate::sandboxes::diff::resolve_repo_dir(&git_canon, &dest)
                && let Ok(wt) = crate::sandboxes::worktree::create_run_worktree(
                    &repo_dir,
                    &sandbox.root,
                    run_id,
                    None,
                )
                .await
            {
                let rel = crate::sandboxes::worktree::worktree_rel(run_id);
                match store
                    .for_user(user_id)
                    .blueprints()
                    .set_worktree(run_id, &rel)
                    .await
                {
                    Ok(_) => run_worktree = Some(wt),
                    Err(e) => {
                        tracing::warn!(run_id = %run_id, error = %e, "cannot persist worktree path; removing the worktree");
                        let _ =
                            crate::sandboxes::worktree::remove_worktree_at(&repo_dir, &wt).await;
                    }
                }
            }
        }
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    // the same events are persisted to
    // `run_events` (dual-write) so headless callers can poll them; the
    // SSE channel stays the live path and persistence failure never
    // fails the run.
    let (persist_tx, persist_rx) = tokio::sync::mpsc::channel::<RunEvent>(64);
    let store2 = store.clone();
    let runtime = bp.runtime.clone();
    let engine = bp.engine.clone();
    let cfg = bp.cfg.clone();
    let sandboxes_state = bp.sandboxes.clone();
    // L2 daily brief: clone the push hub before
    // the spawn so the `async move` block does not capture the borrowed
    // `bp` reference (which would escape the function).
    let hub = bp.hub.clone();
    let blueprint_id = row.id;
    let blueprint_name = row.name.clone();
    // X13: outbound webhook dispatcher (None when the subsystem is
    // off) — cloned into the spawn so the run-finished hook below can
    // fan the event out without blocking the run lifecycle.
    let outbound_webhooks = bp.outbound_webhooks.clone();
    let source_owned = source.to_string();
    // The launching task's run context, copied out of the
    // borrow (Copy types) so the spawn below takes them as 'static.
    let task_id = task.map(|t| t.id);
    let task_require_green_ci = task.map(|t| t.require_green_ci).unwrap_or(false);

    tokio::spawn(async move {
        let persist_store = store2.clone();
        let persist_cfg = cfg.clone();
        tokio::spawn(async move {
            let mut persist_rx = persist_rx;
            let mut seq: i64 = 0;
            while let Some(ev) = persist_rx.recv().await {
                if seq >= persist_cfg.max_events_per_run {
                    break;
                }
                seq += 1;
                let body = run_event_json(&ev).to_string();
                if let Err(e) = persist_store
                    .for_user(user_id)
                    .run_events()
                    .append(nagent_db::NewRunEvent {
                        run_id,
                        seq,
                        event: body,
                    })
                    .await
                {
                    tracing::warn!(run_id = %run_id, seq, error = %e, "run event persist failed");
                }
            }
        });

        let _permit = permit;
        let deadline = std::time::Instant::now() + Duration::from_secs(cfg.max_run_seconds);
        let ctx = nagent_blueprints::RunCtx {
            user_id,
            run_id,
            deadline,
            max_node_output_bytes: cfg.max_node_output_bytes,
            // the run's attached sandbox (if any)
            // rides on the RunCtx; the runtime turns it into the
            // per-run UserContext's sandbox confinement. Plan
            // 1797854580000 phase 3: when a per-run worktree was
            // created, the run is confined to it instead.
            sandbox_root: run_worktree
                .clone()
                .or_else(|| sandbox.as_ref().map(|s| s.root.clone())),
            sandbox_write: sandbox.as_ref().map(|s| s.write).unwrap_or(true),
            sandbox_exec: sandbox.as_ref().map(|s| s.exec_).unwrap_or(true),
            // The launching task gates the scoped-grant
            // auto-approvals of this run (and `require_green_ci`
            // withholds them — fail closed to the human).
            task_id,
            task_require_green_ci,
        };
        let tx = tx;
        let emit = |event: RunEvent| {
            let frame = run_event_to_sse(&event);
            let _ = tx.try_send(Ok(Bytes::from(frame)));
            let _ = persist_tx.try_send(event);
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(cfg.max_run_seconds),
            engine.run(&graph, &inputs, &ctx, &*runtime, &mut |e| emit(e)),
        )
        .await;
        let (status, mut result_json, error) = match outcome {
            Ok(Ok(result)) => {
                let outputs: serde_json::Map<String, Value> = result
                    .outputs
                    .iter()
                    .map(|(k, v)| (k.clone(), json!({ "text": v.text, "meta": v.meta })))
                    .collect();
                let mut payload =
                    json!({ "outputs": Value::Object(outputs), "warnings": result.warnings });
                let raw = payload.to_string();
                let capped = if raw.len() > cfg.max_run_result_bytes {
                    payload["truncated"] = json!(true);
                    payload.to_string()
                } else {
                    raw
                };
                ("ok", Some(capped), None)
            }
            Ok(Err(e)) => ("failed", None, Some(e.to_string())),
            Err(_) => ("failed", None, Some("run deadline exceeded".to_string())),
        };
        // HL7: automatic self-review before the run row is finalized.
        // Only runs when enabled AND the run executed in a per-run
        // worktree (the diff lives there). Findings are appended to
        // the result JSON so they persist with the run and reach the
        // chat report; the review never blocks or fails the run —
        // the run stays human-approved either way.
        if status == "ok"
            && cfg.self_review_enabled
            && let Some(wt) = run_worktree.as_ref()
        {
            let verify_command = sandboxes_state
                .as_ref()
                .and_then(|s| s.cfg.verify_command.clone());
            let review = super::self_review::run_self_review(wt, verify_command.as_deref()).await;
            if review.passed {
                tracing::info!(run_id = %run_id, "blueprint self-review passed");
            } else {
                tracing::warn!(
                    run_id = %run_id,
                    "blueprint self-review completed with findings"
                );
                if let Some(result) = result_json.as_mut()
                    && let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(result)
                {
                    parsed["self_review"] = json!({
                        "passed": review.passed,
                        "findings": review.findings,
                    });
                    let raw = parsed.to_string();
                    *result = if raw.len() > cfg.max_run_result_bytes {
                        parsed["truncated"] = json!(true);
                        parsed.to_string()
                    } else {
                        raw
                    };
                }
            }
        }
        let _ = store2
            .for_user(user_id)
            .blueprints()
            .finish_run(run_id, status, result_json.as_deref(), error.as_deref())
            .await;
        if status == "ok" {
            crate::observability::METRICS.note_run_succeeded();
            tracing::info!(run_id = %run_id, "blueprint run finished ok");
        } else {
            crate::observability::METRICS.note_run_failed();
            tracing::warn!(run_id = %run_id, error = %error.as_deref().unwrap_or("unknown"), "blueprint run failed");
        }
        // X13: dispatch the outbound webhook event (fire-and-forget).
        // The payload is deliberately minimal: run id, blueprint name,
        // status, source. No diffs, no logs, no credentials (AGENTS.md
        // §6) — the dispatcher audits the outcome, never the content.
        if let Some(dispatcher) = outbound_webhooks.as_ref() {
            let event = crate::webhooks::outbound::OutboundEvent {
                event: "run.finished".to_string(),
                timestamp: chrono::Utc::now().to_rfc3339(),
                user_id: user_id.to_string(),
                data: json!({
                    "run_id": run_id.to_string(),
                    "blueprint": blueprint_name,
                    "status": status,
                    "source": source_owned.as_str(),
                }),
            };
            dispatcher.dispatch(user_id, event);
        }
        // persist the run outcome as
        // artifacts (`result.json` / `error.txt`), capped; a failure
        // here is logged only — the run row already carries it.
        {
            let cap = cfg.max_artifact_bytes;
            let artifacts: Vec<(String, String, String, Option<String>)> = vec![
                (
                    "result.json".to_string(),
                    "result".to_string(),
                    "application/json".to_string(),
                    result_json.clone(),
                ),
                (
                    "error.txt".to_string(),
                    "error".to_string(),
                    "text/plain; charset=utf-8".to_string(),
                    error.clone(),
                ),
            ];
            for (name, kind, content_type, body) in artifacts {
                if let Some(body) = body {
                    let capped = if body.len() > cap {
                        let mut cut = cap;
                        while !body.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        format!("{}… (truncated)", &body[..cut])
                    } else {
                        body
                    };
                    if let Err(e) = store2
                        .for_user(user_id)
                        .run_events()
                        .put_artifact(nagent_db::NewRunArtifact {
                            run_id,
                            name,
                            kind,
                            content_type,
                            body: capped,
                        })
                        .await
                    {
                        tracing::warn!(run_id = %run_id, error = %e, "run artifact persist failed");
                    }
                }
            }
        }
        // prune keeps the run rows' cap
        // as before, and each pruned run's worktree is removed from
        // disk (best effort, logged only).
        let doomed = store2
            .for_user(user_id)
            .blueprints()
            .list_runs_to_prune(blueprint_id, cfg.max_runs_per_blueprint)
            .await
            .unwrap_or_default();
        let _ = store2
            .for_user(user_id)
            .blueprints()
            .prune_runs(blueprint_id, cfg.max_runs_per_blueprint)
            .await;
        for row in doomed {
            cleanup_run_worktree(&store2, sandboxes_state.as_ref(), user_id, &row).await;
        }
        // Audit kind is derived from the trigger so the Runs view can
        // tell manual runs from headless ones; manual keeps the
        // historical `blueprint_run_*` names.
        let suffix = if status == "ok" { "ok" } else { "failed" };
        let kind = match source_owned.as_str() {
            "schedule" => format!("schedule_run_{suffix}"),
            "webhook" => format!("webhook_run_{suffix}"),
            _ => format!("blueprint_run_{suffix}"),
        };
        record_audit(&store2, user_id, &kind);
        // `report = "chat_session"` on the schedule: deliver the
        // finished run's report into the user's active chat session.
        if source_owned == "schedule"
            && let Some(sid) = schedule_id
        {
            deliver_chat_report(ChatReport {
                store: &store2,
                user_id,
                schedule_id: sid,
                run_id,
                graph: &graph,
                status,
                result_json: result_json.as_deref(),
                error: error.as_deref(),
                hub,
            })
            .await;
        }
        let _ = tx.try_send(Ok(Bytes::from("data: [DONE]\n\n")));
    });

    Ok(RunHandle {
        run_id: run.id,
        events: rx,
    })
}

/// Cap on the chat message body posted by [`deliver_chat_report`].
/// The run result is already capped by `max_run_result_bytes`; this is
/// a second, smaller cap so a digest stays readable in the chat UI.
pub(crate) const MAX_REPORT_CHAT_BYTES: usize = 16 * 1024;

/// Build the chat message body for a finished scheduled run: a header
/// naming the task + run, then the `output.*` node texts (or the error
/// on failure), truncated on a char boundary.
/// The digest text of a run: the `output.*` nodes' texts in graph
/// order, joined the way the run view joins them. Shared by
/// [`report_body`] (chat delivery) and the schedules digests endpoint
/// so the two surfaces cannot drift. Uncapped — callers cap.
pub(crate) fn run_digest_text(
    graph: &Graph,
    status: &str,
    result_json: Option<&str>,
    error: Option<&str>,
) -> String {
    let mut body = String::new();
    if status == "ok" {
        if let Some(raw) = result_json
            && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && let Some(outputs) = parsed.get("outputs").and_then(|o| o.as_object())
        {
            let parts: Vec<&str> = graph
                .nodes
                .iter()
                .filter(|n| n.type_.starts_with("output."))
                .filter_map(|n| {
                    outputs
                        .get(&n.id)
                        .and_then(|v| v.get("text"))
                        .and_then(|t| t.as_str())
                })
                .collect();
            if !parts.is_empty() {
                body = parts.join("\n\n---\n\n").to_string();
            }
        }
        if body.is_empty() {
            body = "(run finished with no output)".to_string();
        }
    } else {
        // Run errors are agent/LLM messages already redacted upstream
        // (AGENTS.md §6); callers cap.
        body = format!("run failed: {}", error.unwrap_or("unknown error"));
    }
    body
}

fn report_body(
    graph: &Graph,
    status: &str,
    result_json: Option<&str>,
    error: Option<&str>,
    task_name: &str,
    run_id: uuid::Uuid,
) -> String {
    let body = run_digest_text(graph, status, result_json, error);
    let mut out = format!("**Scheduled run `{task_name}`** (run `{run_id}`)\n\n{body}");
    if out.len() > MAX_REPORT_CHAT_BYTES {
        let mut cut = MAX_REPORT_CHAT_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n\n… (truncated)");
    }
    out
}

/// Everything [`deliver_chat_report`] needs about a finished run
/// (bundled so the call site stays under clippy's argument cap).
struct ChatReport<'a> {
    store: &'a nagent_db::Db,
    user_id: uuid::Uuid,
    schedule_id: uuid::Uuid,
    run_id: uuid::Uuid,
    graph: &'a Graph,
    status: &'a str,
    result_json: Option<&'a str>,
    error: Option<&'a str>,
    /// L2 daily brief: the shared server→browser
    /// push hub, broadcast to after the report is posted.
    hub: Option<Arc<crate::reminders::hub::EventHub>>,
}

/// `report = "chat_session"` delivery: post a finished scheduled run's report as an assistant message
/// into the user's most recently active chat session — the one the
/// browser bound on boot, so the digest is visible in Discussion.
/// Best-effort: a failure here never changes the run's recorded
/// status, it is only logged (+ audited when it succeeds).
async fn deliver_chat_report(rep: ChatReport<'_>) {
    let Ok(Some(sched)) = rep.store.admin().schedules.get_by_id(rep.schedule_id).await else {
        return;
    };
    if sched.report != "chat_session" {
        return;
    }
    let scoped = rep.store.for_user(rep.user_id);
    let task_name = scoped
        .tasks()
        .get_by_id(sched.task_id)
        .await
        .ok()
        .flatten()
        .map(|t| t.name)
        .unwrap_or_else(|| "task".to_string());
    let Some(session_id) = scoped.chat_sessions().latest().await.ok().flatten() else {
        tracing::warn!(
            run_id = %rep.run_id,
            "schedule report: user has no chat session bound, skipping chat_session report"
        );
        return;
    };
    let body = report_body(
        rep.graph,
        rep.status,
        rep.result_json,
        rep.error,
        &task_name,
        rep.run_id,
    );
    let msg = nagent_db::chat_messages::NewMessage {
        id: uuid::Uuid::new_v4(),
        role: "assistant".to_string(),
        content: body.clone(),
        model: Some(format!("blueprint:{task_name}")),
        reasoning: None,
        tool_calls: None,
    };
    match scoped.chat_messages().append(session_id, msg).await {
        Ok(_) => {
            record_audit(rep.store, rep.user_id, "schedule_report_posted");
            // N7: persist the notification for the bell center before
            // the broadcast below moves `body` into the event.
            let _ = scoped
                .notifications()
                .insert(nagent_db::types::NewNotification {
                    kind: "schedule_report".to_string(),
                    title: format!("Scheduled run: {task_name}"),
                    body: body.chars().take(300).collect(),
                    source_id: Some(rep.run_id.to_string()),
                })
                .await;
            // L2 daily brief:
            // push the report to connected browsers. The chat message
            // appended above is the durable copy (visible on the next
            // history fetch even if no tab is open); this broadcast is
            // the ephemeral browser notification + view-only bubble.
            if let Some(hub) = &rep.hub {
                hub.broadcast(
                    rep.user_id,
                    &crate::reminders::hub::ServerEvent::ScheduleReport {
                        run_id: rep.run_id,
                        task: task_name.clone(),
                        session_id,
                        body,
                    },
                );
            }
        }
        Err(e) => {
            tracing::warn!(run_id = %rep.run_id, error = %e, "schedule report: chat append failed")
        }
    }
}

/// SSE wrapper over [`execute_run`]: acquires an interactive run slot
/// and streams the events back to the browser. With `async_mode`
/// the caller gets a `202` + JSON run
/// handle instead, on a background slot, and polls
/// `GET /api/runs/{id}/events`.
#[allow(clippy::too_many_arguments)]
async fn spawn_run(
    store: &nagent_db::Db,
    user: &AuthUser,
    bp: &BlueprintsState,
    row: &nagent_db::BlueprintRow,
    graph: Graph,
    inputs: HashMap<String, String>,
    sandbox: Option<crate::sandboxes::ResolvedSandbox>,
    // The task that launched the run (P0-1 / HL2); `None` for a bare
    // blueprint run.
    task: Option<&nagent_db::TaskRow>,
    async_mode: bool,
) -> Result<Response, AuthError> {
    let slots = if async_mode {
        &bp.bg_run_slots
    } else {
        &bp.run_slots
    };
    let permit = match slots.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return Err(AuthError::RateLimited {
                retry_after_secs: 5,
            });
        }
    };
    let handle = execute_run(
        store, user.id, bp, row, graph, inputs, "manual", None, None, task, permit, sandbox,
    )
    .await?;
    if async_mode {
        let run_id = handle.run_id;
        drop(handle.events);
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "run_id": run_id.to_string(),
                "status": "running",
                "events_url": format!("/api/runs/{run_id}/events"),
            })),
        )
            .into_response());
    }
    let mut rx = handle.events;
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .header(axum::http::header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .map_err(|e| AuthError::Internal(format!("sse response: {e}")))
}

/// `checks` summary of a finished run: exit code of every `tool.local_exec` node output, parsed
/// from the persisted (already capped) run result. Capped at 20.
fn run_checks(r: &nagent_db::BlueprintRunRow) -> Value {
    const MAX_CHECKS: usize = 20;
    let mut out = Vec::new();
    if let Some(raw) = &r.result
        && let Ok(v) = serde_json::from_str::<Value>(raw)
        && let Some(outputs) = v.get("outputs").and_then(|o| o.as_object())
    {
        for (node_id, out_v) in outputs.iter() {
            if out.len() >= MAX_CHECKS {
                break;
            }
            let is_exec = out_v
                .get("meta")
                .and_then(|m| m.get("agent"))
                .and_then(|a| a.as_str())
                == Some("local_exec");
            if !is_exec {
                continue;
            }
            if let Some(text) = out_v.get("text").and_then(|t| t.as_str())
                && let Ok(env) = serde_json::from_str::<Value>(text)
                && let Some(code) = env.get("exit_code").and_then(|c| c.as_i64())
            {
                out.push(json!({ "node": node_id, "exit_code": code, "ok": code == 0 }));
            }
        }
    }
    Value::Array(out)
}

fn run_to_json(r: &nagent_db::BlueprintRunRow) -> Value {
    json!({
        "id": r.id.to_string(),
        "blueprint_id": r.blueprint_id.to_string(),
        "status": r.status,
        "inputs": serde_json::from_str::<Value>(&r.inputs).unwrap_or(json!({})),
        "result": r.result.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
        "error": r.error,
        "source": r.source,
        "schedule_id": r.schedule_id.map(|u| u.to_string()),
        "webhook_event_id": r.webhook_event_id.map(|u| u.to_string()),
        "sandbox_id": r.sandbox_id.map(|u| u.to_string()),
        // per-run worktree (relative to
        // the sandbox root) and the isolation flag.
        "worktree": r.worktree,
        "isolated": r.worktree.is_some(),
        // local-check summary.
        "checks": run_checks(r),
        "started_at": r.started_at.to_rfc3339(),
        "finished_at": r.finished_at.map(|t| t.to_rfc3339()),
    })
}

fn recent_run_to_json(r: &nagent_db::RecentRunRow) -> Value {
    json!({
        "id": r.id.to_string(),
        "blueprint_id": r.blueprint_id.to_string(),
        "blueprint": r.blueprint,
        "task": r.task,
        "source": r.source,
        "status": r.status,
        "error": r.error,
        "started_at": r.started_at.to_rfc3339(),
        "finished_at": r.finished_at.map(|t| t.to_rfc3339()),
    })
}

#[derive(Debug, Deserialize)]
pub struct RunPath {
    pub name: String,
    pub run_id: String,
}

#[derive(Debug, Deserialize)]
pub struct RecentRunsQuery {
    limit: Option<i64>,
}

pub async fn list_runs_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let bp_row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let runs = store
        .for_user(user.id)
        .blueprints()
        .list_runs(bp_row.id, 50)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = runs.iter().map(run_to_json).collect();
    Ok(Json(json!({ "data": data, "count": runs.len() })).into_response())
}

pub async fn list_recent_runs_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(query): Query<RecentRunsQuery>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let runs = store
        .for_user(user.id)
        .blueprints()
        .list_recent_runs(limit)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = runs.iter().map(recent_run_to_json).collect();
    Ok(Json(json!({ "data": data, "count": runs.len() })).into_response())
}

pub async fn get_run_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunPath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let bp_row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let run_id = uuid::Uuid::parse_str(&path.run_id)
        .map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    let run = store
        .for_user(user.id)
        .blueprints()
        .get_run(bp_row.id, run_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let mut body = run_to_json(&run);
    // The run drawer only offers "Check CI" when the run can actually
    // be queried: finished, sandbox-attached, sandboxes subsystem
    // mounted. Deeper resolvability (git dir, repos, GitHub
    // connection) still surfaces as endpoint errors on click.
    body["ci_available"] =
        json!(run.finished_at.is_some() && run.sandbox_id.is_some() && state.sandboxes.is_some());
    Ok(Json(body).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RunDiffQuery {
    /// Repo `dest` under the sandbox's `git/` dir. Optional when the
    /// sandbox has exactly one repo; required (else 400 with the list)
    /// when it has several.
    pub repo: Option<String>,
    pub base: Option<String>,
    pub format: Option<String>,
}

/// `GET /api/blueprints/{name}/runs/{run_id}/diff?repo=<dest>&base=<ref>&format=json|patch`
/// — read-only diff of the repo the run worked in. The run's sandbox comes from
/// `blueprint_runs.sandbox_id`; cross-user → 404.
pub async fn run_diff_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunPath>,
    axum::extract::Query(q): axum::extract::Query<RunDiffQuery>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let bp_row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let run_id = uuid::Uuid::parse_str(&path.run_id)
        .map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    let run = store
        .for_user(user.id)
        .blueprints()
        .get_run(bp_row.id, run_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let Some(sandbox_id) = run.sandbox_id else {
        return Err(AuthError::BadRequest("run has no sandbox attached".into()));
    };
    let Some(sb) = state.sandboxes.as_ref() else {
        return Err(AuthError::NotFound);
    };
    let Some(resolved) = crate::sandboxes::resolve_sandbox(sb, &store, user.id, sandbox_id)
        .await
        .map_err(|e| AuthError::Internal(e.to_string()))?
    else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(crate::sandboxes::clone::GIT_DIR_NAME))
        .await
        .map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    let repos = crate::sandboxes::clone::list_repos(&git_canon).await;
    let dest = match q.repo {
        Some(d) => d,
        None if repos.len() == 1 => repos[0].dest.clone(),
        None => {
            let names: Vec<&str> = repos.iter().map(|r| r.dest.as_str()).collect();
            return Err(AuthError::BadRequest(format!(
                "sandbox has {} repos; pass ?repo=<dest> (one of: {})",
                repos.len(),
                names.join(", ")
            )));
        }
    };
    // when the run has a worktree, the
    // diff is computed inside it (committed + uncommitted run
    // changes vs the branch point). Default base = merge-base of the
    // worktree HEAD and the clone's HEAD. When the worktree is gone
    // (cleared), fall back to the sandbox working tree as before.
    let mut wt_canon = None;
    if let Some(wt_rel) = &run.worktree {
        wt_canon = tokio::fs::canonicalize(root.join(wt_rel)).await.ok();
    }
    if let Some(wt_canon) = wt_canon
        && wt_canon.starts_with(&root)
    {
        let base: Option<String> = match q.base.as_deref() {
            Some(b) => Some(b.to_string()),
            None => {
                let mut mb = None;
                if let Ok(repo_dir) = crate::sandboxes::diff::resolve_repo_dir(&git_canon, &dest)
                    && let Ok(main_head) =
                        crate::sandboxes::worktree::git_wt(&repo_dir, &["rev-parse", "HEAD"]).await
                    && let Ok(m) = crate::sandboxes::worktree::git_wt(
                        &wt_canon,
                        &["merge-base", "HEAD", main_head.trim()],
                    )
                    .await
                {
                    mb = Some(m.trim().to_string());
                }
                mb
            }
        };
        let outcome = crate::sandboxes::diff::diff_for_dir(
            &wt_canon,
            &dest,
            base.as_deref(),
            None,
            q.format.as_deref(),
        )
        .await
        .map_err(AuthError::BadRequest)?;
        return crate::sandboxes::routes::diff_outcome_response(outcome);
    }
    let outcome = crate::sandboxes::diff::diff_for_repo(
        &git_canon,
        &dest,
        q.base.as_deref(),
        q.format.as_deref(),
    )
    .await
    .map_err(AuthError::BadRequest)?;
    crate::sandboxes::routes::diff_outcome_response(outcome)
}

#[derive(Debug, Deserialize)]
pub struct RunCiQuery {
    /// Repo `dest` under the sandbox's `git/` dir (same rule as the
    /// diff endpoint: optional with exactly one repo).
    pub repo: Option<String>,
    /// Head sha to query; default = the run worktree's HEAD when the
    /// run has one, else the clone's HEAD.
    pub sha: Option<String>,
    pub refresh: Option<bool>,
}

/// `GET /api/blueprints/{name}/runs/{run_id}/ci?repo=<dest>&sha=<sha>&refresh=`
/// — read-only CI summary of the run's head sha: aggregated conclusion + workflow-run jobs with
/// capped, scrubbed log excerpts. Pure pass-through to GitHub at
/// request time; no CI state is stored server-side. Cross-user → 404.
pub async fn run_ci_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunPath>,
    Query(q): Query<RunCiQuery>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let bp_row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let run_id = uuid::Uuid::parse_str(&path.run_id)
        .map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    let run = store
        .for_user(user.id)
        .blueprints()
        .get_run(bp_row.id, run_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let Some(sandbox_id) = run.sandbox_id else {
        return Err(AuthError::BadRequest("run has no sandbox attached".into()));
    };
    let Some(sb) = state.sandboxes.as_ref() else {
        return Err(AuthError::NotFound);
    };
    let Some(resolved) = crate::sandboxes::resolve_sandbox(sb, &store, user.id, sandbox_id)
        .await
        .map_err(|e| AuthError::Internal(e.to_string()))?
    else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(crate::sandboxes::clone::GIT_DIR_NAME))
        .await
        .map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    let repos = crate::sandboxes::clone::list_repos(&git_canon).await;
    let dest = match q.repo {
        Some(d) => d,
        None if repos.len() == 1 => repos[0].dest.clone(),
        None => {
            let names: Vec<&str> = repos.iter().map(|r| r.dest.as_str()).collect();
            return Err(AuthError::BadRequest(format!(
                "sandbox has {} repos; pass ?repo=<dest> (one of: {})",
                repos.len(),
                names.join(", ")
            )));
        }
    };
    // CI is queried against the run's worktree when it still exists
    // (its HEAD is the run's head sha), else against the clone.
    let mut ci_dir = crate::sandboxes::diff::resolve_repo_dir(&git_canon, &dest)
        .map_err(AuthError::BadRequest)?;
    let mut sha = q.sha.clone();
    let mut wt_canon = None;
    if let Some(wt_rel) = &run.worktree {
        wt_canon = tokio::fs::canonicalize(root.join(wt_rel)).await.ok();
    }
    if let Some(wt_canon) = wt_canon
        && wt_canon.starts_with(&root)
    {
        if sha
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            sha = crate::sandboxes::worktree::worktree_head_sha(&wt_canon).await;
        }
        ci_dir = wt_canon;
    }
    let out = crate::sandboxes::ci::ci_for_repo_dir(
        sb,
        user.id,
        &ci_dir,
        sha.as_deref(),
        q.refresh.unwrap_or(false),
    )
    .await?;
    Ok(Json(out).into_response())
}

pub async fn delete_run_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<RunPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let run_id = uuid::Uuid::parse_str(&path.run_id)
        .map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    // fetch the row first so its
    // worktree can be removed from disk after the row is deleted.
    let run = store
        .for_user(user.id)
        .blueprints()
        .get_run_by_id(run_id)
        .await
        .map_err(AuthError::from)?;
    let Some(run) = run else {
        return Err(AuthError::NotFound);
    };
    let affected = store
        .for_user(user.id)
        .blueprints()
        .delete_run(run_id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    cleanup_run_worktree(&store, state.sandboxes.as_ref(), user.id, &run).await;
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskBody {
    pub name: String,
    /// Blueprint name (not id) — resolved against the caller's rows.
    pub blueprint: String,
    /// Stored values for the blueprint's `input.*` nodes:
    /// `{node_id: {field: value}}`, reused on every run.
    #[serde(default)]
    pub params: Value,
    /// Sandbox id to attach to the task —
    /// validated for ownership; `null`/omitted detaches.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Gate the HL2 scoped-grant auto-approvals on green CI (plan
    /// 1797854580000 phase 4). Informational on the
    /// run in v1; approvals stay human.
    #[serde(default)]
    pub require_green_ci: Option<bool>,
}

/// Parse + ownership-check the optional `sandbox` field of a
/// [`TaskBody`]. Returns `Ok(None)` when unset, `Err` when the id is
/// malformed, unknown, foreign, or the sandboxes subsystem is off.
async fn resolve_task_sandbox(
    state: &Arc<AppState>,
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    raw: &Option<String>,
) -> Result<Option<uuid::Uuid>, AuthError> {
    let Some(raw) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let id = uuid::Uuid::parse_str(raw)
        .map_err(|_| AuthError::BadRequest("invalid sandbox id".into()))?;
    if state.sandboxes.is_none() {
        return Err(AuthError::BadRequest(
            "sandboxes subsystem is disabled (SANDBOXES_ENABLED=false)".into(),
        ));
    }
    let owned = store
        .for_user(user_id)
        .sandboxes()
        .resolve(id)
        .await
        .map_err(AuthError::from)?;
    if owned.is_none() {
        return Err(AuthError::BadRequest(
            "unknown sandbox id for this user".into(),
        ));
    }
    Ok(Some(id))
}

/// Ids of the `input.*` nodes of a parsed graph.
fn graph_input_node_ids(graph: &Graph) -> Vec<String> {
    graph
        .nodes
        .iter()
        .filter(|n| n.type_.starts_with("input."))
        .map(|n| n.id.clone())
        .collect()
}

/// Ids of the `input.*` nodes of a stored graph JSON text (empty when
/// the stored graph does not parse).
fn raw_graph_input_node_ids(graph_raw: &str) -> Vec<String> {
    serde_json::from_str::<Graph>(graph_raw)
        .map(|g| graph_input_node_ids(&g))
        .unwrap_or_default()
}

/// Keep only entries whose key is a current input node id and whose
/// value is an object; encode back to JSON text, capped at `max_bytes`.
fn prune_task_params(
    params: &Value,
    input_ids: &[String],
    max_bytes: usize,
) -> Result<String, AuthError> {
    let empty = serde_json::Map::new();
    let obj = params.as_object().unwrap_or(&empty);
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if v.is_object() && input_ids.iter().any(|i| i == k) {
            out.insert(k.clone(), v.clone());
        }
    }
    let s = Value::Object(out).to_string();
    if s.len() > max_bytes {
        return Err(AuthError::BadRequest(format!(
            "`params` exceeds {max_bytes} bytes"
        )));
    }
    Ok(s)
}

/// Drop `keys` from a stored params JSON text (used when a blueprint
/// drops input nodes); returns the new text and whether it changed.
fn params_without_keys(params: &str, keys: &[String]) -> (String, bool) {
    let Ok(mut obj) = serde_json::from_str::<serde_json::Map<String, Value>>(params) else {
        return ("{}".to_string(), false);
    };
    let mut changed = false;
    for k in keys {
        changed |= obj.remove(k).is_some();
    }
    (Value::Object(obj).to_string(), changed)
}

fn task_to_json(
    t: &nagent_db::TaskRow,
    blueprint_name: Option<&str>,
    input_ids: Option<&[String]>,
) -> Value {
    let params: Value = serde_json::from_str(&t.params).unwrap_or_else(|_| json!({}));
    let missing_inputs: Vec<String> = match input_ids {
        Some(ids) => ids
            .iter()
            .filter(|id| params.get(*id).is_none())
            .cloned()
            .collect(),
        None => vec![],
    };
    json!({
        "id": t.id.to_string(),
        "name": t.name,
        "blueprint_id": t.blueprint_id.to_string(),
        "blueprint": blueprint_name,
        "params": params,
        "sandbox_id": t.sandbox_id.map(|s| s.to_string()),
        "require_green_ci": t.require_green_ci,
        "missing_inputs": missing_inputs,
        "position": t.position,
        "created_at": t.created_at.to_rfc3339(),
        "updated_at": t.updated_at.to_rfc3339(),
    })
}

pub async fn list_tasks_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let tasks = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .map_err(AuthError::from)?;
    let blueprints = store
        .for_user(user.id)
        .blueprints()
        .list()
        .await
        .map_err(AuthError::from)?;
    let input_ids: HashMap<uuid::Uuid, Vec<String>> = blueprints
        .iter()
        .map(|b| (b.id, raw_graph_input_node_ids(&b.graph)))
        .collect();
    let data: Vec<Value> = tasks
        .iter()
        .map(|t| {
            let bp = blueprints.iter().find(|b| b.id == t.blueprint_id);
            let name = bp.map(|b| b.name.as_str());
            let ids = bp.and_then(|b| input_ids.get(&b.id)).map(|v| v.as_slice());
            task_to_json(t, name, ids)
        })
        .collect();
    Ok(Json(json!({ "data": data, "count": tasks.len() })).into_response())
}

async fn resolve_blueprint_row(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    blueprint_name: &str,
) -> Result<nagent_db::BlueprintRow, AuthError> {
    store
        .for_user(user_id)
        .blueprints()
        .get(blueprint_name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)
}

pub async fn create_task_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<TaskBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = body.name.trim();
    if !is_valid_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug (it becomes the /name command)".into(),
        ));
    }
    let store = auth_store(&state)?;
    let bp = resolve_blueprint_row(&store, user.id, &body.blueprint).await?;
    let input_ids = raw_graph_input_node_ids(&bp.graph);
    let params = prune_task_params(&body.params, &input_ids, MAX_PARAMS_BYTES)?;
    let sandbox_id = resolve_task_sandbox(&state, &store, user.id, &body.sandbox).await?;
    let created = store
        .for_user(user.id)
        .tasks()
        .create(NewTask {
            name: name.to_string(),
            blueprint_id: bp.id,
            params,
            sandbox_id,
            require_green_ci: body.require_green_ci.unwrap_or(false),
        })
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "task_create_ok");
    Ok((
        StatusCode::CREATED,
        Json(task_to_json(
            &created,
            Some(body.blueprint.trim()),
            Some(&input_ids),
        )),
    )
        .into_response())
}

pub async fn update_task_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    Json(body): Json<TaskBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let name = body.name.trim();
    if !is_valid_name(name) {
        return Err(AuthError::BadRequest("`name` must be a slug".into()));
    }
    let store = auth_store(&state)?;
    let bp = resolve_blueprint_row(&store, user.id, &body.blueprint).await?;
    let input_ids = raw_graph_input_node_ids(&bp.graph);
    let params = prune_task_params(&body.params, &input_ids, MAX_PARAMS_BYTES)?;
    let sandbox_id = resolve_task_sandbox(&state, &store, user.id, &body.sandbox).await?;
    let updated = store
        .for_user(user.id)
        .tasks()
        .update(
            path.name.trim(),
            NewTask {
                name: name.to_string(),
                blueprint_id: bp.id,
                params,
                sandbox_id,
                require_green_ci: body.require_green_ci.unwrap_or(false),
            },
        )
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    record_audit(&store, user.id, "task_update_ok");
    Ok(Json(task_to_json(
        &updated,
        Some(body.blueprint.trim()),
        Some(&input_ids),
    ))
    .into_response())
}

pub async fn delete_task_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let affected = store
        .for_user(user.id)
        .tasks()
        .delete(path.name.trim())
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "task_delete_ok");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

pub async fn task_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let task = store
        .for_user(user.id)
        .tasks()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let bp = store
        .for_user(user.id)
        .blueprints()
        .get_by_id(task.blueprint_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(blueprint_to_json(&bp)).into_response())
}

/// What "run this task" means, resolved once and shared by the SSE
/// handler and the headless scheduler: the task's blueprint row, the
/// validated graph with the task's stored `params` merged in
/// (`input.text` entries become run-time input overrides, other
/// `input.*` entries are merged into the node's config for this run).
pub(crate) struct ResolvedTaskRun {
    pub blueprint: nagent_db::BlueprintRow,
    pub graph: Graph,
    pub inputs: HashMap<String, String>,
    /// Attached dev sandbox for the run.
    pub sandbox: Option<crate::sandboxes::ResolvedSandbox>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_task_run(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    bp: &BlueprintsState,
    task: &nagent_db::TaskRow,
    chat_session_id: Option<uuid::Uuid>,
) -> Result<ResolvedTaskRun, AuthError> {
    let row = store
        .for_user(user_id)
        .blueprints()
        .get_by_id(task.blueprint_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let mut graph = parse_and_validate_graph(bp, &row.graph)?;
    let params: Value = serde_json::from_str(&task.params).unwrap_or_else(|_| json!({}));
    let mut inputs: HashMap<String, String> = HashMap::new();
    if let Some(obj) = params.as_object() {
        for node in graph.nodes.iter_mut() {
            if !node.type_.starts_with("input.") {
                continue;
            }
            let Some(p) = obj.get(&node.id).and_then(Value::as_object) else {
                continue;
            };
            if node.type_ == "input.text" {
                if let Some(text) = p.get("text").and_then(Value::as_str) {
                    inputs.insert(node.id.clone(), text.to_string());
                }
            } else if let Some(cfg) = node.config.as_object_mut() {
                for (k, v) in p {
                    cfg.insert(k.clone(), v.clone());
                }
            } else {
                node.config = Value::Object(p.clone());
            }
        }
    }
    // resolve the attached dev sandbox.
    // Precedence: task `sandbox_id` > chat-session `sandbox_id` (a
    // slash-command run in Discussion carries the session header) >
    // none. A task/session that references a sandbox while the
    // subsystem is off, or whose sandbox row/root is gone, fails
    // closed with a clear error — never runs unconfined by accident.
    let session_sandbox = match chat_session_id {
        Some(sid) => store
            .for_user(user_id)
            .chat_sessions()
            .get_sandbox(&sid.to_string())
            .await
            .map_err(|e| AuthError::Internal(format!("chat session sandbox read: {e}")))?,
        None => None,
    };
    let sandbox = match task.sandbox_id.or(session_sandbox) {
        Some(sid) => {
            let Some(sb) = bp.sandboxes.as_ref() else {
                return Err(AuthError::BadRequest(
                    "a dev sandbox is attached but [sandboxes] is disabled on this server".into(),
                ));
            };
            match crate::sandboxes::resolve_sandbox(sb, store, user_id, sid).await {
                Ok(Some(rs)) => Some(rs),
                Ok(None) => {
                    return Err(AuthError::BadRequest(
                        "the attached dev sandbox no longer exists".into(),
                    ));
                }
                Err(e) => {
                    return Err(AuthError::BadRequest(format!(
                        "cannot resolve the attached dev sandbox: {e}"
                    )));
                }
            }
        }
        None => None,
    };
    Ok(ResolvedTaskRun {
        blueprint: row,
        graph,
        inputs,
        sandbox,
    })
}

/// Launch a webhook-triggered run: resolve
/// the bound task's run exactly like a scheduled one, then inject the
/// event's facts into the graph before starting it with
/// `source = "webhook"`, linked to the triggering `webhook_events` row.
///
/// The injection is what makes a shipped `pr-review`-style blueprint
/// work bound to `pull_request` events as-is: every `input.github_pr`
/// node takes the event's `repo` + PR `number` (so it fetches the exact
/// PR, not its hardcoded `number`/`latest`), and every
/// `input.webhook_event` node receives the bounded excerpt as untrusted
/// text (the engine's render fences it like any other `input.*` output).
pub(crate) async fn launch_webhook_run(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    bp: &BlueprintsState,
    task: &nagent_db::TaskRow,
    event: &nagent_db::WebhookEventRow,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<RunHandle, AuthError> {
    let resolved = resolve_task_run(store, user_id, bp, task, None).await?;
    let graph = inject_webhook_facts(resolved.graph, event);
    execute_run(
        store,
        user_id,
        bp,
        &resolved.blueprint,
        graph,
        resolved.inputs,
        "webhook",
        None,
        Some(event.id),
        Some(task),
        permit,
        resolved.sandbox,
    )
    .await
}

/// Override `input.github_pr` repo/number and feed the `input.webhook_event`
/// excerpt from the triggering event. Values that do not fit are skipped
/// (the node keeps its stored config); the excerpt is always provided
/// (`{}` when the event carries none) so the node is fail-soft.
fn inject_webhook_facts(mut graph: Graph, event: &nagent_db::WebhookEventRow) -> Graph {
    let excerpt = event.event_summary.as_deref().unwrap_or("{}");
    let pr_number = crate::webhooks::excerpt::excerpt_pr_number(event.event_summary.as_deref());
    let repo = event.repo.as_deref();
    for node in graph.nodes.iter_mut() {
        if !node.config.is_object() {
            node.config = json!({});
        }
        match node.type_.as_str() {
            "input.webhook_event" => {
                node.config["webhook_event"] = json!(excerpt);
            }
            "input.github_pr" => {
                if let Some(repo) = repo {
                    node.config["repo"] = json!(repo);
                }
                if let Some(n) = pr_number {
                    node.config["number"] = json!(n);
                }
            }
            _ => {}
        }
    }
    graph
}

/// Launch a monitor-triggered run: resolve
/// the bound task's run exactly like a scheduled one and start it with
/// `source = "poll"`. No event injection — a monitor run executes the
/// task's stored params as-is.
pub(crate) async fn launch_monitor_run(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    bp: &BlueprintsState,
    task: &nagent_db::TaskRow,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<RunHandle, AuthError> {
    let resolved = resolve_task_run(store, user_id, bp, task, None).await?;
    execute_run(
        store,
        user_id,
        bp,
        &resolved.blueprint,
        resolved.graph,
        resolved.inputs,
        "poll",
        None,
        None,
        Some(task),
        permit,
        resolved.sandbox,
    )
    .await
}

/// Run the task's blueprint with the task's stored `params` merged in
/// (see [`resolve_task_run`]) over SSE.
pub async fn run_task_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    axum::extract::Query(query): axum::extract::Query<AsyncQuery>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?.clone();
    let store = auth_store(&state)?;
    let task = store
        .for_user(user.id)
        .tasks()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    // slash-command runs in Discussion carry the
    // chat-session header; its sandbox is the fallback when the task
    // has none (precedence: task > session > none).
    let chat_session_id = crate::llm::client::parse_chat_session_header(&headers);
    let resolved = resolve_task_run(&store, user.id, &bp, &task, chat_session_id).await?;
    spawn_run(
        &store,
        &user,
        &bp,
        &resolved.blueprint,
        resolved.graph,
        resolved.inputs,
        resolved.sandbox,
        Some(&task),
        query.wants_async(),
    )
    .await
}

// A gated `tool.<agent>` node parks a persisted `pending_approvals`
// row and blocks the run; these endpoints list and decide them. The
// DB row is the source of truth for the status; the in-memory
// registry only wakes the parked run.

fn approval_to_json(r: &nagent_db::PendingApprovalRow) -> Value {
    json!({
        "id": r.id.to_string(),
        "run_id": r.run_id.to_string(),
        "tool_name": r.tool_name,
        "args_summary": r.args_summary,
        "status": r.status,
        "decided_at": r.decided_at.map(|t| t.to_rfc3339()),
        // `null` = the human session decision; `scoped_grant` = the
        // runtime auto-approved it on the task's HL2 grant (P0-1).
        "decided_by": r.decided_by,
        "created_at": r.created_at.to_rfc3339(),
    })
}

/// Shared lookup: blueprint by name + run row, both scoped to the
/// caller (cross-user answers 404, same as the run handlers).
async fn run_approvals_base(
    state: &Arc<AppState>,
    user: &AuthUser,
    name: &str,
    run_id: &str,
) -> Result<(BlueprintsState, nagent_db::BlueprintRunRow), AuthError> {
    let bp = blueprints_state(state)?.clone();
    let store = auth_store(state)?;
    let row = store
        .for_user(user.id)
        .blueprints()
        .get(name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let run_uuid =
        uuid::Uuid::parse_str(run_id).map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    let run = store
        .for_user(user.id)
        .blueprints()
        .get_run(row.id, run_uuid)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok((bp, run))
}

pub async fn list_run_approvals_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunPath>,
) -> Result<Response, AuthError> {
    let (_bp, run) = run_approvals_base(&state, &user, &path.name, &path.run_id).await?;
    let store = auth_store(&state)?;
    let rows = store
        .for_user(user.id)
        .pending_approvals()
        .list(None, 200)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows
        .into_iter()
        .filter(|r| r.run_id == run.id)
        .map(|r| approval_to_json(&r))
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct ApprovalDecisionBody {
    pub decision: String,
}

#[derive(Debug, Deserialize)]
pub struct ApprovalPath {
    pub name: String,
    pub run_id: String,
    pub approval_id: String,
}

pub async fn decide_approval_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<ApprovalPath>,
    Json(body): Json<ApprovalDecisionBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    use nagent_db::pending_approvals::{STATUS_APPROVED, STATUS_DENIED};
    let status = match body.decision.as_str() {
        "approved" => STATUS_APPROVED,
        "denied" => STATUS_DENIED,
        _ => {
            return Err(AuthError::BadRequest(
                "decision must be `approved` or `denied`".into(),
            ));
        }
    };
    let (bp, _run) = run_approvals_base(&state, &user, &path.name, &path.run_id).await?;
    let approval_id = uuid::Uuid::parse_str(&path.approval_id)
        .map_err(|_| AuthError::BadRequest("bad approval id".into()))?;
    let store = auth_store(&state)?;
    let decided = store
        .for_user(user.id)
        .pending_approvals()
        .decide(approval_id, status)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::Conflict(
            "approval is not pending (already decided)".into(),
        ))?;
    // Wake the parked run, if any is still waiting on it.
    bp.approvals.resolve(approval_id, status == STATUS_APPROVED);
    crate::observability::METRICS.note_approval(status == STATUS_APPROVED);
    record_audit(&store, user.id, "blueprint_approval_decided");
    Ok(Json(approval_to_json(&decided)).into_response())
}

pub(crate) fn record_audit(store: &nagent_db::Db, user_id: uuid::Uuid, kind: &str) {
    store.admin().events.record(nagent_db::NewAuthEvent {
        user_id: Some(user_id),
        kind: kind.to_string(),
        provider: "blueprints".to_string(),
        target_service: None,
        ip: None,
        user_agent: None,
    });
}

// `/api/runs/{run_id}/*` lets an external agent drive a run without
// knowing the blueprint name: poll events, fetch artifacts, decide
// parked approvals. All routes sit on the auth-protected subtree
// (RequireAuth + CSRF on mutations) and are `for_user`-scoped;
// cross-user → invisible 404.

#[derive(Debug, Deserialize)]
pub struct RunIdPath {
    pub run_id: String,
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    pub after: Option<i64>,
    pub limit: Option<i64>,
}

async fn run_by_id(
    store: &nagent_db::Db,
    user_id: uuid::Uuid,
    run_id: &str,
) -> Result<nagent_db::BlueprintRunRow, AuthError> {
    let run_uuid =
        uuid::Uuid::parse_str(run_id).map_err(|_| AuthError::BadRequest("bad run id".into()))?;
    store
        .for_user(user_id)
        .blueprints()
        .get_run_by_id(run_uuid)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)
}

/// `GET /api/runs/{run_id}` — the run row plus events/artifacts/
/// pending-approvals counts (the poll envelope).
pub async fn global_get_run_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunIdPath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let events_count = store
        .for_user(user.id)
        .run_events()
        .count(run.id)
        .await
        .map_err(AuthError::from)?;
    let artifacts = store
        .for_user(user.id)
        .run_events()
        .list_artifacts(run.id)
        .await
        .map_err(AuthError::from)?;
    let artifact_list: Vec<Value> = artifacts
        .iter()
        .map(|a| {
            json!({
                "name": a.name,
                "kind": a.kind,
                "content_type": a.content_type,
                "size": a.size,
                "created_at": a.created_at.to_rfc3339(),
            })
        })
        .collect();
    let pending = store
        .for_user(user.id)
        .pending_approvals()
        .list(Some(nagent_db::pending_approvals::STATUS_PENDING), 200)
        .await
        .map_err(AuthError::from)?
        .into_iter()
        .filter(|r| r.run_id == run.id)
        .count();
    let mut body = run_to_json(&run);
    if let Some(obj) = body.as_object_mut() {
        obj.insert("events_count".into(), json!(events_count));
        obj.insert("artifacts".into(), Value::Array(artifact_list));
        obj.insert("pending_approvals".into(), json!(pending));
    }
    Ok(Json(json!({ "data": body })).into_response())
}

/// `GET /api/runs/{run_id}/events?after=<seq>&limit=<n>` — the poll
/// contract: persisted events with `seq > after`, ascending, capped
/// (default 200, max 1000).
pub async fn global_list_events_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunIdPath>,
    axum::extract::Query(q): axum::extract::Query<EventsQuery>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let after = q.after.unwrap_or(0);
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let rows = store
        .for_user(user.id)
        .run_events()
        .list_after(run.id, after, limit)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "seq": r.seq,
                "ts": r.ts.to_rfc3339(),
                "event": serde_json::from_str::<Value>(&r.event).unwrap_or(Value::String(r.event.clone())),
            })
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

/// `GET /api/runs/{run_id}/artifacts` — artifact metadata list (no bodies).
pub async fn global_list_artifacts_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunIdPath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let rows = store
        .for_user(user.id)
        .run_events()
        .list_artifacts(run.id)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows
        .iter()
        .map(|a| {
            json!({
                "name": a.name,
                "kind": a.kind,
                "content_type": a.content_type,
                "size": a.size,
                "created_at": a.created_at.to_rfc3339(),
            })
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct ArtifactPath {
    pub run_id: String,
    pub name: String,
}

/// `GET /api/runs/{run_id}/artifacts/{name}` — download one artifact
/// with its stored content type. Bodies are capped at write time
/// (`max_artifact_bytes`); the read re-caps defensively.
pub async fn global_get_artifact_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ArtifactPath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let artifact = store
        .for_user(user.id)
        .run_events()
        .get_artifact(run.id, &path.name)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let cap = blueprints_state(&state)?.cfg.max_artifact_bytes;
    let body = if artifact.body.len() > cap {
        artifact.body.chars().take(cap).collect::<String>()
    } else {
        artifact.body
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, artifact.content_type)
        .header(axum::http::header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .map_err(|e| AuthError::Internal(format!("artifact response: {e}")))
}

/// `GET /api/runs/{run_id}/approvals` — parked approvals of this run.
pub async fn global_list_approvals_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RunIdPath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let rows = store
        .for_user(user.id)
        .pending_approvals()
        .list(None, 200)
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows
        .into_iter()
        .filter(|r| r.run_id == run.id)
        .map(|r| approval_to_json(&r))
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RunApprovalPath {
    pub run_id: String,
    pub approval_id: String,
}

/// `POST /api/runs/{run_id}/approvals/{approval_id}` — decide a parked
/// approval without knowing the blueprint name (alias of the
/// per-blueprint decide handler).
pub async fn global_decide_approval_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<RunApprovalPath>,
    Json(body): Json<ApprovalDecisionBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    use nagent_db::pending_approvals::{STATUS_APPROVED, STATUS_DENIED};
    let status = match body.decision.as_str() {
        "approved" => STATUS_APPROVED,
        "denied" => STATUS_DENIED,
        _ => {
            return Err(AuthError::BadRequest(
                "decision must be `approved` or `denied`".into(),
            ));
        }
    };
    let bp = blueprints_state(&state)?.clone();
    let store = auth_store(&state)?;
    let run = run_by_id(&store, user.id, &path.run_id).await?;
    let approval_id = uuid::Uuid::parse_str(&path.approval_id)
        .map_err(|_| AuthError::BadRequest("bad approval id".into()))?;
    let rows = store
        .for_user(user.id)
        .pending_approvals()
        .list(None, 200)
        .await
        .map_err(AuthError::from)?;
    if !rows
        .iter()
        .any(|r| r.id == approval_id && r.run_id == run.id)
    {
        return Err(AuthError::NotFound);
    }
    let decided = store
        .for_user(user.id)
        .pending_approvals()
        .decide(approval_id, status)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::Conflict(
            "approval is not pending (already decided)".into(),
        ))?;
    bp.approvals.resolve(approval_id, status == STATUS_APPROVED);
    crate::observability::METRICS.note_approval(status == STATUS_APPROVED);
    record_audit(&store, user.id, "blueprint_approval_decided");
    Ok(Json(approval_to_json(&decided)).into_response())
}

/// `GET /api/blueprints/templates` — the blueprints shipped with the
/// binary (L2 daily brief). The digest node's
/// model placeholder is resolved to the instance's `[llm].default_model`
/// for display (an empty default leaves the placeholder visible).
pub async fn list_templates_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Response, AuthError> {
    let bp = blueprints_state(&state)?;
    let data: Vec<Value> = super::templates::shipped_templates()
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "graph": super::templates::resolve_model_placeholders(&t.graph, &bp.default_model),
            })
        })
        .collect();
    Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
}

/// `POST /api/blueprints/templates/{name}/install` — materialize a
/// shipped template as the caller's own blueprint + task rows. The
/// digest model is resolved to `[llm].default_model` (install refuses
/// with a clear message when it is unset, since an `llm.prompt` node
/// cannot run without one). The installed row holds a concrete model
/// like any user blueprint — selectable/editable in the blueprint
/// editor (instance models + the caller's per-user provider models),
/// honoured as-is at run time. Refuses with 409 when either the
/// blueprint or the task name is already taken — install is not an
/// upsert.
pub async fn install_template_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?;
    let store = auth_store(&state)?;
    let name = path.name.trim();
    let template = super::templates::shipped_templates()
        .into_iter()
        .find(|t| t.name == name)
        .ok_or(AuthError::NotFound)?;

    if store
        .for_user(user.id)
        .blueprints()
        .get(name)
        .await
        .map_err(AuthError::from)?
        .is_some()
        || store
            .for_user(user.id)
            .tasks()
            .get(name)
            .await
            .map_err(AuthError::from)?
            .is_some()
    {
        return Err(AuthError::Conflict(format!(
            "`{name}` is already installed — edit or duplicate it instead"
        )));
    }

    let default_model = bp.default_model.clone();
    if default_model.is_empty() {
        return Err(AuthError::BadRequest(
            "cannot install: `[llm].default_model` is not set — configure a default model first, \
             or set the digest node's model in the blueprint editor after installing"
                .into(),
        ));
    }
    let graph = super::templates::resolve_model_placeholders(&template.graph, &default_model);

    let body = BlueprintBody {
        name: name.to_string(),
        description: template.description.to_string(),
        graph: graph.clone(),
        skills: None,
    };
    let req = validate_blueprint_body(bp, &store, user.id, &body).await?;
    let created_bp = store
        .for_user(user.id)
        .blueprints()
        .create(req)
        .await
        .map_err(AuthError::from)?;

    // The task starts with empty params — the user sets the weather
    // location (and any other `input.*` field) via PUT /api/tasks/{name}.
    let created_task = store
        .for_user(user.id)
        .tasks()
        .create(NewTask {
            name: name.to_string(),
            blueprint_id: created_bp.id,
            params: "{}".to_string(),
            sandbox_id: None,
            require_green_ci: false,
        })
        .await
        .map_err(AuthError::from)?;

    record_audit(&store, user.id, "blueprint_template_install");
    let input_ids = raw_graph_input_node_ids(&graph.to_string());
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "blueprint": blueprint_to_json(&created_bp),
            "task": task_to_json(&created_task, Some(name), Some(&input_ids)),
        })),
    )
        .into_response())
}

pub fn build_blueprints_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route(
            "/api/blueprints",
            get(list_blueprints_handler).post(create_blueprint_handler),
        )
        .route("/api/blueprints/templates", get(list_templates_handler))
        .route(
            "/api/blueprints/templates/{name}/install",
            post(install_template_handler),
        )
        .route("/api/blueprints/meta/node-types", get(node_types_handler))
        .route(
            "/api/blueprints/{name}",
            get(get_blueprint_handler)
                .put(update_blueprint_handler)
                .delete(delete_blueprint_handler),
        )
        .route(
            "/api/blueprints/{name}/export",
            get(export_blueprint_handler),
        )
        .route("/api/blueprints/import", post(import_blueprint_handler))
        .route(
            "/api/blueprints/{name}/duplicate",
            post(duplicate_blueprint_handler),
        )
        .route("/api/blueprints/{name}/run", post(run_blueprint_handler))
        .route("/api/blueprints/{name}/runs", get(list_runs_handler))
        .route(
            "/api/blueprints/{name}/runs/{run_id}",
            get(get_run_handler).delete(delete_run_handler),
        )
        .route(
            "/api/blueprints/{name}/runs/{run_id}/diff",
            get(run_diff_handler),
        )
        .route(
            "/api/blueprints/{name}/runs/{run_id}/ci",
            get(run_ci_handler),
        )
        .route(
            "/api/blueprints/{name}/runs/{run_id}/approvals",
            get(list_run_approvals_handler),
        )
        .route(
            "/api/blueprints/{name}/runs/{run_id}/approvals/{approval_id}",
            post(decide_approval_handler),
        )
        .route("/api/tasks/runs", get(list_recent_runs_handler))
        .route(
            "/api/tasks",
            get(list_tasks_handler).post(create_task_handler),
        )
        .route(
            "/api/tasks/{name}",
            put(update_task_handler).delete(delete_task_handler),
        )
        .route("/api/tasks/{name}/blueprint", get(task_blueprint_handler))
        .route("/api/tasks/{name}/run", post(run_task_handler))
        .route("/api/runs/{run_id}", get(global_get_run_handler))
        .route("/api/runs/{run_id}/events", get(global_list_events_handler))
        .route(
            "/api/runs/{run_id}/artifacts",
            get(global_list_artifacts_handler),
        )
        .route(
            "/api/runs/{run_id}/artifacts/{name}",
            get(global_get_artifact_handler),
        )
        .route(
            "/api/runs/{run_id}/approvals",
            get(global_list_approvals_handler),
        )
        .route(
            "/api/runs/{run_id}/approvals/{approval_id}",
            post(global_decide_approval_handler),
        )
}

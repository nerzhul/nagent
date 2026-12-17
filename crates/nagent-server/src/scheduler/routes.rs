//! HTTP surface of the scheduler subsystem:
//!
//! - `GET /api/schedules` — every schedule of the caller, joined with
//!   its task name
//! - `GET /api/schedules/digests` — every schedule joined with the
//!   digest of its task blueprint's latest run (the read model behind
//!   the Scheduled menu view)
//! - `GET /api/tasks/{name}/schedule` — the schedule bound to one task
//!   (404 when none)
//! - `PUT /api/tasks/{name}/schedule` — create-or-replace the schedule
//!   (upsert: `UNIQUE(user_id, task_id)` means one schedule per task)
//! - `DELETE /api/tasks/{name}/schedule` — remove it
//! - `POST /api/tasks/{name}/schedule/run-now` — trigger one headless
//!   run immediately (202 + run id); does NOT move `next_run_at`
//!
//! All routes sit on the auth-protected subtree (they inherit
//! `RequireAuth` + CSRF); mutating handlers re-check CSRF exactly like
//! the blueprints handlers. A schedule binds to a TASK (not a bare
//! blueprint) so the stored `params` are part of the scheduled run.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_db::{NewSchedule, ScheduleRow, TaskRow};
use nagent_support::cron::{self, CronExpr};

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::blueprints::routes::{
    MAX_REPORT_CHAT_BYTES, parse_and_validate_graph, record_audit, run_digest_text,
};
use crate::scheduler::SchedulerState;
use crate::scheduler::supervisor::launch_task_run;

const MAX_CRON_LEN: usize = 64;
const VALID_AUTONOMY: [&str; 4] = ["l0", "l1", "l2", "l3"];
const VALID_REPORT: [&str; 2] = ["chat_session", "none"];

fn scheduler_state(state: &Arc<AppState>) -> Result<&SchedulerState, AuthError> {
    state.scheduler.as_ref().ok_or_else(|| {
        AuthError::Internal("scheduler subsystem disabled (SCHEDULER_ENABLED=false)".into())
    })
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/schedules mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn schedule_to_json(s: &ScheduleRow, task_name: Option<&str>) -> Value {
    json!({
        "id": s.id.to_string(),
        "task_id": s.task_id.to_string(),
        "task": task_name,
        "cron": s.cron,
        "enabled": s.enabled,
        "autonomy": s.autonomy,
        "report": s.report,
        "next_run_at": s.next_run_at.to_rfc3339(),
        "last_run_at": s.last_run_at.map(|t| t.to_rfc3339()),
        "last_run_id": s.last_run_id.map(|u| u.to_string()),
        "created_at": s.created_at.to_rfc3339(),
        "updated_at": s.updated_at.to_rfc3339(),
    })
}

async fn task_by_name(
    store: &nagent_db::Db,
    user_id: Uuid,
    name: &str,
) -> Result<TaskRow, AuthError> {
    store
        .for_user(user_id)
        .tasks()
        .get(name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)
}

/// Parse + bound-check a cron expression: must parse, must have a
/// next occurrence, and the gap between its first two occurrences
/// must be at least `[scheduler].min_interval_minutes`.
fn validate_cron(cfg: &crate::config::SchedulerConfig, raw: &str) -> Result<CronExpr, AuthError> {
    let expr = raw.trim();
    if expr.is_empty() || expr.len() > MAX_CRON_LEN {
        return Err(AuthError::BadRequest(format!(
            "`cron` must be a 5-field cron expression of at most {MAX_CRON_LEN} chars"
        )));
    }
    let parsed = cron::parse(expr)
        .map_err(|e| AuthError::BadRequest(format!("invalid cron expression `{expr}`: {e}")))?;
    let now = Utc::now();
    let Some(first) = parsed.next_after(now) else {
        return Err(AuthError::BadRequest(format!(
            "cron expression `{expr}` has no occurrence within the next 5 years"
        )));
    };
    if let Some(second) = parsed.next_after(first) {
        let gap = second - first;
        if gap.num_minutes() < cfg.min_interval_minutes as i64 {
            return Err(AuthError::BadRequest(format!(
                "cron expression `{expr}` fires more often than the minimum interval \
                 of {} minute(s)",
                cfg.min_interval_minutes
            )));
        }
    }
    Ok(parsed)
}

/// A scheduled task's graph must be runnable headless. Blueprint v2
/// `tool.*` nodes ARE allowed in schedules: a gated call parks on a
/// persisted `pending_approvals` row and is decided later through the
/// run's approve/deny route (or skipped by a permanent per-user
/// grant), so a headless run never performs a gated call unattended.
/// Fail-closed: a `tool.<agent>` node whose agent is not allowlisted
/// in `[blueprints].tool_agents` (or not registered under the
/// current cargo features) has no node descriptor — reject it here
/// with a targeted message instead of the generic unknown-type list.
///
/// `pub(crate)` so the webhook-binding and monitor surfaces (plan
/// 1797490828000, P1-4) reuse the exact same headless gate.
pub(crate) fn validate_headless_graph(
    bp: &crate::blueprints::BlueprintsState,
    graph_raw: &str,
) -> Result<(), AuthError> {
    let descriptors = nagent_blueprints::descriptors_with(&*bp.runtime);
    if let Ok(graph) = serde_json::from_str::<nagent_blueprints::Graph>(graph_raw) {
        for node in &graph.nodes {
            if node.type_.starts_with("tool.") && !descriptors.contains_key(&node.type_) {
                return Err(AuthError::BadRequest(format!(
                    "scheduled task cannot use `{}`: agent `{}` is not allowlisted in \
                     [blueprints].tool_agents (BLUEPRINTS_TOOL_AGENTS) or is not registered \
                     under the current cargo features; add it to the allowlist or remove \
                     node `{}`",
                    node.type_,
                    &node.type_["tool.".len()..],
                    node.id
                )));
            }
        }
    }
    parse_and_validate_graph(bp, graph_raw)?;
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct ScheduleBody {
    pub cron: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub autonomy: Option<String>,
    #[serde(default)]
    pub report: Option<String>,
}

pub async fn list_schedules_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let schedules = store
        .for_user(user.id)
        .schedules()
        .list()
        .await
        .map_err(AuthError::from)?;
    let tasks = store
        .for_user(user.id)
        .tasks()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = schedules
        .iter()
        .map(|s| {
            let name = tasks
                .iter()
                .find(|t| t.id == s.task_id)
                .map(|t| t.name.as_str());
            schedule_to_json(s, name)
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

/// `GET /api/schedules/digests`: every schedule of the caller joined
/// with the digest of its task blueprint's latest run (any source) —
/// the read model behind the Scheduled menu view. The digest text is
/// the same [`run_digest_text`] `deliver_chat_report` posts to chat,
/// so the view and the chat report cannot drift. Schedules whose task
/// or blueprint is gone are skipped; a blueprint that never ran yields
/// an empty digest and a null `run_id`.
pub async fn list_schedule_digests_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let scoped = store.for_user(user.id);
    let schedules = scoped.schedules().list().await.map_err(AuthError::from)?;
    let tasks = scoped.tasks().list().await.map_err(AuthError::from)?;
    let blueprints = scoped.blueprints().list().await.map_err(AuthError::from)?;
    let mut data = Vec::with_capacity(schedules.len());
    for s in &schedules {
        let Some(task) = tasks.iter().find(|t| t.id == s.task_id) else {
            continue;
        };
        let Some(bp) = blueprints.iter().find(|b| b.id == task.blueprint_id) else {
            continue;
        };
        let graph = serde_json::from_str::<nagent_blueprints::Graph>(&bp.graph).ok();
        let latest = scoped
            .blueprints()
            .list_runs(bp.id, 1)
            .await
            .map_err(AuthError::from)?
            .into_iter()
            .next();
        let (run_id, status, finished_at, digest) = match (&latest, &graph) {
            (Some(run), Some(g)) => {
                let mut digest =
                    run_digest_text(g, &run.status, run.result.as_deref(), run.error.as_deref());
                if digest.len() > MAX_REPORT_CHAT_BYTES {
                    let mut cut = MAX_REPORT_CHAT_BYTES;
                    while !digest.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    digest.truncate(cut);
                    digest.push_str("\n\n… (truncated)");
                }
                (
                    Some(run.id.to_string()),
                    Some(run.status.clone()),
                    run.finished_at.map(|t| t.to_rfc3339()),
                    digest,
                )
            }
            _ => (None, None, None, String::new()),
        };
        data.push(json!({
            "task": task.name,
            "blueprint": bp.name,
            "cron": s.cron,
            "enabled": s.enabled,
            "next_run_at": s.next_run_at.to_rfc3339(),
            "last_run_at": s.last_run_at.map(|t| t.to_rfc3339()),
            "run_id": run_id,
            "status": status,
            "finished_at": finished_at,
            "digest": digest,
        }));
    }
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

pub async fn get_schedule_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let task = task_by_name(&store, user.id, &path.name).await?;
    let sched = store
        .for_user(user.id)
        .schedules()
        .get_by_task(task.id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(schedule_to_json(&sched, Some(&task.name))).into_response())
}

/// Create-or-replace the schedule of one task. On create the optional
/// fields default to `enabled = true`, `autonomy = "l2"`,
/// `report = "chat_session"`; on update, omitted fields keep their
/// stored values.
pub async fn put_schedule_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
    Json(body): Json<ScheduleBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sched_state = scheduler_state(&state)?.clone();
    let store = auth_store(&state)?;
    let task = task_by_name(&store, user.id, &path.name).await?;
    // The task's blueprint graph must be runnable headless: `tool.*`
    // nodes are allowed (parked approvals handle consent), but each
    // must reference an allowlisted, registered agent.
    let bp_row = store
        .for_user(user.id)
        .blueprints()
        .get_by_id(task.blueprint_id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    validate_headless_graph(&sched_state.bp, &bp_row.graph)?;

    let cron_expr = validate_cron(&sched_state.cfg, &body.cron)?;
    let now = Utc::now();
    let next_run_at = cron_expr
        .next_after(now)
        .ok_or_else(|| AuthError::BadRequest("cron expression has no future occurrence".into()))?;

    let existing = store
        .for_user(user.id)
        .schedules()
        .get_by_task(task.id)
        .await
        .map_err(AuthError::from)?;

    let enabled = body
        .enabled
        .unwrap_or(existing.as_ref().map(|e| e.enabled).unwrap_or(true));
    let autonomy = body
        .autonomy
        .clone()
        .or_else(|| existing.as_ref().map(|e| e.autonomy.clone()))
        .unwrap_or_else(|| "l2".to_string());
    if !VALID_AUTONOMY.contains(&autonomy.as_str()) {
        return Err(AuthError::BadRequest(format!(
            "`autonomy` must be one of {}",
            VALID_AUTONOMY.join(", ")
        )));
    }
    let report = body
        .report
        .clone()
        .or_else(|| existing.as_ref().map(|e| e.report.clone()))
        .unwrap_or_else(|| "chat_session".to_string());
    if !VALID_REPORT.contains(&report.as_str()) {
        return Err(AuthError::BadRequest(format!(
            "`report` must be one of {}",
            VALID_REPORT.join(", ")
        )));
    }

    let cron_str = body.cron.trim().to_string();
    let req = NewSchedule {
        task_id: task.id,
        cron: cron_str,
        enabled,
        autonomy,
        report,
        next_run_at,
    };

    let scoped = store.for_user(user.id);
    let (row, created) = match &existing {
        Some(_) => (
            scoped
                .schedules()
                .update(task.id, req)
                .await
                .map_err(AuthError::from)?
                .ok_or(AuthError::NotFound)?,
            false,
        ),
        None => {
            let count = scoped.schedules().count().await.map_err(AuthError::from)?;
            if count >= sched_state.cfg.max_schedules_per_user {
                return Err(AuthError::Conflict(format!(
                    "schedule limit reached ({} per user)",
                    sched_state.cfg.max_schedules_per_user
                )));
            }
            let row = scoped.schedules().create(req).await.map_err(|e| match e {
                nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
                other => AuthError::from(other),
            })?;
            (row, true)
        }
    };
    record_audit(
        &store,
        user.id,
        if created {
            "schedule_create_ok"
        } else {
            "schedule_update_ok"
        },
    );
    Ok(Json(json!({
        "created": created,
        "schedule": schedule_to_json(&row, Some(&task.name)),
    }))
    .into_response())
}

pub async fn delete_schedule_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let store = auth_store(&state)?;
    let task = task_by_name(&store, user.id, &path.name).await?;
    let affected = store
        .for_user(user.id)
        .schedules()
        .delete(task.id)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    record_audit(&store, user.id, "schedule_delete_ok");
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Trigger one headless run of the task right now. Goes through the
/// scheduler's background slot semaphore (a manual trigger must not
/// bypass the headless budget) and records `source = "schedule"` on
/// the run. Does NOT touch `next_run_at` — the cron cadence is
/// unaffected.
pub async fn run_now_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sched_state = scheduler_state(&state)?.clone();
    let store = auth_store(&state)?;
    let task = task_by_name(&store, user.id, &path.name).await?;
    let sched = store
        .for_user(user.id)
        .schedules()
        .get_by_task(task.id)
        .await
        .map_err(AuthError::from)?
        .ok_or_else(|| AuthError::NotFound)?;
    let permit = match sched_state.slots.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            return Err(AuthError::RateLimited {
                retry_after_secs: 5,
            });
        }
    };
    let run_id = launch_task_run(
        &store,
        user.id,
        &sched_state.bp,
        &task,
        Some(sched.id),
        permit,
    )
    .await?;
    record_audit(&store, user.id, "schedule_run_now");
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "run_id": run_id.to_string(), "source": "schedule" })),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
pub struct NamePath {
    pub name: String,
}

/// Schedule routes, mounted next to the blueprints router on the
/// auth-protected subtree. Mounts nothing when there is no
/// `SchedulerState` (kill switch or blueprints off).
pub fn build_scheduler_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let _ = state;
    Router::new()
        .route("/api/schedules", get(list_schedules_handler))
        .route("/api/schedules/digests", get(list_schedule_digests_handler))
        .route(
            "/api/tasks/{name}/schedule",
            get(get_schedule_handler)
                .put(put_schedule_handler)
                .delete(delete_schedule_handler),
        )
        .route("/api/tasks/{name}/schedule/run-now", post(run_now_handler))
}

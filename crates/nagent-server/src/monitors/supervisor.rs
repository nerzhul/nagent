//! Boot supervisor for the polling monitors (plan 1797490828000, P1-4
//! consolidated §2.6 item 2, migration 0047).
//!
//! One loop, started from `app::build_app`, ticks every
//! `[monitors].tick_secs` seconds and claims due monitors from the DB —
//! the database is the source of truth. Claim semantics mirror the
//! scheduler's: `next_check_at` is advanced AT CLAIM TIME (before the
//! poll), so a crash mid-poll never re-triggers the monitor on the next
//! tick.
//!
//! Each due monitor polls the open PRs of its repo through the existing
//! [`nagent_github`] client (L1/L2 cache + ETag revalidation — a `304`
//! does not consume the GitHub primary rate limit, so idle polling is
//! nearly free) and compares the highest PR number against the
//! persisted cursor:
//!
//! - first check (empty cursor) → **seeds** the cursor, never triggers
//!   (a freshly bound monitor must not fire a run storm over existing
//!   PRs);
//! - `max_number > cursor` → launches the bound task's run
//!   (`source = "poll"`) and advances the cursor;
//! - nothing new → stamps `last_checked_at`, cursor untouched.
//!
//! A poll failure (network, 401, unconfigured GitHub) leaves the cursor
//! untouched — a failed poll never advances what was seen, so the next
//! interval retries. Run-slot exhaustion also leaves the cursor
//! untouched (backpressure: the new PRs are still "new" next interval).

use chrono::Utc;
use nagent_db::MonitorRow;
use serde_json::json;

use crate::blueprints::routes::{launch_monitor_run, record_audit};
use crate::credentials::read_decrypted_field;
use crate::monitors::MonitorsState;

#[derive(Debug, thiserror::Error)]
pub enum MonitorError {
    #[error("database error: {0}")]
    Db(#[from] nagent_db::Error),
}

/// Supervisor loop. Never returns; spawned once at boot by
/// [`crate::monitors::start_supervisor`].
pub async fn run_supervisor(state: MonitorsState) {
    let tick = std::time::Duration::from_secs(state.cfg.tick_secs.max(1));
    tracing::info!(
        tick_secs = state.cfg.tick_secs,
        "monitors: supervisor started"
    );
    loop {
        tokio::time::sleep(tick).await;
        match tick_once(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(checked = n, "monitors: checked due monitor(s)"),
            Err(e) => tracing::warn!(error = %e, "monitors: tick failed"),
        }
    }
}

/// One supervisor pass: select due enabled monitors, claim each (advance
/// `next_check_at`), spawn its poll. Returns the number claimed. Exposed
/// so tests can drive a single pass deterministically.
pub async fn tick_once(state: &MonitorsState) -> Result<usize, MonitorError> {
    let now = Utc::now();
    let due = state
        .store
        .admin()
        .monitors
        .due(now, state.cfg.max_due_per_tick)
        .await?;
    let mut checked = 0usize;
    for m in due {
        let next = now + chrono::Duration::seconds(m.interval_secs.max(1));
        // Claim first: advance the due-cursor before polling so a crash
        // mid-poll cannot re-trigger this monitor on the next tick.
        let claimed = state.store.admin().monitors.claim(m.id, next).await?;
        if claimed != 1 {
            // Disabled or deleted between `due()` and the claim.
            continue;
        }
        checked += 1;
        let st = state.clone();
        let monitor = m.clone();
        tokio::spawn(async move {
            poll_monitor(st, monitor).await;
        });
    }
    Ok(checked)
}

/// Poll one monitor and launch its run when the cursor advances.
async fn poll_monitor(state: MonitorsState, m: MonitorRow) {
    let store = state.store.clone();
    let user_id = m.user_id;

    let Some((owner, repo_name)) = nagent_github::valid_repo_full_name(&m.repo) else {
        tracing::warn!(monitor_id = %m.id, repo = %m.repo, "monitors: invalid repo, skipping");
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    };

    // The default account's token (the `personal_access_token` vault
    // row). A monitor with no GitHub configured is skipped, cursor
    // untouched — not an error, the integration simply is not there yet.
    let Some(token) = read_decrypted_field(
        &store,
        &state.cred_key,
        user_id,
        "github",
        "personal_access_token",
    )
    .await
    else {
        tracing::debug!(monitor_id = %m.id, "monitors: GitHub not configured, skipping");
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    };

    let client = nagent_github::GithubClient::new(state.github_cfg.clone(), state.http.clone());
    let query = vec![
        ("state".to_string(), "open".to_string()),
        ("sort".to_string(), "created".to_string()),
        ("direction".to_string(), "desc".to_string()),
        ("per_page".to_string(), "10".to_string()),
    ];
    let path = format!("/repos/{owner}/{repo_name}/pulls");
    let pulls = match client
        .get_tracked(
            &token,
            user_id,
            nagent_github::DEFAULT_ACCOUNT_NAME,
            &path,
            &query,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => {
            // A failed poll never advances the cursor (the next interval
            // retries). The error is logged by name only — never a
            // credential (AGENTS.md §6).
            tracing::warn!(monitor_id = %m.id, error = %e, "monitors: poll failed, cursor untouched");
            let _ = store.admin().monitors.record_check(m.id, None, None).await;
            return;
        }
    };

    let arr = pulls.as_array().cloned().unwrap_or_default();
    let Some(max_number) = arr
        .iter()
        .filter_map(|p| p.get("number").and_then(|n| n.as_u64()))
        .max()
    else {
        // No open PRs: nothing to seed or trigger against.
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    };

    let cursor: serde_json::Value = serde_json::from_str(&m.cursor).unwrap_or_else(|_| json!({}));
    let Some(seen) = cursor.get("max_number").and_then(|n| n.as_u64()) else {
        // First check: seed the cursor, never trigger.
        let new_cursor = json!({ "max_number": max_number }).to_string();
        let _ = store
            .admin()
            .monitors
            .record_check(m.id, Some(&new_cursor), None)
            .await;
        tracing::info!(monitor_id = %m.id, max_number, "monitors: seeded cursor");
        return;
    };

    if max_number <= seen {
        // Nothing new since the last check.
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    }

    // New PRs since the cursor — launch the bound task's run.
    let Ok(Some(task)) = store.for_user(user_id).tasks().get_by_id(m.task_id).await else {
        tracing::warn!(monitor_id = %m.id, "monitors: bound task deleted, skipping");
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    };
    let Ok(permit) = state.slots.clone().try_acquire_owned() else {
        tracing::debug!(
            monitor_id = %m.id,
            "monitors: run slots exhausted, cursor untouched (retry next interval)"
        );
        let _ = store.admin().monitors.record_check(m.id, None, None).await;
        return;
    };

    match launch_monitor_run(&store, user_id, &state.bp, &task, permit).await {
        Ok(handle) => {
            let new_cursor = json!({ "max_number": max_number }).to_string();
            let _ = store
                .admin()
                .monitors
                .record_check(m.id, Some(&new_cursor), Some(handle.run_id))
                .await;
            tracing::info!(monitor_id = %m.id, run_id = %handle.run_id, max_number, "monitors: launched run");
            record_audit(&store, user_id, "monitor_run_ok");
        }
        Err(e) => {
            tracing::warn!(monitor_id = %m.id, error = %e, "monitors: run failed to start, cursor untouched");
            let _ = store.admin().monitors.record_check(m.id, None, None).await;
            record_audit(&store, user_id, "monitor_run_failed");
        }
    }
}

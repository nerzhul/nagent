//! The spec-first loop (plan 1797495944528, HL6 / P1-6 consolidated
//! §2.7, migration `0048`).
//!
//! Intake produces a spec document in the attached sandbox
//! (`.nagent/specs/<id>.md` inside the chat session's worktree —
//! versioned with the repo), then plan → tasks; **each transition is a
//! human gate** and the chat auto-switches to Plan mode at each step
//! (driven by the `SpecStage` push event).
//!
//! Division of labour (see the plan §3.1 for the full rationale):
//! the **worktree file** owns the content and the git history; the
//! **DB row** owns the lifecycle — stage machine, ownership and gates.
//! The gates cannot live in the document: in Apply mode the model can
//! write any worktree file, so a stage stored there could be
//! self-approved. The `decide` route is reachable only from an
//! authenticated human session; the `spec_write` tool (the agent side)
//! is a governed write — server-built path, section validated against
//! the stage machine, approved sections locked, never commits or
//! pushes.
//!
//! - [`routes`]: `GET /api/specs`, `GET /api/specs/:id`,
//!   `GET /api/specs/:id/document`, `POST /api/specs/:id/decide`,
//!   `DELETE /api/specs/:id` — the auth-protected subtree.
//! - [`source`]: the [`SpecSource`](nagent_agents::agents::SpecSource)
//!   implementation the `spec_write` chat tool dispatches through.

pub mod routes;
pub mod source;

use std::sync::Arc;

use crate::config::SpecsConfig;
use crate::reminders::hub::EventHub;
use crate::sandboxes::SandboxesState;

// The stage machine (documented free TEXT, like `blueprint_runs.source`):
//
//   spec_draft → spec_review → plan_draft → plan_review →
//   tasks_draft → tasks_review → tasked
//
// A reject from any `*_review` returns to the matching `*_draft`
// (revision loop). A section is only writable while its `*_draft`
// stage is open, which is what locks approved sections.
pub const STAGE_SPEC_DRAFT: &str = "spec_draft";
pub const STAGE_SPEC_REVIEW: &str = "spec_review";
pub const STAGE_PLAN_DRAFT: &str = "plan_draft";
pub const STAGE_PLAN_REVIEW: &str = "plan_review";
pub const STAGE_TASKS_DRAFT: &str = "tasks_draft";
pub const STAGE_TASKS_REVIEW: &str = "tasks_review";
pub const STAGE_TASKED: &str = "tasked";

/// Every stage value the machine recognises (the routes reject
/// anything else as a corrupt row).
pub const ALL_STAGES: &[&str] = &[
    STAGE_SPEC_DRAFT,
    STAGE_SPEC_REVIEW,
    STAGE_PLAN_DRAFT,
    STAGE_PLAN_REVIEW,
    STAGE_TASKS_DRAFT,
    STAGE_TASKS_REVIEW,
    STAGE_TASKED,
];

/// The target stage of a human **approve** at each gate; `None` when
/// the stage is not awaiting a decision.
pub fn gate_approve(stage: &str) -> Option<&'static str> {
    match stage {
        STAGE_SPEC_REVIEW => Some(STAGE_PLAN_DRAFT),
        STAGE_PLAN_REVIEW => Some(STAGE_TASKS_DRAFT),
        STAGE_TASKS_REVIEW => Some(STAGE_TASKED),
        _ => None,
    }
}

/// The target stage of a human **reject** (back to the matching draft
/// for revision — never terminal); `None` when the stage is not
/// awaiting a decision.
pub fn gate_reject(stage: &str) -> Option<&'static str> {
    match stage {
        STAGE_SPEC_REVIEW => Some(STAGE_SPEC_DRAFT),
        STAGE_PLAN_REVIEW => Some(STAGE_PLAN_DRAFT),
        STAGE_TASKS_REVIEW => Some(STAGE_TASKS_DRAFT),
        _ => None,
    }
}

/// The document section a `*_draft` stage opens (`spec` / `plan` /
/// `tasks`); `None` for review stages and `tasked` — writing an
/// approved or awaiting-review section is rejected (the lock).
pub fn open_section(stage: &str) -> Option<&'static str> {
    match stage {
        STAGE_SPEC_DRAFT => Some("spec"),
        STAGE_PLAN_DRAFT => Some("plan"),
        STAGE_TASKS_DRAFT => Some("tasks"),
        _ => None,
    }
}

/// The review stage a section's `request_review` transitions to.
pub fn review_stage(section: &str) -> Option<&'static str> {
    match section {
        "spec" => Some(STAGE_SPEC_REVIEW),
        "plan" => Some(STAGE_PLAN_REVIEW),
        "tasks" => Some(STAGE_TASKS_REVIEW),
        _ => None,
    }
}

/// Sub-state for the spec-first loop. `None` on `AppState` when
/// `[specs].enabled = false` or the sandboxes subsystem is off (the
/// documents live in session worktrees) — the `/api/specs*` routes
/// stay unmounted and the `spec_write` source stays unwired.
#[derive(Clone)]
pub struct SpecsState {
    pub store: nagent_db::Db,
    pub cfg: SpecsConfig,
    pub sb: SandboxesState,
    /// The reminders hub, for the best-effort `SpecStage` push (the
    /// gate card + the chat Plan-mode auto-switch). `None` when
    /// `[reminders].enabled = false` — the UI then refreshes on open.
    pub hub: Option<Arc<EventHub>>,
}

impl std::fmt::Debug for SpecsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpecsState")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

/// Build the specs state. Returns `None` when the subsystem is
/// disabled or the sandboxes state is absent.
pub fn build_specs_state(
    cfg: &SpecsConfig,
    store: nagent_db::Db,
    sb: Option<SandboxesState>,
    hub: Option<Arc<EventHub>>,
) -> Option<SpecsState> {
    if !cfg.enabled {
        return None;
    }
    let sb = sb?;
    Some(SpecsState {
        store,
        cfg: cfg.clone(),
        sb,
        hub,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_transitions_cover_the_machine() {
        // Approve chain.
        assert_eq!(gate_approve(STAGE_SPEC_REVIEW), Some(STAGE_PLAN_DRAFT));
        assert_eq!(gate_approve(STAGE_PLAN_REVIEW), Some(STAGE_TASKS_DRAFT));
        assert_eq!(gate_approve(STAGE_TASKS_REVIEW), Some(STAGE_TASKED));
        // Reject loops back to the matching draft.
        assert_eq!(gate_reject(STAGE_SPEC_REVIEW), Some(STAGE_SPEC_DRAFT));
        assert_eq!(gate_reject(STAGE_PLAN_REVIEW), Some(STAGE_PLAN_DRAFT));
        assert_eq!(gate_reject(STAGE_TASKS_REVIEW), Some(STAGE_TASKS_DRAFT));
        // Non-review stages have no open gate.
        for stage in [
            STAGE_SPEC_DRAFT,
            STAGE_PLAN_DRAFT,
            STAGE_TASKS_DRAFT,
            STAGE_TASKED,
        ] {
            assert_eq!(gate_approve(stage), None, "{stage}");
            assert_eq!(gate_reject(stage), None, "{stage}");
        }
    }

    #[test]
    fn only_draft_stages_open_a_section() {
        assert_eq!(open_section(STAGE_SPEC_DRAFT), Some("spec"));
        assert_eq!(open_section(STAGE_PLAN_DRAFT), Some("plan"));
        assert_eq!(open_section(STAGE_TASKS_DRAFT), Some("tasks"));
        assert_eq!(open_section(STAGE_SPEC_REVIEW), None);
        assert_eq!(open_section(STAGE_TASKED), None);
        assert_eq!(review_stage("spec"), Some(STAGE_SPEC_REVIEW));
        assert_eq!(review_stage("tasks"), Some(STAGE_TASKS_REVIEW));
        assert_eq!(review_stage("nope"), None);
    }
}

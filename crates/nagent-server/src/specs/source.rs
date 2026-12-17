//! The server-side [`SpecSource`] implementation the `spec_write` chat
//! tool dispatches through (plan 1797495944528, HL6).
//!
//! One governed write per call: resolve the session's OWN chat
//! worktree (W1), load or create the `specs` lifecycle row, validate
//! the section against the stage machine (only the section open at the
//! current `*_draft` stage accepts writes — approved sections are
//! locked), merge the section into `.nagent/specs/<id>.md` under the
//! worktree (confinement-checked; the path is server-built — the model
//! never supplies one), then — on `request_review` — CAS the stage to
//! the matching `*_review` gate and broadcast the `SpecStage` push.
//!
//! The write never commits and never pushes: the document lands in the
//! worktree's working tree and the human commits it (AGENTS.md §7
//! posture, plan §9-3).

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;

use nagent_agents::agents::{AgentError, SpecSource};

use crate::reminders::hub::ServerEvent;
use crate::sandboxes::chat_worktree;
use crate::specs::{STAGE_SPEC_DRAFT, SpecsState, open_section, review_stage};

/// Intake byte cap (16 KiB) — mirrors the plan's bounded intake.
pub const MAX_INTAKE_BYTES: usize = 16 * 1024;
/// Title byte cap (200 chars worst-case UTF-8 slack; the agent
/// pre-checks the char count).
pub const MAX_TITLE_BYTES: usize = 4 * 1024;

/// The document sections, in loop order, with their markdown headers.
const SECTION_HEADERS: [(&str, &str); 3] = [
    ("spec", "## Spec"),
    ("plan", "## Plan"),
    ("tasks", "## Tasks"),
];

pub struct SpecWriteService {
    state: SpecsState,
}

impl std::fmt::Debug for SpecWriteService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpecWriteService")
            .field("state", &self.state)
            .finish()
    }
}

impl SpecWriteService {
    pub fn new(state: SpecsState) -> Self {
        Self { state }
    }
}

fn internal(msg: impl Into<String>) -> AgentError {
    AgentError::AgentFailed(format!("spec_write: {}", msg.into()))
}

/// Bootstrap the session's chat worktree — the auto-create path of
/// `spec_write` (plan 1797495944528, HL6): the sandbox must be
/// writable and hold exactly one repo clone, and the worktree is
/// created from that clone with the same W1 service the
/// `local_git_worktree` tool and the sandbox routes use. A stale
/// binding or a missing directory is cleared best-effort first — this
/// branch is only reached when `resolve_worktree` just failed, so no
/// live worktree is touched.
async fn bootstrap_worktree(
    st: &SpecsState,
    user_id: Uuid,
    session_id: Uuid,
    sandbox_id: Uuid,
) -> Result<chat_worktree::ResolvedWorktree, AgentError> {
    let Some(resolved) = crate::sandboxes::resolve_sandbox(&st.sb, &st.store, user_id, sandbox_id)
        .await
        .map_err(|e| internal(format!("sandbox resolution: {e}")))?
    else {
        return Err(internal(
            "the session's sandbox root is missing on disk — re-check the sandbox in the \
             chat header (re-sync or re-create it), then retry",
        ));
    };
    if !resolved.write {
        return Err(internal(
            "the session's sandbox is read-only — the session worktree cannot be created; \
             enable writes for the sandbox, then retry",
        ));
    }
    let no_clones = || {
        internal(
            "this sandbox holds no repo clone yet — clone one from the Sandboxes tab, \
             then retry spec_write",
        )
    };
    let git_dir = resolved.root.join("git");
    let git_canon = match tokio::fs::canonicalize(&git_dir).await {
        Ok(c) if c.starts_with(&resolved.root) => c,
        _ => return Err(no_clones()),
    };
    let mut dests: Vec<String> = Vec::new();
    let mut entries = match tokio::fs::read_dir(&git_canon).await {
        Ok(rd) => rd,
        Err(_) => return Err(no_clones()),
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
        if is_dir
            && let Some(name) = entry.file_name().to_str()
            && !name.starts_with('.')
        {
            dests.push(name.to_string());
        }
    }
    dests.sort();
    let dest = match dests.len() {
        0 => return Err(no_clones()),
        1 => dests.into_iter().next().expect("exactly one dest"),
        n => {
            return Err(internal(format!(
                "the session's worktree must track exactly one repo, but this sandbox \
                 holds {n} ({}); create the worktree for the intended repo explicitly \
                 (Act-mode `local_git_worktree` or the Sandboxes tab), then retry",
                dests.join(", ")
            )));
        }
    };
    // Best-effort stale cleanup (a binding whose directory is gone, or
    // the reverse) before re-creating.
    let _ = chat_worktree::remove(&st.store, &st.sb, user_id, session_id, None).await;
    chat_worktree::create(&st.store, &st.sb, user_id, session_id, None, &dest, None)
        .await
        .map_err(|e| internal(format!("worktree creation: {e}")))?;
    chat_worktree::resolve_worktree(&st.store, &st.sb, user_id, session_id, None)
        .await
        .map_err(|e| internal(format!("session worktree: {e}")))
}

#[async_trait]
impl SpecSource for SpecWriteService {
    async fn write(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        spec_id: Option<Uuid>,
        title: &str,
        intake: Option<&str>,
        section: &str,
        body: &str,
        request_review: bool,
    ) -> Result<Value, AgentError> {
        let st = &self.state;
        let sessions = st.store.for_user(user_id).chat_sessions();

        // 1. Staged preflight — every failure names its own
        // remediation. A bare `resolve_worktree` error collapsed
        // "phantom session", "no sandbox", "no worktree" and "no
        // clone" into one misleading `chat session not found`.
        sessions.touch_and_verify(session_id).await.map_err(|_| {
            internal(
                "this chat session does not exist for the current user — the \
                     session id is stale; reload the page and retry",
            )
        })?;
        let sandbox_id = sessions
            .get_sandbox(&session_id.to_string())
            .await
            .map_err(|e| internal(format!("database: {e}")))?
            .ok_or_else(|| {
                internal(
                    "this chat session has no dev sandbox attached — the spec document \
                     lives in the session's worktree inside its sandbox; attach a \
                     sandbox with the chat-header picker, then retry",
                )
            })?;

        // 2. The session's own worktree — the document lives there.
        // When it does not exist yet, bootstrap it from the sandbox's
        // repo clone: Plan mode cannot run `local_git_worktree`
        // (Act-mode only), so without the auto-create the loop
        // deadlocked for every session that never had a worktree.
        let wt = match chat_worktree::resolve_worktree(&st.store, &st.sb, user_id, session_id, None)
            .await
        {
            Ok(wt) => wt,
            Err(chat_worktree::ChatWorktreeError::NotFound)
            | Err(chat_worktree::ChatWorktreeError::BadRequest(_)) => {
                bootstrap_worktree(st, user_id, session_id, sandbox_id).await?
            }
            Err(e) => return Err(internal(format!("session worktree: {e}"))),
        };
        if !wt.write {
            return Err(internal(
                "the session's sandbox is read-only — spec documents cannot be written; \
                 enable writes for the sandbox, then retry",
            ));
        }

        // 3. Load or create the lifecycle row.
        let scoped = st.store.for_user(user_id).specs();
        let row = match spec_id {
            Some(id) => {
                let row = scoped
                    .get_by_id(id)
                    .await
                    .map_err(|e| internal(format!("database: {e}")))?
                    .ok_or_else(|| internal(format!("spec `{id}` not found")))?;
                if row.session_id != Some(session_id) {
                    return Err(internal(
                        "this spec belongs to another chat session — start a new one",
                    ));
                }
                row
            }
            None => {
                let title = title.trim();
                if title.is_empty() {
                    return Err(AgentError::InvalidArguments(
                        "starting a spec requires a non-empty `title`".into(),
                    ));
                }
                if title.len() > MAX_TITLE_BYTES {
                    return Err(AgentError::InvalidArguments(format!(
                        "title too long (> {MAX_TITLE_BYTES} bytes) — keep it to a headline"
                    )));
                }
                let intake = intake
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::InvalidArguments(
                            "starting a spec requires `intake` — the original ask, verbatim"
                                .to_string(),
                        )
                    })?;
                if intake.len() > MAX_INTAKE_BYTES {
                    return Err(AgentError::InvalidArguments(format!(
                        "intake too long (> {MAX_INTAKE_BYTES} bytes) — summarise the ask"
                    )));
                }
                let count = scoped
                    .count()
                    .await
                    .map_err(|e| internal(format!("database: {e}")))?;
                if count >= st.cfg.max_specs_per_user {
                    return Err(internal(format!(
                        "spec limit reached ({} per user) — archive or delete an old spec first",
                        st.cfg.max_specs_per_user
                    )));
                }
                let id = Uuid::new_v4();
                scoped
                    .create(nagent_db::NewSpec {
                        id,
                        session_id: Some(session_id),
                        sandbox_id: Some(sandbox_id),
                        title: title.to_string(),
                        intake: intake.to_string(),
                        stage: STAGE_SPEC_DRAFT.to_string(),
                        spec_path: format!(".nagent/specs/{id}.md"),
                    })
                    .await
                    .map_err(|e| internal(format!("database: {e}")))?
            }
        };

        // 3. Stage machine: only the section open at the current
        // draft stage accepts writes (the approved-section lock).
        let Some(open) = open_section(&row.stage) else {
            return Err(internal(match row.stage.as_str() {
                s if s.ends_with("_review") => format!(
                    "the spec is awaiting a human decision at stage `{s}` — no section accepts \
                     writes until the gate is decided"
                ),
                "tasked" => "this spec is fully approved (tasked) — every section is locked".into(),
                other => format!("stage `{other}` accepts no writes"),
            }));
        };
        if open != section {
            return Err(AgentError::InvalidArguments(format!(
                "section `{section}` is not open at stage `{}` — the open section is `{open}`; \
                 approved sections are locked",
                row.stage
            )));
        }
        if body.len() > st.cfg.max_body_bytes {
            return Err(AgentError::InvalidArguments(format!(
                "body too large ({} > max {} bytes) — split the section or trim it",
                body.len(),
                st.cfg.max_body_bytes
            )));
        }

        // 4. Merge the section into the document under the worktree
        // (server-built path; the directory is confinement-checked).
        let dir = wt.wt.join(".nagent").join("specs");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| internal(format!("cannot create the specs directory: {e}")))?;
        let dir_canon = tokio::fs::canonicalize(&dir)
            .await
            .map_err(|e| internal(format!("cannot resolve the specs directory: {e}")))?;
        if !dir_canon.starts_with(&wt.wt) {
            return Err(internal(
                "the specs directory escaped the session worktree — refusing to write",
            ));
        }
        let file = dir_canon.join(format!("{}.md", row.id));
        let existing = match tokio::fs::read_to_string(&file).await {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(internal(format!("cannot read the document: {e}"))),
        };
        let merged = merge_section(existing.as_deref(), &row.title, section, body);
        tokio::fs::write(&file, merged)
            .await
            .map_err(|e| internal(format!("cannot write the document: {e}")))?;

        // 5. Review request → CAS the draft stage to the gate.
        let mut stage = row.stage.clone();
        let mut review_opened = false;
        if request_review {
            let target = review_stage(section)
                .ok_or_else(|| AgentError::InvalidArguments("unknown section".into()))?;
            let moved = scoped
                .transition(row.id, &[&row.stage], target)
                .await
                .map_err(|e| internal(format!("database: {e}")))?;
            if !moved {
                return Err(internal(format!(
                    "the stage changed concurrently (was `{}`) — reload the spec before \
                     requesting review",
                    row.stage
                )));
            }
            stage = target.to_string();
            review_opened = true;
        }

        // 6. Best-effort push (the gate card + the Plan-mode switch);
        // the durable record is the row.
        if let Some(hub) = &st.hub {
            hub.broadcast(
                user_id,
                &ServerEvent::SpecStage {
                    spec_id: row.id,
                    session_id,
                    stage: stage.clone(),
                    title: row.title.clone(),
                },
            );
        }

        Ok(json!({
            "ok": true,
            "spec_id": row.id.to_string(),
            "title": row.title,
            "stage": stage,
            "path": row.spec_path,
            "review_opened": review_opened,
            "message": if review_opened {
                "review gate opened — the human decides next; do not write further sections until the stage moves"
            } else {
                "section written — set request_review when it is ready for the human gate"
            },
        }))
    }
}

/// Rebuild the whole document with `section` replaced: the `# title`
/// header from the row (titles are immutable in v1), then the three
/// sections in loop order — the target takes `body`, the others keep
/// their current content (empty when the document did not exist or
/// lacked the header). Empty sections render as a bare header (no
/// stray blank lines), so repeated merges stay byte-stable.
fn merge_section(existing: Option<&str>, title: &str, section: &str, body: &str) -> String {
    let mut out = format!("# {title}\n");
    for (key, header) in SECTION_HEADERS {
        out.push('\n');
        out.push_str(header);
        let content = if key == section {
            body.trim().to_string()
        } else {
            existing
                .and_then(|doc| extract_section(doc, key))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };
        if content.is_empty() {
            out.push('\n');
        } else {
            out.push_str("\n\n");
            out.push_str(&content);
            out.push('\n');
        }
    }
    out
}

/// The content between the section's header and the next CANONICAL
/// header (or EOF). `None` when the document lacks the header.
///
/// Only the three canonical headers (`## Spec` / `## Plan` /
/// `## Tasks`) end a section — arbitrary `## …` headings inside a
/// body (the model's own markdown structure) are content and survive
/// the merge. A body containing a literal canonical header line would
/// truncate at that line; the gate review is the control point for
/// that (documented v1 limitation).
fn extract_section(doc: &str, section: &str) -> Option<String> {
    let header = SECTION_HEADERS
        .iter()
        .find(|(k, _)| *k == section)
        .map(|(_, h)| *h)?;
    let is_boundary = |line: &str| SECTION_HEADERS.iter().any(|(_, h)| line.trim_end() == *h);
    let mut in_section = false;
    let mut out: Vec<&str> = Vec::new();
    for line in doc.lines() {
        if line.trim_end() == header {
            in_section = true;
            continue;
        }
        if in_section && is_boundary(line) {
            break;
        }
        if in_section {
            out.push(line);
        }
    }
    in_section.then(|| out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_creates_a_full_document_from_nothing() {
        let doc = merge_section(None, "CSV export", "spec", "## goals\n- export");
        assert!(doc.starts_with("# CSV export\n"));
        assert!(doc.contains("## Spec\n\n## goals\n- export"));
        assert!(doc.contains("## Plan\n\n## Tasks\n"));
    }

    #[test]
    fn merge_replaces_only_the_target_section() {
        let doc = merge_section(None, "T", "spec", "first draft");
        let doc = merge_section(Some(&doc), "T", "plan", "the plan");
        let doc = merge_section(Some(&doc), "T", "tasks", "- [ ] task one");
        assert!(doc.contains("## Spec\n\nfirst draft"));
        assert!(doc.contains("## Plan\n\nthe plan"));
        assert!(doc.contains("## Tasks\n\n- [ ] task one"));
        // Re-writing the spec keeps plan + tasks.
        let doc = merge_section(Some(&doc), "T", "spec", "second draft");
        assert!(doc.contains("## Spec\n\nsecond draft"));
        assert!(doc.contains("## Plan\n\nthe plan"));
        assert!(doc.contains("## Tasks\n\n- [ ] task one"));
        assert!(!doc.contains("first draft"));
    }

    #[test]
    fn merge_stops_a_section_at_the_next_header() {
        let doc = "## Spec\n\nreal spec\n\n## Plan\n\nplan content\n";
        assert_eq!(extract_section(doc, "spec").unwrap().trim(), "real spec");
        assert_eq!(extract_section(doc, "plan").unwrap().trim(), "plan content");
        assert!(extract_section(doc, "tasks").is_none());
    }

    #[test]
    fn merge_keeps_non_canonical_headings_inside_a_body() {
        // The model's own `## goals`-style headings are body content:
        // only the three canonical headers end a section.
        let doc = merge_section(None, "T", "spec", "## goals\n- export\n\n## notes\n- x");
        let doc = merge_section(Some(&doc), "T", "plan", "the plan");
        assert!(doc.contains("## goals\n- export\n\n## notes\n- x"), "{doc}");
        assert!(doc.contains("## Plan\n\nthe plan"), "{doc}");
        assert_eq!(
            extract_section(&doc, "spec").unwrap().trim(),
            "## goals\n- export\n\n## notes\n- x"
        );
    }

    #[test]
    fn extract_stops_at_a_canonical_header_inside_a_body() {
        // Documented v1 limitation: a body containing a literal
        // canonical header line truncates there.
        let doc = "## Spec\n\nbody\n\n## Plan\ninner\n\n## Tasks\n\nt\n";
        assert_eq!(extract_section(doc, "spec").unwrap().trim(), "body");
    }
}

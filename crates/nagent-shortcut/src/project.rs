//! JSON projections from raw Shortcut API payloads to the shapes
//! consumed by the LLM chat tools (`project_story`, `label_names`,
//! …) and by the dashboard UI (`project_story_detail`,
//! `label_objects`, `project_comment`).
//!
//! The projections are deliberately lossy on purpose: they pick
//! the fields the consumers actually render and drop the rest, so
//! a change in the upstream schema does not ripple into every
//! caller.

use serde_json::{Value, json};

/// Project one Shortcut story object into the LLM-facing row.
/// Used by the list / search tools; `shortcut_get_story` adds the
/// capped description and comments, and the dashboard detail uses
/// [`project_story_detail`].
pub fn project_story(s: &Value) -> Value {
    json!({
        "id": s.get("id"),
        "name": s.get("name"),
        "story_type": s.get("story_type"),
        "workflow_state_id": s.get("workflow_state_id"),
        "project_id": s.get("project_id"),
        "epic_id": s.get("epic_id"),
        "iteration_id": s.get("iteration_id"),
        "estimate": s.get("estimate"),
        "labels": label_names(s),
        "owner_ids": s.get("owner_ids"),
        "requested_by_id": s.get("requested_by_id"),
        "deadline": s.get("deadline"),
        "archived": s.get("archived"),
        "created_at": s.get("created_at"),
        "updated_at": s.get("updated_at"),
        "app_url": s.get("app_url"),
    })
}

/// Project one Shortcut story object into the dashboard detail
/// row: everything [`project_story`] keeps, plus the **full**
/// description and the label objects (name + color) so the UI
/// can render badges.
pub fn project_story_detail(s: &Value) -> Value {
    let mut p = project_story(s);
    p["description"] = s.get("description").cloned().unwrap_or(Value::Null);
    p["labels"] = Value::Array(label_objects(s));
    p
}

/// Every pull-request URL attached to a story: collected from the
/// top-level `pull_requests[]` (defensive — some API revisions expose
/// it directly) and from `branches[].pull_requests[]` (the canonical
/// location: each branch carries the PRs linked to it, usually one).
/// Each entry's `url` is the VCS pull-request URL
/// (`https://github.com/<owner>/<repo>/pull/<n>` for GitHub).
pub fn story_pull_request_urls(s: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |u: &str, out: &mut Vec<String>| {
        if !out.iter().any(|e| e == u) {
            out.push(u.to_string());
        }
    };
    // Canonical location first: branches[].pull_requests[].
    if let Some(branches) = s.get("branches").and_then(|v| v.as_array()) {
        for br in branches {
            if let Some(prs) = br.get("pull_requests").and_then(|v| v.as_array()) {
                for pr in prs {
                    if let Some(u) = pr.get("url").and_then(|u| u.as_str()) {
                        push(u, &mut out);
                    }
                }
            }
        }
    }
    // Defensive: a top-level pull_requests[] (some API revisions).
    if let Some(arr) = s.get("pull_requests").and_then(|v| v.as_array()) {
        for pr in arr {
            if let Some(u) = pr.get("url").and_then(|u| u.as_str()) {
                push(u, &mut out);
            }
        }
    }
    out
}

/// Project one Shortcut story object into the link-check shape: the
/// identity fields the dashboard badge needs plus the attached PR
/// URLs, so the caller can verify whether a given GitHub PR is in the
/// story (see `nagent_github::url_matches_pr` on the server side).
pub fn project_story_link(s: &Value) -> Value {
    json!({
        "id": s.get("id"),
        "name": s.get("name"),
        "app_url": s.get("app_url"),
        "pull_request_urls": story_pull_request_urls(s),
    })
}

/// Project one Shortcut story comment into the dashboard row.
/// The text is returned in full (the dashboard renders it as
/// markdown); the LLM tools cap it separately via
/// [`crate::truncate`].
pub fn project_comment(c: &Value) -> Value {
    json!({
        "id": c.get("id"),
        "author_id": c.get("author_id"),
        "text": c.get("text"),
        "created_at": c.get("created_at"),
        "updated_at": c.get("updated_at"),
    })
}

/// Extract the label names from a Shortcut `labels` array.
pub fn label_names(v: &Value) -> Vec<Value> {
    v.get("labels")
        .and_then(|l| l.as_array())
        .map(|arr| arr.iter().filter_map(|l| l.get("name").cloned()).collect())
        .unwrap_or_default()
}

/// Extract the full label objects (`name`, `color`) from a
/// Shortcut `labels` array, for UI badges.
pub fn label_objects(v: &Value) -> Vec<Value> {
    v.get("labels")
        .and_then(|l| l.as_array())
        .map(|arr| {
            arr.iter()
                .map(|l| {
                    json!({
                        "id": l.get("id"),
                        "name": l.get("name"),
                        "color": l.get("color"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Normalise a handle for comparison: trim, strip a leading `@`,
/// lowercase.
fn normalize_handle(s: &str) -> String {
    s.trim().trim_start_matches('@').to_lowercase()
}

/// Pick the token's member out of a `GET /members` response. The v3
/// API has no `/members/me` route — that path falls through to
/// `/members/{member-public-id}`, whose spec requires a UUID — so the
/// list route plus a handle match is the supported resolution. With a
/// `handle`, matches `profile.mention_name` first, then
/// `profile.name`, then `profile.email_address` (case-insensitive,
/// `@`-tolerant). Without a handle, only a single-member list is
/// unambiguous. Accepts either a member array or a single member
/// object so callers survive minor API drift. Shared by the
/// `shortcut_me` agent and the server-side setup probe.
pub fn find_member<'a>(parsed: &'a Value, handle: Option<&str>) -> Option<&'a Value> {
    let members: Vec<&Value> = match parsed.as_array() {
        Some(arr) => arr.iter().collect(),
        None => vec![parsed],
    };
    match handle.map(normalize_handle).filter(|h| !h.is_empty()) {
        Some(h) => members.iter().copied().find(|m| {
            let profile = m.get("profile").unwrap_or(*m);
            ["mention_name", "name", "email_address"].iter().any(|f| {
                profile
                    .get(*f)
                    .and_then(|v| v.as_str())
                    .is_some_and(|v| normalize_handle(v) == h)
            })
        }),
        None => {
            if members.len() == 1 {
                members.first().copied()
            } else {
                None
            }
        }
    }
}

/// Extract `mention_name` from a Shortcut member object. The v3
/// member nests it under `profile`; a top-level field is accepted
/// as a fallback so the projection survives minor API drift.
pub fn mention_name_of(v: &Value) -> Value {
    v.get("profile")
        .and_then(|p| p.get("mention_name"))
        .or_else(|| v.get("mention_name"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Extract `name` from a Shortcut member object (same nesting
/// as [`mention_name_of`]).
pub fn name_of_member(v: &Value) -> Value {
    v.get("profile")
        .and_then(|p| p.get("name"))
        .or_else(|| v.get("name"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Project one Shortcut group object (`GET /groups`) into the LLM /
/// UI-facing row. The `id` is the UUID used as `group_id` when
/// creating a story; `mention_name` is the handle used in
/// `team:<mention>` search operators. `icon_url` (from
/// `display_icon.url`) and `color_key` feed the group dropdown's
/// icon in the integrations UI.
pub fn project_team(t: &Value) -> Value {
    json!({
        "id": t.get("id"),
        "name": t.get("name"),
        "mention_name": t.get("mention_name"),
        "description": t.get("description"),
        "archived": t.get("archived"),
        "workflow_ids": t.get("workflow_ids"),
        "app_url": t.get("app_url"),
        "icon_url": t.get("display_icon").and_then(|d| d.get("url")),
        "color_key": t.get("color_key"),
    })
}

/// Project one workflow (`GET /workflows`) into the UI-facing row
/// for the "Default workflow" picker: numeric `id` + `name` +
/// how many states it has.
pub fn project_workflow(w: &Value) -> Value {
    let state_count = w
        .get("states")
        .and_then(|s| s.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    json!({
        "id": w.get("id"),
        "name": w.get("name"),
        "state_count": state_count,
    })
}

/// Project one state of a workflow (`GET /workflows` → `states[]`)
/// into the UI-facing row for the "Default workflow state" picker.
/// `workflow_id` / `workflow_name` say which workflow the state
/// belongs to; the numeric `id` is what `POST /stories` expects as
/// `workflow_state_id`. `category` is `unstarted` / `started` /
/// `done`.
pub fn project_workflow_state(workflow: &Value, s: &Value) -> Value {
    json!({
        "id": s.get("id"),
        "name": s.get("name"),
        "category": s.get("category"),
        "type": s.get("type"),
        "position": s.get("position"),
        "workflow_id": workflow.get("id"),
        "workflow_name": workflow.get("name"),
    })
}

/// Project one Shortcut project object (`GET /projects`) into the
/// UI-facing row for the "Default project" picker. `team_id` is the
/// owning team (space) UUID — older API revisions named the field
/// `group_id`, so both keys are read. Numeric `id` is what
/// `POST /stories` expects as `project_id`.
pub fn project_project(p: &Value) -> Value {
    json!({
        "id": p.get("id"),
        "name": p.get("name"),
        "team_id": p.get("team_id").or_else(|| p.get("group_id")),
        "description": p.get("description"),
        "archived": p.get("archived"),
        "app_url": p.get("app_url"),
    })
}

/// Match a team by UUID, `name`, or `mention_name`
/// (case-insensitive, `@`-tolerant for the mention name). Returns
/// the raw team object when found.
pub fn find_team<'a>(teams: &'a Value, query: &str) -> Option<&'a Value> {
    let q = normalize_handle(query);
    if q.is_empty() {
        return None;
    }
    let arr = teams.as_array()?;
    arr.iter().find(|t| {
        t.get("id").and_then(|v| v.as_str()).is_some_and(|id| {
            // UUIDs are case-insensitive hex+dash; compare lowered.
            id.to_lowercase() == q
        }) || t
            .get("name")
            .and_then(|v| v.as_str())
            .is_some_and(|n| n.to_lowercase() == q)
            || t.get("mention_name")
                .and_then(|v| v.as_str())
                .is_some_and(|m| normalize_handle(m) == q)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_story_picks_llm_fields() {
        let raw = json!({
            "id": 123,
            "name": "Fix login",
            "story_type": "bug",
            "workflow_state_id": 500000001,
            "epic_id": 7,
            "iteration_id": null,
            "estimate": 3,
            "labels": [{"name": "backend"}],
            "description": "long body — dropped from the list projection",
            "app_url": "https://app.shortcut.com/ws/story/123"
        });
        let p = project_story(&raw);
        assert_eq!(p["id"], 123);
        assert_eq!(p["story_type"], "bug");
        assert_eq!(p["labels"], json!(["backend"]));
        assert!(p.get("description").is_none());
    }

    #[test]
    fn project_story_detail_keeps_description_and_label_objects() {
        let raw = json!({
            "id": 123,
            "name": "Fix login",
            "labels": [{"id": 9, "name": "backend", "color": "#ff0000"}],
            "description": "full **markdown** body",
        });
        let p = project_story_detail(&raw);
        assert_eq!(p["description"], json!("full **markdown** body"));
        assert_eq!(p["labels"][0]["name"], json!("backend"));
        assert_eq!(p["labels"][0]["color"], json!("#ff0000"));
    }

    #[test]
    fn project_comment_keeps_full_text() {
        let c =
            json!({"id": 5, "author_id": "uuid", "text": "looks good", "created_at": "2026-01-01"});
        let p = project_comment(&c);
        assert_eq!(p["text"], json!("looks good"));
    }

    #[test]
    fn story_pull_request_urls_collects_branch_and_top_level_prs() {
        let raw = json!({
            "id": 123,
            "branches": [
                {"name": "sc-123-fix", "pull_requests": [
                    {"id": 9001, "url": "https://github.com/octo/hello/pull/7", "title": "Fix"}
                ]},
                {"name": "other", "pull_requests": [
                    {"id": 9002, "url": "https://github.com/octo/hello/pull/8"}
                ]},
            ],
            "pull_requests": [
                {"url": "https://github.com/octo/hello/pull/7"},
                {"url": "https://gitlab.com/x/y/-/merge_requests/3"}
            ],
        });
        let urls = story_pull_request_urls(&raw);
        assert_eq!(
            urls,
            vec![
                "https://github.com/octo/hello/pull/7".to_string(),
                "https://github.com/octo/hello/pull/8".to_string(),
                "https://gitlab.com/x/y/-/merge_requests/3".to_string(),
            ]
        );
        // Missing sections degrade to an empty list.
        assert!(story_pull_request_urls(&json!({"id": 1})).is_empty());
    }

    #[test]
    fn project_story_link_keeps_identity_and_pr_urls() {
        let raw = json!({
            "id": 123,
            "name": "Fix login",
            "app_url": "https://app.shortcut.com/ws/story/123",
            "branches": [{"pull_requests": [{"url": "https://github.com/o/r/pull/7"}]}],
        });
        let p = project_story_link(&raw);
        assert_eq!(p["id"], 123);
        assert_eq!(p["name"], "Fix login");
        assert_eq!(p["app_url"], "https://app.shortcut.com/ws/story/123");
        assert_eq!(
            p["pull_request_urls"],
            json!(["https://github.com/o/r/pull/7"])
        );
    }

    #[test]
    fn mention_name_reads_profile_with_fallback() {
        assert_eq!(
            mention_name_of(&json!({"profile": {"mention_name": "jane"}})),
            json!("jane")
        );
        assert_eq!(
            mention_name_of(&json!({"mention_name": "jane"})),
            json!("jane")
        );
        assert_eq!(mention_name_of(&json!({})), Value::Null);
    }

    #[test]
    fn find_member_matches_mention_name_case_insensitive() {
        let members = json!([
            {"profile": {"mention_name": "jane", "name": "Jane Doe"}},
            {"profile": {"mention_name": "john", "name": "John Roe"}},
        ]);
        let m = find_member(&members, Some("@JANE")).unwrap();
        assert_eq!(mention_name_of(m), json!("jane"));
        assert!(find_member(&members, Some("nobody")).is_none());
        // No handle + multi-member list is ambiguous.
        assert!(find_member(&members, None).is_none());
        let single = json!([{"profile": {"mention_name": "solo"}}]);
        assert!(find_member(&single, None).is_some());
    }
}

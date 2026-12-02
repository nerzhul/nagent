//! Parsing and resolution of the per-user Shortcut **defaults**
//! vault fields (`default_team`, `default_workflow`,
//! `default_workflow_state`, `username`, `language`,
//! `story_templates`).
//!
//! These helpers are deliberately pure: they take the decrypted
//! vault text (or a raw API payload) and return plain data, so both
//! consumers share one implementation:
//!
//! - `nagent-agents` (`shortcut_create_story`) reads the fields
//!   through `UserContext::secret` and hands the plaintext here;
//! - `nagent-server` (`GET /api/integrations/shortcut/defaults`)
//!   reads the fields from the vault itself and hands the plaintext
//!   here, so the PR dashboard's "Stories" button can embed the
//!   resolved values in its chat prompt.
//!
//! No credential is ever involved: these functions only see the
//! non-secret preference fields (AGENTS.md §6).

use serde_json::Value;

use crate::project::{find_member, mention_name_of, name_of_member};

/// Parsed `default_team` vault field: `{"id": "<team-uuid>",
/// "name": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultTeam {
    /// Team (group) UUID — sent as `group_id` on `POST /stories`.
    pub id: String,
    /// Human-readable team name, surfaced next to the id so chat
    /// prompts and approval cards read nicely.
    pub name: String,
}

/// Parsed `default_workflow` vault field: `{"id": <workflow-id>,
/// "name": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultWorkflow {
    /// Numeric workflow id from `GET /workflows`.
    pub id: u64,
    pub name: String,
}

/// Parsed `default_workflow_state` vault field (or derived from a
/// workflow): `{"id": <state-id>, "name": "…", "category": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultWorkflowState {
    /// Numeric workflow state id — sent as `workflow_state_id`.
    pub id: u64,
    pub name: String,
    pub category: String,
}

/// The caller's own member, resolved from the saved `username`
/// against `GET /members`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerMember {
    /// Member UUID — sent inside `owner_ids` on `POST /stories`.
    pub id: String,
    pub mention_name: String,
    pub name: String,
}

/// Blank / whitespace-only vault text means "not saved".
fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// Parse the saved `default_team` field. `Ok(None)` when blank,
/// `Err(msg)` when the JSON is present but malformed (the message
/// is meant for the LLM / UI and points at the settings screen).
pub fn parse_default_team(text: &str) -> Result<Option<DefaultTeam>, String> {
    if is_blank(text) {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|e| format!("the saved `default_team` field is not valid JSON ({e})"))?;
    let id = parsed
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "the saved `default_team` field must be a JSON object with a non-empty `id` \
             (the team UUID)"
                .to_string()
        })?;
    let name = parsed
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Some(DefaultTeam {
        id: id.to_string(),
        name,
    }))
}

/// Parse the saved `default_workflow` field. `Ok(None)` when blank.
pub fn parse_default_workflow(text: &str) -> Result<Option<DefaultWorkflow>, String> {
    if is_blank(text) {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|e| format!("the saved `default_workflow` field is not valid JSON ({e})"))?;
    let id = parsed
        .get("id")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            "the saved `default_workflow` field must be a JSON object with a \
             positive-integer `id` (the numeric workflow id)"
                .to_string()
        })?;
    let name = parsed
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Some(DefaultWorkflow { id, name }))
}

/// Parse the saved `default_workflow_state` field. `Ok(None)` when
/// blank.
pub fn parse_default_workflow_state(text: &str) -> Result<Option<DefaultWorkflowState>, String> {
    if is_blank(text) {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|e| format!("the saved `default_workflow_state` field is not valid JSON ({e})"))?;
    let id = parsed
        .get("id")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            "the saved `default_workflow_state` field must be a JSON object with a \
             positive-integer `id` (the numeric workflow state id)"
                .to_string()
        })?;
    let name = parsed
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let category = parsed
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Some(DefaultWorkflowState { id, name, category }))
}

/// Derive the default workflow state of a workflow from a raw
/// `GET /workflows` payload: the first `unstarted` state by
/// `position` (what the Shortcut UI treats as the initial column).
/// `None` when the workflow is unknown or has no unstarted state.
pub fn first_unstarted_state(workflows: &Value, workflow_id: u64) -> Option<DefaultWorkflowState> {
    let workflow = workflows
        .as_array()?
        .iter()
        .find(|w| w.get("id").and_then(|v| v.as_u64()) == Some(workflow_id))?;
    let mut states: Vec<&Value> = workflow
        .get("states")
        .and_then(|s| s.as_array())?
        .iter()
        .filter(|s| {
            s.get("category").and_then(|v| v.as_str()) == Some("unstarted")
                || s.get("type").and_then(|v| v.as_str()) == Some("unstarted")
        })
        .collect();
    states.sort_by_key(|s| {
        s.get("position")
            .and_then(|v| v.as_u64())
            .unwrap_or(u64::MAX)
    });
    let first = states.first()?;
    Some(DefaultWorkflowState {
        id: first.get("id").and_then(|v| v.as_u64())?,
        name: first
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        category: first
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

/// Resolve the caller's member from a raw `GET /members` payload
/// and the saved mention name (`username` vault field). `None` when
/// no username is saved or no member matches.
pub fn resolve_owner(members: &Value, username: &str) -> Option<OwnerMember> {
    let member = find_member(members, Some(username))?;
    Some(OwnerMember {
        id: member.get("id").and_then(|v| v.as_str())?.to_string(),
        mention_name: mention_name_of(member).as_str().unwrap_or("").to_string(),
        name: name_of_member(member).as_str().unwrap_or("").to_string(),
    })
}

/// Parse the saved `story_templates` field (a JSON array of saved
/// story shortcuts). `Ok(vec![])` when blank.
pub fn parse_templates(text: &str) -> Result<Vec<Value>, String> {
    if is_blank(text) {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|e| format!("the saved `story_templates` field is not valid JSON ({e})"))?;
    match parsed {
        Value::Array(arr) => Ok(arr),
        _ => Err("the saved `story_templates` field must be a JSON array".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_default_team_reads_id_and_name() {
        let t = parse_default_team(r#"{"id":"abc-uuid","name":"Engineering"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(
            t,
            DefaultTeam {
                id: "abc-uuid".into(),
                name: "Engineering".into()
            }
        );
    }

    #[test]
    fn parse_default_team_blank_is_none_and_bad_json_or_id_is_err() {
        assert!(parse_default_team("   ").unwrap().is_none());
        assert!(parse_default_team("not json").is_err());
        assert!(parse_default_team(r#"{"name":"No id"}"#).is_err());
        assert!(parse_default_team(r#"{"id":"  "}"#).is_err());
    }

    #[test]
    fn parse_default_workflow_state_reads_id_name_category() {
        let s = parse_default_workflow_state(
            r#"{"id":500000002,"name":"Ready for Dev","category":"unstarted"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            s,
            DefaultWorkflowState {
                id: 500000002,
                name: "Ready for Dev".into(),
                category: "unstarted".into()
            }
        );
    }

    #[test]
    fn parse_default_workflow_state_rejects_bad_id() {
        assert!(parse_default_workflow_state(r#"{"id":0}"#).is_err());
        assert!(parse_default_workflow_state(r#"{"id":"42"}"#).is_err());
        assert!(parse_default_workflow_state("nope").is_err());
        assert!(parse_default_workflow_state("").unwrap().is_none());
    }

    #[test]
    fn parse_default_workflow_reads_id_and_name() {
        let w = parse_default_workflow(r#"{"id":500000002,"name":"Design"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(
            w,
            DefaultWorkflow {
                id: 500000002,
                name: "Design".into()
            }
        );
        assert!(parse_default_workflow(r#"{"id":-3}"#).is_err());
        assert!(parse_default_workflow("  ").unwrap().is_none());
    }

    #[test]
    fn first_unstarted_state_picks_lowest_position() {
        let workflows = json!([{
            "id": 7,
            "name": "Engineering",
            "states": [
                {"id": 3, "name": "Done", "category": "done", "position": 3},
                {"id": 2, "name": "Backlog", "category": "unstarted", "position": 2},
                {"id": 1, "name": "Triage", "category": "unstarted", "position": 1},
            ]
        }]);
        let s = first_unstarted_state(&workflows, 7).unwrap();
        assert_eq!(s.id, 1);
        assert_eq!(s.name, "Triage");
        assert_eq!(s.category, "unstarted");
        assert!(first_unstarted_state(&workflows, 999).is_none());
        assert!(first_unstarted_state(&json!([]), 7).is_none());
    }

    #[test]
    fn resolve_owner_matches_mention_name() {
        let members = json!([{
            "id": "member-uuid",
            "profile": {"mention_name": "jane", "name": "Jane Doe"}
        }]);
        let o = resolve_owner(&members, "@Jane").unwrap();
        assert_eq!(o.id, "member-uuid");
        assert_eq!(o.mention_name, "jane");
        assert_eq!(o.name, "Jane Doe");
        assert!(resolve_owner(&members, "nobody").is_none());
    }

    #[test]
    fn parse_templates_reads_array_and_rejects_non_array() {
        let t = parse_templates(r#"[{"name":"Bug"}]"#).unwrap();
        assert_eq!(t.len(), 1);
        assert!(parse_templates("").unwrap().is_empty());
        assert!(parse_templates(r#"{"name":"not an array"}"#).is_err());
        assert!(parse_templates("nope").is_err());
    }
}

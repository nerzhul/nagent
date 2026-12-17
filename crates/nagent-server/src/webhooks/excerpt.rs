//! Bounded, whitelisted event-excerpt extraction (plan 1797490828000,
//! P1-4 consolidated §2.6 item 1, migration 0046).
//!
//! The webhook receiver persists one row per verified delivery but
//! never the raw payload (AGENTS.md §6). To let the drain launch a
//! *useful* run, the receiver extracts a small JSON **excerpt** of the
//! event's structured facts — the keys a blueprint needs (action, PR /
//! issue number, head sha, sender login, …) — and stores it in
//! `webhook_events.event_summary`.
//!
//! Hard rules (all fail-safe):
//!
//! - **Whitelist, never free text.** Bodies, commit messages, comment
//!   contents and descriptions are never excerpted. The excerpt only
//!   carries identifiers; the run's blueprint re-fetches authoritative
//!   content through its own API tool nodes (capped, allow-listed,
//!   fenced).
//! - **Bounded + sanitised.** Every string is control-character-stripped
//!   and length-capped; logins are validated against the GitHub charset,
//!   shas against hex. A value that does not fit is **dropped** (key
//!   omitted), never truncated into garbage.
//! - **Total cap.** The serialised excerpt is dropped entirely above
//!   [`MAX_EXCERPT_BYTES`].
//! - **Unknown event → `None`.** The event still drains; only a binding
//!   match can use it, and an empty excerpt is fail-soft downstream
//!   (`input.webhook_event` emits `{}`).

use serde_json::{Map, Value, json};

/// Hard cap on the serialised excerpt (bytes). The whitelist fields are
/// small; exceeding this means a payload anomaly, so the excerpt is
/// dropped rather than stored oversized.
pub const MAX_EXCERPT_BYTES: usize = 2048;

/// Extract the bounded excerpt for one event. Returns the serialised
/// JSON object, or `None` when the event is unknown / carries no
/// whitelisted fact / would exceed the total cap.
pub fn extract_excerpt(event: &str, payload: &Value) -> Option<String> {
    let mut m: Map<String, Value> = Map::new();
    match event {
        "pull_request" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_u64(payload, &["number"], &mut m, "number");
            copy_bool(payload, &["pull_request", "draft"], &mut m, "draft");
            copy_bool(payload, &["pull_request", "merged"], &mut m, "merged");
            copy_sha(
                payload,
                &["pull_request", "head", "sha"],
                &mut m,
                "head_sha",
            );
            copy_str(
                payload,
                &["pull_request", "head", "ref"],
                &mut m,
                "head_ref",
                200,
            );
            copy_str(
                payload,
                &["pull_request", "base", "ref"],
                &mut m,
                "base_ref",
                200,
            );
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        "issues" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_u64(payload, &["issue", "number"], &mut m, "number");
            copy_str(payload, &["issue", "state"], &mut m, "state", 32);
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        "issue_comment" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_u64(payload, &["issue", "number"], &mut m, "number");
            copy_u64(payload, &["comment", "id"], &mut m, "comment_id");
        }
        "push" => {
            copy_str(payload, &["ref"], &mut m, "ref", 200);
            copy_sha(payload, &["before"], &mut m, "before");
            copy_sha(payload, &["after"], &mut m, "after");
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        "check_run" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_str(payload, &["check_run", "name"], &mut m, "name", 128);
            copy_str(payload, &["check_run", "status"], &mut m, "status", 32);
            copy_str(
                payload,
                &["check_run", "conclusion"],
                &mut m,
                "conclusion",
                32,
            );
            copy_sha(payload, &["check_run", "head_sha"], &mut m, "head_sha");
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        "check_suite" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_str(payload, &["check_suite", "status"], &mut m, "status", 32);
            copy_str(
                payload,
                &["check_suite", "conclusion"],
                &mut m,
                "conclusion",
                32,
            );
            copy_sha(payload, &["check_suite", "head_sha"], &mut m, "head_sha");
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        "workflow_run" => {
            copy_str(payload, &["action"], &mut m, "action", 64);
            copy_str(payload, &["workflow_run", "name"], &mut m, "name", 128);
            copy_str(payload, &["workflow_run", "status"], &mut m, "status", 32);
            copy_str(
                payload,
                &["workflow_run", "conclusion"],
                &mut m,
                "conclusion",
                32,
            );
            copy_sha(payload, &["workflow_run", "head_sha"], &mut m, "head_sha");
            copy_login(payload, &["sender", "login"], &mut m, "sender");
        }
        _ => return None,
    }
    if m.is_empty() {
        return None;
    }
    let s = Value::Object(m).to_string();
    if s.len() > MAX_EXCERPT_BYTES {
        return None;
    }
    Some(s)
}

/// The PR number an excerpt carries, when it is one (the `input.github_pr`
/// override reads it). `None` for events without a PR number.
pub fn excerpt_pr_number(excerpt: Option<&str>) -> Option<u64> {
    let raw = excerpt?;
    let v: Value = serde_json::from_str(raw).ok()?;
    v.get("number").and_then(Value::as_u64)
}

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

fn copy_str(payload: &Value, path: &[&str], out: &mut Map<String, Value>, key: &str, max: usize) {
    if let Some(Value::String(s)) = get(payload, path) {
        let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
        if !cleaned.is_empty() && cleaned.chars().count() <= max {
            out.insert(key.to_string(), json!(cleaned));
        }
    }
}

fn copy_u64(payload: &Value, path: &[&str], out: &mut Map<String, Value>, key: &str) {
    if let Some(Some(n)) = get(payload, path).map(Value::as_u64) {
        out.insert(key.to_string(), json!(n));
    }
}

fn copy_bool(payload: &Value, path: &[&str], out: &mut Map<String, Value>, key: &str) {
    if let Some(Some(b)) = get(payload, path).map(Value::as_bool) {
        out.insert(key.to_string(), json!(b));
    }
}

/// A GitHub login: `[A-Za-z0-9-]`, 1-39 chars. Anything else is dropped.
fn copy_login(payload: &Value, path: &[&str], out: &mut Map<String, Value>, key: &str) {
    if let Some(Value::String(s)) = get(payload, path) {
        let ok = !s.is_empty()
            && s.len() <= 39
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if ok {
            out.insert(key.to_string(), json!(s));
        }
    }
}

/// A git sha: hex, 4-64 chars, normalised to lowercase. Anything else
/// is dropped (a malformed sha must not reach the run as a fetch key).
fn copy_sha(payload: &Value, path: &[&str], out: &mut Map<String, Value>, key: &str) {
    if let Some(Value::String(s)) = get(payload, path) {
        let ok = (4..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit());
        if ok {
            out.insert(key.to_string(), json!(s.to_ascii_lowercase()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_event_yields_none() {
        assert_eq!(extract_excerpt("ping", &json!({})), None);
        assert_eq!(extract_excerpt("deployment", &json!({})), None);
    }

    #[test]
    fn pull_request_extracts_whitelisted_facts() {
        let payload = json!({
            "action": "opened",
            "number": 42,
            "sender": { "login": "nerzhul" },
            "pull_request": {
                "draft": false,
                "merged": false,
                "head": { "sha": "abcdef1234567890abcdef1234567890abcdef12", "ref": "feature/x" },
                "base": { "ref": "main" },
                "body": "free text that must NOT be excerpted"
            }
        });
        let ex = extract_excerpt("pull_request", &payload).expect("excerpt");
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert_eq!(v["action"], json!("opened"));
        assert_eq!(v["number"], json!(42));
        assert_eq!(v["draft"], json!(false));
        assert_eq!(
            v["head_sha"],
            json!("abcdef1234567890abcdef1234567890abcdef12")
        );
        assert_eq!(v["head_ref"], json!("feature/x"));
        assert_eq!(v["base_ref"], json!("main"));
        assert_eq!(v["sender"], json!("nerzhul"));
        // No free text leaked.
        assert!(v.get("body").is_none());
        assert!(!ex.contains("free text"));
    }

    #[test]
    fn sha_validation_drops_malformed() {
        let payload = json!({
            "action": "opened",
            "number": 1,
            "pull_request": { "head": { "sha": "not-a-sha!!" } }
        });
        let ex = extract_excerpt("pull_request", &payload).unwrap();
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert!(v.get("head_sha").is_none());
        assert_eq!(v["number"], json!(1));
    }

    #[test]
    fn login_charset_enforced() {
        let payload = json!({
            "action": "opened",
            "number": 1,
            "sender": { "login": "bad login!" }
        });
        let ex = extract_excerpt("pull_request", &payload).unwrap();
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert!(v.get("sender").is_none());
    }

    #[test]
    fn push_extracts_ref_and_shas() {
        let payload = json!({
            "ref": "refs/heads/main",
            "before": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "after": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "sender": { "login": "dev" },
            "commits": [{ "message": "secret commit message" }]
        });
        let ex = extract_excerpt("push", &payload).expect("excerpt");
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert_eq!(v["ref"], json!("refs/heads/main"));
        assert_eq!(
            v["after"],
            json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert!(!ex.contains("secret commit message"));
    }

    #[test]
    fn issue_comment_has_no_body() {
        let payload = json!({
            "action": "created",
            "issue": { "number": 7 },
            "comment": { "id": 99, "body": "private comment text" }
        });
        let ex = extract_excerpt("issue_comment", &payload).expect("excerpt");
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert_eq!(v["number"], json!(7));
        assert_eq!(v["comment_id"], json!(99));
        assert!(!ex.contains("private comment text"));
    }

    #[test]
    fn excerpt_pr_number_helper() {
        let payload = json!({ "action": "opened", "number": 123 });
        let ex = extract_excerpt("pull_request", &payload).unwrap();
        assert_eq!(excerpt_pr_number(Some(&ex)), Some(123));
        assert_eq!(excerpt_pr_number(None), None);
        assert_eq!(excerpt_pr_number(Some("{}")), None);
    }

    #[test]
    fn control_chars_stripped_and_oversized_dropped() {
        // A 300-char action exceeds the 64-char cap → key dropped.
        let long = "x".repeat(300);
        let payload = json!({ "action": long, "number": 1 });
        let ex = extract_excerpt("pull_request", &payload).unwrap();
        let v: Value = serde_json::from_str(&ex).unwrap();
        assert!(v.get("action").is_none());
        assert_eq!(v["number"], json!(1));
    }
}

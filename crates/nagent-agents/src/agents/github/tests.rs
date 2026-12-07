use super::*;
use serde_json::json;

fn cfg() -> GithubAgentConfig {
    GithubAgentConfig::default()
}

#[test]
fn parse_limit_defaults_and_caps() {
    assert_eq!(parse_limit(&json!({}), &cfg(), 30), 30);
    assert_eq!(parse_limit(&json!({"limit": 5}), &cfg(), 30), 5);
    assert_eq!(parse_limit(&json!({"limit": 99999}), &cfg(), 30), 100);
    assert_eq!(parse_limit(&json!({"limit": 0}), &cfg(), 30), 1);
}

#[test]
fn parse_enum_validates_against_allowlist() {
    assert_eq!(
        parse_enum(&json!({}), "state", &["open", "closed", "all"], "open").unwrap(),
        "open"
    );
    assert_eq!(
        parse_enum(
            &json!({"state": "closed"}),
            "state",
            &["open", "closed", "all"],
            "open"
        )
        .unwrap(),
        "closed"
    );
    assert!(
        parse_enum(
            &json!({"state": "merged"}),
            "state",
            &["open", "closed", "all"],
            "open"
        )
        .is_err()
    );
}

#[test]
fn parse_repo_splits_owner_and_repo() {
    let (o, r) = parse_repo(&json!({"repo": "octo/hello-world"})).unwrap();
    assert_eq!((o.as_str(), r.as_str()), ("octo", "hello-world"));
}

#[test]
fn parse_repo_rejects_malformed_values() {
    for bad in ["noslash", "a/b/c", "../etc", "-bad/repo", "owner/", ""] {
        let err = parse_repo(&json!({"repo": bad})).unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "expected InvalidArguments for `{bad}`, got {err:?}"
        );
    }
}

#[test]
fn parse_number_requires_positive_integer() {
    assert_eq!(parse_number(&json!({"number": 42})).unwrap(), 42);
    assert!(parse_number(&json!({"number": 0})).is_err());
    assert!(parse_number(&json!({})).is_err());
    assert!(parse_number(&json!({"number": "42"})).is_err());
}

#[test]
fn parse_git_ref_accepts_refs_and_rejects_traversal() {
    assert_eq!(parse_git_ref(&json!({}), "ref").unwrap(), None);
    assert_eq!(parse_git_ref(&json!({"ref": ""}), "ref").unwrap(), None);
    assert_eq!(
        parse_git_ref(&json!({"ref": "feature/x-y"}), "ref").unwrap(),
        Some("feature/x-y".to_string())
    );
    assert_eq!(
        parse_git_ref(&json!({"sha": "abc123def"}), "sha").unwrap(),
        Some("abc123def".to_string())
    );
    for bad in [
        "../etc",
        "/abs",
        "a//b",
        "a/../b",
        "with space",
        "a%2fb",
        "",
    ] {
        if bad.is_empty() {
            continue; // empty means absent
        }
        let err = parse_git_ref(&json!({"ref": bad}), "ref").unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidArguments(_)),
            "expected InvalidArguments for `{bad}`, got {err:?}"
        );
    }
}

#[test]
fn cap_text_truncates_long_strings() {
    let long = "x".repeat(1000);
    let capped = cap_text(&json!(long), 100);
    assert!(capped.as_str().unwrap().ends_with("…[truncated]"));
    assert_eq!(cap_text(&json!("short"), 100), json!("short"));
    assert_eq!(cap_text(&json!(42), 100), json!(42));
}

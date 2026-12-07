use super::*;
use crate::ServiceRegistry;
use serde_json::json;

fn cfg() -> ShortcutAgentConfig {
    ShortcutAgentConfig::default()
}

#[test]
fn parse_limit_defaults_and_caps() {
    assert_eq!(parse_limit(&json!({}), &cfg(), 50), 50);
    assert_eq!(parse_limit(&json!({"limit": 5}), &cfg(), 50), 5);
    assert_eq!(parse_limit(&json!({"limit": 99999}), &cfg(), 50), 200);
    assert_eq!(parse_limit(&json!({"limit": 0}), &cfg(), 50), 1);
}

#[test]
fn parse_enum_validates_against_allowlist() {
    assert_eq!(
        parse_enum(
            &json!({}),
            "state",
            &["unstarted", "started", "done"],
            "all"
        )
        .unwrap(),
        "all"
    );
    assert_eq!(
        parse_enum(
            &json!({"state": "done"}),
            "state",
            &["unstarted", "started", "done"],
            "all"
        )
        .unwrap(),
        "done"
    );
    assert!(
        parse_enum(
            &json!({"state": "merged"}),
            "state",
            &["unstarted", "started", "done"],
            "all"
        )
        .is_err()
    );
}

#[test]
fn parse_id_requires_positive_integer() {
    assert_eq!(parse_id(&json!({"story_id": 42}), "story_id").unwrap(), 42);
    assert!(parse_id(&json!({"story_id": 0}), "story_id").is_err());
    assert!(parse_id(&json!({}), "story_id").is_err());
    assert!(parse_id(&json!({"story_id": "42"}), "story_id").is_err());
}

#[test]
fn parse_required_str_trims_and_rejects_empty() {
    assert_eq!(
        parse_required_str(&json!({"query": "  is:story  "}), "query").unwrap(),
        "is:story"
    );
    assert!(parse_required_str(&json!({"query": "   "}), "query").is_err());
    assert!(parse_required_str(&json!({}), "query").is_err());
}

#[test]
fn cap_text_truncates_long_strings() {
    let long = "x".repeat(1000);
    let capped = cap_text(&json!(long), 100);
    assert!(capped.as_str().unwrap().ends_with("…[truncated]"));
    assert_eq!(cap_text(&json!("short"), 100), json!("short"));
    assert_eq!(cap_text(&json!(42), 100), json!(42));
}

/// `SecretSource` serving one saved `language` row.
struct LanguageSecrets(&'static str);

#[async_trait::async_trait]
impl crate::agents::SecretSource for LanguageSecrets {
    async fn fetch(
        &self,
        _user_id: uuid::Uuid,
        service: &str,
        field: &str,
    ) -> Result<Option<secrecy::SecretString>, AgentError> {
        if service == "shortcut" && field == "language" {
            Ok(Some(secrecy::SecretString::from(self.0)))
        } else {
            Ok(None)
        }
    }
}

fn ctx_with_language(lang: &'static str) -> UserContext {
    UserContext::new(
        uuid::Uuid::new_v4(),
        std::sync::Arc::new(ServiceRegistry::empty()),
        std::sync::Arc::new(LanguageSecrets(lang)),
    )
}

#[tokio::test]
async fn load_language_returns_canonical_value_and_label() {
    let (value, label) = load_language(&ctx_with_language(" FR "))
        .await
        .unwrap()
        .expect("saved language present");
    assert_eq!(value, "fr");
    assert_eq!(label, "French");
}

#[tokio::test]
async fn load_language_absent_blank_or_auto_is_none() {
    assert!(
        load_language(&ctx_with_language(""))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        load_language(&ctx_with_language("   "))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        load_language(&ctx_with_language("auto"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        load_language(&ctx_with_language("Auto"))
            .await
            .unwrap()
            .is_none()
    );
    // A truly absent vault row (CredentialsMissing) → None, not an error.
    struct NoRows;
    #[async_trait::async_trait]
    impl crate::agents::SecretSource for NoRows {
        async fn fetch(
            &self,
            _user_id: uuid::Uuid,
            _service: &str,
            _field: &str,
        ) -> Result<Option<secrecy::SecretString>, AgentError> {
            Err(AgentError::CredentialsMissing {
                service: "shortcut".into(),
                field: "language".into(),
            })
        }
    }
    let ctx = UserContext::new(
        uuid::Uuid::new_v4(),
        std::sync::Arc::new(ServiceRegistry::empty()),
        std::sync::Arc::new(NoRows),
    );
    assert!(load_language(&ctx).await.unwrap().is_none());
}

#[tokio::test]
async fn load_language_rejects_unknown_value() {
    let err = load_language(&ctx_with_language("xx")).await.unwrap_err();
    match err {
        AgentError::InvalidArguments(m) => {
            assert!(m.contains("`language`"), "got: {m}");
            assert!(m.contains("auto"), "lists the allowed values: {m}");
        }
        other => panic!("expected InvalidArguments, got {other:?}"),
    }
}

// `mention_name_of` / `project_story` projection tests moved
// to the `nagent-shortcut` crate together with the functions.

use super::*;

#[test]
fn agents_shortcut_subtable_parses() {
    let text = r#"
            [agents.shortcut]
            timeout_ms = 12_000
            max_items = 150
            max_body_bytes = 32_768
            cache_ttl_secs = 30
            allowlist = ["api.app.shortcut.com"]
            base_url = "https://api.app.shortcut.com/api/v3"
            backlog_query = "is:story is:unstarted"
        "#;
    let cfg: TomlConfig = toml::from_str(text).unwrap();
    let sc = cfg
        .agents
        .and_then(|a| a.shortcut)
        .expect("agents.shortcut parsed");
    assert_eq!(sc.timeout_ms, Some(12_000));
    assert_eq!(sc.max_items, Some(150));
    assert_eq!(sc.max_body_bytes, Some(32_768));
    assert_eq!(sc.cache_ttl_secs, Some(30));
    assert_eq!(
        sc.allowlist.as_deref(),
        Some(&["api.app.shortcut.com".to_string()][..])
    );
    assert_eq!(
        sc.base_url.as_deref(),
        Some("https://api.app.shortcut.com/api/v3")
    );
    assert_eq!(sc.backlog_query.as_deref(), Some("is:story is:unstarted"));
}

#[test]
fn agents_shortcut_unknown_field_is_rejected() {
    // `deny_unknown_fields` on TomlShortcutConfig: a typo must
    // fail loudly at boot (AGENTS.md §5 — the documented
    // contract is the TOML schema).
    let text = r#"
            [agents.shortcut]
            timeoutm_ms = 1000
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("timeoutm_ms"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn agents_shortcut_merges_later_wins() {
    let earlier: TomlConfig = toml::from_str(
        r#"
                [agents.shortcut]
                timeout_ms = 1_000
                max_items = 10
                backlog_query = "is:story is:unstarted"
            "#,
    )
    .unwrap();
    let later: TomlConfig = toml::from_str(
        r#"
                [agents.shortcut]
                timeout_ms = 2_000
                allowlist = ["api.app.shortcut.com"]
            "#,
    )
    .unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let sc = merged
        .agents
        .and_then(|a| a.shortcut)
        .expect("merged agents.shortcut");
    // later wins where both set it.
    assert_eq!(sc.timeout_ms, Some(2_000));
    // only in later → carried over.
    assert_eq!(
        sc.allowlist.as_deref(),
        Some(&["api.app.shortcut.com".to_string()][..])
    );
    // only in earlier → kept.
    assert_eq!(sc.max_items, Some(10));
    assert_eq!(sc.backlog_query.as_deref(), Some("is:story is:unstarted"));
}

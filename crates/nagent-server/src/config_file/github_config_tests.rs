use super::*;

#[test]
fn agents_github_subtable_parses() {
    let text = r#"
            [agents.github]
            timeout_ms = 12_000
            max_items = 50
            max_body_bytes = 32_768
            cache_ttl_secs = 30
            allowlist = ["api.github.com", "ghes.example.com"]
            base_url = "https://ghes.example.com/api/v3"
        "#;
    let cfg: TomlConfig = toml::from_str(text).unwrap();
    let gh = cfg
        .agents
        .and_then(|a| a.github)
        .expect("agents.github parsed");
    assert_eq!(gh.timeout_ms, Some(12_000));
    assert_eq!(gh.max_items, Some(50));
    assert_eq!(gh.max_body_bytes, Some(32_768));
    assert_eq!(gh.cache_ttl_secs, Some(30));
    assert_eq!(
        gh.allowlist.as_deref(),
        Some(&["api.github.com".to_string(), "ghes.example.com".to_string()][..])
    );
    assert_eq!(
        gh.base_url.as_deref(),
        Some("https://ghes.example.com/api/v3")
    );
}

#[test]
fn agents_github_unknown_field_is_rejected() {
    // `deny_unknown_fields` on TomlGithubConfig: a typo must
    // fail loudly at boot (AGENTS.md §5 — the documented
    // contract is the TOML schema).
    let text = r#"
            [agents.github]
            timeoutm_ms = 1000
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("timeoutm_ms"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn agents_github_merges_later_wins() {
    let earlier: TomlConfig = toml::from_str(
        r#"
                [agents.github]
                timeout_ms = 1_000
                max_items = 10
                base_url = "https://ghes.example.com/api/v3"
            "#,
    )
    .unwrap();
    let later: TomlConfig = toml::from_str(
        r#"
                [agents.github]
                timeout_ms = 2_000
                allowlist = ["ghes.example.com"]
            "#,
    )
    .unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let gh = merged
        .agents
        .and_then(|a| a.github)
        .expect("merged agents.github");
    // later wins where both set it.
    assert_eq!(gh.timeout_ms, Some(2_000));
    // only in later → carried over.
    assert_eq!(
        gh.allowlist.as_deref(),
        Some(&["ghes.example.com".to_string()][..])
    );
    // only in earlier → kept.
    assert_eq!(gh.max_items, Some(10));
    assert_eq!(
        gh.base_url.as_deref(),
        Some("https://ghes.example.com/api/v3")
    );
}

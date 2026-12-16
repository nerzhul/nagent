use super::*;

#[test]
fn shipped_server_example_tomls_parse() {
    // Guards the documented contract: every server-side example
    // under docs/examples/ (except the voice service's own
    // voice-service.toml.example, which has a different schema)
    // must parse against the server's TomlConfig schema.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).expect("docs/examples must exist") {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        if path.file_name().and_then(|n| n.to_str()) == Some("voice-service.toml.example") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        toml::from_str::<TomlConfig>(&text)
            .unwrap_or_else(|e| panic!("{} must parse against TomlConfig: {e}", path.display()));
        checked += 1;
    }
    assert!(
        checked >= 3,
        "expected at least 3 server example TOMLs, got {checked}"
    );
}

#[test]
fn empty_toml_is_default() {
    let cfg: TomlConfig = toml::from_str("").unwrap();
    assert!(cfg.server.is_none());
    assert!(cfg.llm.is_none());
    assert!(cfg.agents.is_none());
}

#[test]
fn full_toml_parses_with_per_tool_subtables() {
    let text = r#"
            [server]
            bind_addr = "127.0.0.1:9000"

            [server.rate_limits]
            llm_per_min = 10

            [llm]
            enabled = true
            base_url = "http://localhost:11434"
            default_model = "qwen2.5"
            api_key = "abc"
            request_timeout_secs = 30
            cors_allow_origins = ["https://example.com"]
            system_prompt = "from-toml"
            llm_max_tool_rounds = 2

            [agents]
            enabled = true

            [agents.web_fetch]
            allow_public = true
            allowlist = ["*.example.com", "foo.bar"]
            max_bytes = 1024
            timeout_ms = 5000

            [agents.get_weather]
            api_key = "weather-key"
            timeout_ms = 4000
            base_url = "https://api.weatherapi.com"
        "#;
    let cfg: TomlConfig = toml::from_str(text).unwrap();
    let server = cfg.server.expect("server section parsed");
    assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:9000"));

    let rates = server.rate_limits.expect("server.rate_limits parsed");
    assert_eq!(rates.llm_per_min, Some(10));

    let agents = cfg.agents.expect("agents section parsed");
    assert_eq!(agents.enabled, Some(true));
    let llm = cfg.llm.expect("llm section parsed");
    assert_eq!(llm.llm_max_tool_rounds, Some(2));

    let wf = agents.web_fetch.expect("agents.web_fetch parsed");
    assert_eq!(wf.allow_public, Some(true));
    assert_eq!(wf.timeout_ms, Some(5000));

    let wx = agents.get_weather.expect("agents.get_weather parsed");
    assert_eq!(wx.api_key.as_deref(), Some("weather-key"));
    assert_eq!(wx.timeout_ms, Some(4000));
}

#[test]
fn old_root_level_keys_are_rejected() {
    // After the move to [server], a stray root-level `bind_addr`
    // should fail loudly rather than silently fall back to the
    // default — guards against operators copy-pasting pre-refactor
    // snippets.
    let text = r#"bind_addr = "0.0.0.0:8080""#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("bind_addr"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn consolidation_section_parses() {
    // PM3 memory-consolidation knobs (consolidated plan §2.2).
    let text = r#"
            [consolidation]
            enabled = true
            interval_hours = 12
            llm_adjudication = false
            max_memories_per_user = 50
        "#;
    let cfg: TomlConfig = toml::from_str(text).unwrap();
    let c = cfg.consolidation.expect("consolidation section parsed");
    assert_eq!(c.enabled, Some(true));
    assert_eq!(c.interval_hours, Some(12));
    assert_eq!(c.llm_adjudication, Some(false));
    assert_eq!(c.max_memories_per_user, Some(50));
}

#[test]
fn consolidation_section_rejects_unknown_keys() {
    // `deny_unknown_fields` on the section: a typo must fail loudly.
    let text = r#"
            [consolidation]
            enabled = true
            interval_hourz = 12
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("interval_hourz"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn unknown_field_is_rejected() {
    let text = r#"
            typo_field = 42
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("typo_field"),
        "unknown-field error must mention the offending key, got: {msg}"
    );
}

#[test]
fn unknown_field_inside_server_is_rejected() {
    // A typo under [server] (e.g. `bind_adr`) must surface
    // rather than silently fall back to a default — same
    // rationale as `unknown_agent_subtable_is_rejected`.
    let text = r#"
            [server]
            bind_adr = "0.0.0.0:8080"
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("bind_adr"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn unknown_agent_subtable_is_rejected() {
    // The agent tool list is fixed by the cargo features compiled
    // into the binary. A typo like `agents.web_fetxh` must surface
    // rather than silently be ignored.
    let text = r#"
            [agents]
            enabled = true

            [agents.web_fetxh]
            allow_public = true
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(err.to_string().contains("web_fetxh"));
}

#[test]
fn from_file_missing_path_is_io_error() {
    let err = TomlConfig::from_file(Path::new("/does/not/exist.toml")).unwrap_err();
    match err {
        ConfigFileError::Io(path, _) => {
            assert!(path.contains("/does/not/exist.toml"));
        }
        other => panic!("expected Io error, got {other:?}"),
    }
}

#[test]
fn from_file_invalid_toml_is_parse_error() {
    // Write straight to `/tmp` with a PID-scoped filename to avoid
    // parallel test runners trampling each other; cleanup is best
    // effort because the OS reclaims the inode on exit anyway.
    let path = std::env::temp_dir().join(format!(
        "nagent-bad-toml-{}-{}.toml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&path, "this is not = valid = toml ==").unwrap();
    let err = TomlConfig::from_file(&path).unwrap_err();
    let _ = std::fs::remove_file(&path);
    match err {
        ConfigFileError::Parse(p, _) => {
            assert!(p.contains("nagent-bad-toml-"), "path echo missing: {p}");
        }
        other => panic!("expected Parse error, got {other:?}"),
    }
}

#[test]
fn merge_takes_later_over_earlier() {
    let earlier: TomlConfig = toml::from_str(
        r#"
                [server]
                bind_addr = "127.0.0.1:1111"

                [server.rate_limits]
                llm_per_min = 60

                [agents]
                enabled = true

                [agents.web_fetch]
                allow_public = false
                max_bytes = 1024
            "#,
    )
    .unwrap();
    let later: TomlConfig = toml::from_str(
        r#"
                [server.rate_limits]
                llm_per_min = 30

                [llm]
                llm_max_tool_rounds = 7

                [agents.web_fetch]
                allow_public = true
            "#,
    )
    .unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let server = merged.server.expect("server section present after merge");
    assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:1111"));
    let rates = server.rate_limits.expect("rate_limits merged");
    assert_eq!(rates.llm_per_min, Some(30));

    let agents = merged.agents.expect("agents section present after merge");
    assert_eq!(agents.enabled, Some(true));
    let llm = merged.llm.expect("llm section present after merge");
    assert_eq!(llm.llm_max_tool_rounds, Some(7));

    let wf = agents
        .web_fetch
        .expect("web_fetch section present after merge");
    assert_eq!(wf.allow_public, Some(true));
    assert_eq!(wf.max_bytes, Some(1024));
}

#[test]
fn merge_with_earlier_only_is_identity() {
    let earlier: TomlConfig = toml::from_str(
        r#"
                [server]
                bind_addr = "127.0.0.1:2222"
            "#,
    )
    .unwrap();
    let later: TomlConfig = toml::from_str("").unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let server = merged.server.expect("server section present after merge");
    assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:2222"));
}

#[test]
fn merge_with_later_only_takes_all_from_later() {
    let earlier: TomlConfig = toml::from_str("").unwrap();
    let later: TomlConfig = toml::from_str(
        r#"
                [server]
                bind_addr = "127.0.0.1:3333"
            "#,
    )
    .unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let server = merged.server.expect("server section present after merge");
    assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:3333"));
}

#[test]
fn full_auth_toml_parses_with_subtables() {
    // The full [auth] block — mirrors the example in
    // examples/config.toml.example. We deliberately keep the
    // rp_id + origins pairing correct so a future regression in
    // the schema (e.g. dropping one of the sub-tables) fails the
    // parse loudly rather than silently losing the WebAuthn
    // config.
    let text = r#"
            [auth]
            enabled = true
            backends = ["local", "oidc", "passkey"]
            public_url = "https://nagent.example.com"
            session_ttl_days = 14
            csrf_header = "x-csrf-token"

            [auth.db]
            backend = "postgres"
            url = "postgres://nagent:pwd@db/nagent"
            max_connections = 32

            [auth.password]
            argon2_memory_kib = 19456
            argon2_iterations = 3
            argon2_parallelism = 1
            min_password_length = 12
            allow_registration = false

            [auth.oidc]
            auto_provision = false
            issuer = "https://keycloak.example.com/realms/nagent"
            client_id = "nagent"
            client_secret = "shh"
            scopes = ["openid", "email", "profile", "groups"]
            required_groups = ["users"]
            role_claim = "groups"

            [auth.passkey]
            self_registration = false
            rp_id = "nagent.example.com"
            rp_name = "nagent"
            origins = ["https://nagent.example.com"]
        "#;
    let cfg: TomlConfig = toml::from_str(text).expect("full auth TOML must parse");
    let auth = cfg.auth.expect("auth section parsed");
    assert_eq!(auth.enabled, Some(true));
    assert_eq!(
        auth.backends,
        Some(vec!["local".into(), "oidc".into(), "passkey".into()])
    );
    assert_eq!(auth.session_ttl_days, Some(14));
    let db = auth.db.expect("auth.db parsed");
    assert_eq!(db.backend.as_deref(), Some("postgres"));
    assert_eq!(db.max_connections, Some(32));
    let pwd = auth.password.expect("auth.password parsed");
    assert_eq!(pwd.argon2_iterations, Some(3));
    assert_eq!(pwd.allow_registration, Some(false));
    let oidc = auth.oidc.expect("auth.oidc parsed");
    assert_eq!(
        oidc.issuer.as_deref(),
        Some("https://keycloak.example.com/realms/nagent")
    );
    let pk = auth.passkey.expect("auth.passkey parsed");
    assert_eq!(pk.rp_id.as_deref(), Some("nagent.example.com"));
    let origins = pk.origins.as_deref().expect("origins parsed");
    assert_eq!(origins, &["https://nagent.example.com".to_string()][..]);
}

#[test]
fn unknown_field_inside_auth_is_rejected() {
    // The auth schema is fixed by the cargo features compiled
    // into the binary. A typo under `[auth]` must surface as a
    // parse error, not silently revert to the default.
    let text = r#"
            [auth]
            enabeld = true
        "#;
    let err = toml::from_str::<TomlConfig>(text).unwrap_err();
    assert!(
        err.to_string().contains("enabeld"),
        "unknown-field error must mention the offending key, got: {err}"
    );
}

#[test]
fn merge_takes_later_over_earlier_for_auth() {
    // The same "later overrides earlier" semantics the other
    // sub-tables obey must apply to `[auth]` too — operator
    // changes in the XDG-user file must win over the system
    // file's defaults.
    let earlier: TomlConfig = toml::from_str(
        r#"
                [auth]
                enabled = true
                backends = ["local"]
                session_ttl_days = 7

                [auth.password]
                min_password_length = 8
            "#,
    )
    .unwrap();
    let later: TomlConfig = toml::from_str(
        r#"
                [auth]
                backends = ["local", "oidc"]
                session_ttl_days = 30

                [auth.password]
                min_password_length = 12
            "#,
    )
    .unwrap();
    let merged = merge_toml_configs(&earlier, &later);
    let auth = merged.auth.expect("auth section present after merge");
    assert_eq!(auth.enabled, Some(true));
    assert_eq!(auth.backends, Some(vec!["local".into(), "oidc".into()]));
    assert_eq!(auth.session_ttl_days, Some(30));
    let pwd = auth.password.expect("auth.password merged");
    assert_eq!(pwd.min_password_length, Some(12), "later wins");
}

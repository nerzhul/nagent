use super::*;

#[test]
fn rewrite_refusal_after_approval_touches_only_matching_tool_rows() {
    let refusal = format!(
        "Tool \"github_list_prs\" did not run: {}",
        "the user has not approved it yet. (tail)"
    );
    let mut messages = vec![
        json!({"role": "user", "content": "liste les PR"}),
        json!({"role": "tool", "tool_call_id": "a", "content": refusal}),
        json!({"role": "tool", "tool_call_id": "b", "content": "real result"}),
    ];
    rewrite_refusal_after_approval(&mut messages, "github_list_prs");
    assert!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("NOW approved it for this session")
    );
    assert!(
        !messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("did not run:")
    );
    assert_eq!(messages[2]["content"], json!("real result"));
    assert_eq!(messages[0]["content"], json!("liste les PR"));
}

#[test]
fn parse_approve() {
    let (d, rest) = parse_decision_prefix("[APPROVE:abc-123] merci").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Approve {
            tool_call_id: "abc-123".into()
        }
    );
    assert_eq!(rest, " merci");
}

#[test]
fn parse_approve_no_rest() {
    let (d, rest) = parse_decision_prefix("[APPROVE:abc-123]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Approve {
            tool_call_id: "abc-123".into()
        }
    );
    assert_eq!(rest, "");
}

#[test]
fn parse_approve_always() {
    let (d, rest) = parse_decision_prefix("[APPROVE_ALWAYS:caldav_create_event]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::ApproveAlways {
            tool_name: "caldav_create_event".into()
        }
    );
    assert_eq!(rest, "");
}

#[test]
fn parse_approve_permanent() {
    let (d, rest) = parse_decision_prefix("[APPROVE_PERMANENT:web_fetch] go").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::ApprovePermanent {
            tool_name: "web_fetch".into()
        }
    );
    assert_eq!(rest, " go");
}

#[test]
fn parse_approve_permanent_rejects_unsafe_names() {
    assert!(parse_decision_prefix("[APPROVE_PERMANENT:has space]").is_none());
    assert!(parse_decision_prefix("[APPROVE_PERMANENT:]").is_none());
    assert!(parse_decision_prefix("[APPROVE_PERMANENT:web_fetch").is_none());
    assert!(parse_decision_prefix("ok [APPROVE_PERMANENT:web_fetch]").is_none());
}

#[test]
fn shape_body_approve_permanent_behaves_like_always() {
    let body = json!({"messages": [
        {"role":"user","content":"hi"},
        {"role":"assistant","content":"voici"},
        {"role":"user","content":"[APPROVE_PERMANENT:web_fetch]"}
    ]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].get("role").unwrap(), "user");
    assert_eq!(msgs[2].get("content").unwrap(), "Please continue.");
}

#[test]
fn parse_deny() {
    let (d, _rest) = parse_decision_prefix("[DENY:abc]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: None,
        }
    );
}

#[test]
fn parse_deny_with_reason() {
    let (d, rest) = parse_decision_prefix("[DENY:abc|données sensibles]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: Some("données sensibles".into()),
        }
    );
    assert_eq!(rest, "");
}

#[test]
fn parse_deny_empty_reason_is_none() {
    let (d, _rest) = parse_decision_prefix("[DENY:abc|]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: None,
        }
    );
    let (d, _rest) = parse_decision_prefix("[DENY:abc|   ]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: None,
        }
    );
}

#[test]
fn parse_deny_reason_stops_at_close_bracket() {
    let (d, rest) = parse_decision_prefix("[DENY:abc|stops here] trailing").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: Some("stops here".into()),
        }
    );
    assert_eq!(rest, " trailing");
}

#[test]
fn parse_deny_reason_truncated_to_500_chars() {
    let long = "x".repeat(600);
    let input = format!("[DENY:abc|{long}]");
    let (d, _rest) = parse_decision_prefix(&input).unwrap();
    match d {
        DecisionPrefix::Deny { reason, .. } => {
            let r = reason.unwrap();
            assert_eq!(r.chars().count(), 500);
            assert!(r.chars().all(|c| c == 'x'));
        }
        _ => panic!("expected Deny"),
    }
}

#[test]
fn parse_deny_reason_control_chars_stripped() {
    let (d, _rest) = parse_decision_prefix("[DENY:abc|pas\nmaintenant\tici]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Deny {
            tool_call_id: "abc".into(),
            reason: Some("pasmaintenantici".into()),
        }
    );
}

#[test]
fn parse_deny_unsafe_id_with_pipe_rejected() {
    assert!(parse_decision_prefix("[DENY:abc def|x]").is_none());
    assert!(parse_decision_prefix("[DENY:|x]").is_none());
}

#[test]
fn parse_leading_whitespace_ok() {
    let (d, _rest) = parse_decision_prefix("  [APPROVE:abc]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Approve {
            tool_call_id: "abc".into()
        }
    );
}

#[test]
fn parse_mid_message_returns_none() {
    // Sentinel embedded mid-message is treated as plain text.
    assert!(parse_decision_prefix("hello [APPROVE:abc] world").is_none());
}

#[test]
fn parse_malformed_brackets() {
    assert!(parse_decision_prefix("[APPROVE:abc").is_none());
    assert!(parse_decision_prefix("APPROVE:abc]").is_none());
    assert!(parse_decision_prefix("[approve:abc]").is_none());
}

#[test]
fn parse_unsafe_id_rejected() {
    assert!(parse_decision_prefix("[APPROVE:abc def]").is_none());
    assert!(parse_decision_prefix("[APPROVE:abc/def]").is_none());
    assert!(parse_decision_prefix("[APPROVE:]").is_none());
}

#[test]
fn parse_unsafe_tool_name_rejected() {
    assert!(parse_decision_prefix("[APPROVE_ALWAYS:has space]").is_none());
    assert!(parse_decision_prefix("[APPROVE_ALWAYS:]").is_none());
}

#[test]
fn store_set_and_take_pending() {
    let s = PermissionStore::new();
    let sid = Uuid::new_v4();
    s.set_pending(
        sid,
        "abc".into(),
        "caldav_create_event".into(),
        json!({"summary": "test"}),
    );
    let p = s.take_pending(sid, "abc").unwrap();
    assert_eq!(p.tool_name, "caldav_create_event");
    assert!(s.take_pending(sid, "abc").is_none());
}

#[test]
fn store_overrides() {
    let s = PermissionStore::new();
    let sid = Uuid::new_v4();
    assert!(!s.has_override(sid, "caldav_create_event"));
    s.add_override(sid, "caldav_create_event".into());
    assert!(s.has_override(sid, "caldav_create_event"));
    assert!(!s.has_override(sid, "web_fetch"));
}

#[test]
fn store_clear_session() {
    let s = PermissionStore::new();
    let sid = Uuid::new_v4();
    s.set_pending(sid, "abc".into(), "x".into(), json!({}));
    s.add_override(sid, "x".into());
    s.clear_session(sid);
    assert!(s.take_pending(sid, "abc").is_none());
    assert!(!s.has_override(sid, "x"));
}

#[test]
fn approval_prompt_caldav_create_event() {
    let p = approval_prompt(
        "caldav_create_event",
        &json!({"summary": "Dentiste", "start": "2026-10-08T10:00:00"}),
    );
    assert!(p.title.contains("calendrier"));
    assert!(p.body.contains("Dentiste"));
    assert_eq!(p.danger, Danger::Medium);
}

#[test]
fn approval_prompt_web_fetch() {
    let p = approval_prompt("web_fetch", &json!({"url": "https://example.com"}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("https://example.com"));
}

#[test]
fn approval_prompt_fallback() {
    let p = approval_prompt("unknown_tool_xyz", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("unknown_tool_xyz"));
}

#[test]
fn approval_prompt_caldav_list_events() {
    let p = approval_prompt(
        "caldav_list_events",
        &json!({"start": "2026-10-05T00:00:00Z", "end": "2026-10-19T00:00:00Z"}),
    );
    assert!(p.title.contains("calendrier"));
    assert!(p.body.contains("2026-10-05"));
    assert!(p.body.contains("2026-10-19"));
    assert_eq!(p.danger, Danger::Medium);
}

#[test]
fn approval_prompt_caldav_list_events_missing_range_falls_back() {
    let p = approval_prompt("caldav_list_events", &json!({}));
    assert_eq!(p.danger, Danger::Medium);
    assert!(p.body.contains("lister"));
}

#[test]
fn approval_prompt_caldav_get_event() {
    let p = approval_prompt("caldav_get_event", &json!({"uid": "evt-123@host"}));
    assert!(p.title.contains("événement"));
    assert!(p.body.contains("evt-123@host"));
    assert_eq!(p.danger, Danger::Medium);
}

#[test]
fn approval_prompt_email_send() {
    let p = approval_prompt("email_send", &json!({}));
    assert_eq!(p.danger, Danger::High);
    assert!(p.title.contains("message"));
}

#[test]
fn approval_prompt_email_get_message() {
    let p = approval_prompt("email_get_message", &json!({}));
    assert_eq!(p.danger, Danger::High);
}

#[test]
fn approval_prompt_email_list_inbox() {
    let p = approval_prompt("email_list_inbox", &json!({}));
    assert_eq!(p.danger, Danger::High);
}

#[test]
fn approval_prompt_memory_store() {
    let p = approval_prompt("memory_store", &json!({}));
    assert_eq!(p.danger, Danger::Medium);
    assert!(p.body.contains("durable fact"));
}

#[test]
fn approval_prompt_memory_recall() {
    let p = approval_prompt("memory_recall", &json!({}));
    assert_eq!(p.danger, Danger::Medium);
    assert!(p.body.contains("recall"));
}

#[test]
fn approval_prompt_memory_list() {
    let p = approval_prompt("memory_list", &json!({}));
    assert_eq!(p.danger, Danger::Medium);
    assert!(p.body.contains("list"));
}

#[test]
fn approval_prompt_x_timeline() {
    let p = approval_prompt("x_timeline", &json!({}));
    assert_eq!(p.danger, Danger::Medium);
    assert!(p.body.contains("X (Twitter) account"));
}

#[test]
fn approval_prompt_read_document() {
    let p = approval_prompt("read_document", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("uploaded document"));
}

#[test]
fn approval_prompt_calculate() {
    let p = approval_prompt("calculate", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("calculate"));
}

#[test]
fn approval_prompt_wikipedia() {
    let p = approval_prompt("wikipedia", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("Wikipedia page"));
}

#[test]
fn approval_prompt_unit_convert() {
    let p = approval_prompt("unit_convert", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("convert a value"));
}

#[test]
fn approval_prompt_datetime() {
    let p = approval_prompt("datetime", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("convert a date"));
}

#[test]
fn approval_prompt_dictionary() {
    let p = approval_prompt("dictionary", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("dictionary entry"));
}

#[test]
fn approval_prompt_stock() {
    let p = approval_prompt("stock", &json!({}));
    assert_eq!(p.danger, Danger::Low);
    assert!(p.body.contains("stock price"));
}

#[test]
fn shape_body_no_prefix_returns_none() {
    let body = json!({"messages": [{"role":"user","content":"hello"}]});
    assert!(shape_permission_body(&body, |_| None).is_none());
}

#[test]
fn shape_body_approve_known_id() {
    let body = json!({"messages": [{"role":"user","content":"[APPROVE:abc]"}]});
    let lookup = |id: &str| {
        assert_eq!(id, "abc");
        Some(PendingApproval {
            tool_name: "caldav_create_event".into(),
            args: json!({"summary": "Dentiste"}),
            created_at: std::time::Instant::now(),
        })
    };
    let out = shape_permission_body(&body, lookup).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].get("role").unwrap(), "assistant");
    assert_eq!(msgs[1].get("role").unwrap(), "tool");
    assert_eq!(msgs[1].get("content").unwrap(), "");
}

#[test]
fn shape_body_deny() {
    let body = json!({"messages": [{"role":"user","content":"[DENY:abc]"}]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(
        msgs[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("refusé")
    );
}

#[test]
fn shape_body_deny_with_reason() {
    let body = json!({"messages": [{"role":"user","content":"[DENY:abc|pas maintenant]"}]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    let content = msgs[0].get("content").unwrap().as_str().unwrap();
    assert!(content.contains("refusé"));
    assert!(content.contains("pas maintenant"));
}

#[test]
fn shape_body_approve_always_after_assistant_tail_appends_user_nudge() {
    // Regression for the fork bug: in a forked session the
    // history can end on the fork-point assistant, so stripping
    // the sentinel would leave an `assistant` as the LAST
    // message — Mistral rejects that with 400 code 3230
    // "Expected last role User or Tool … but got assistant".
    let body = json!({"messages": [
        {"role":"user","content":"hi"},
        {"role":"assistant","content":"voici la réponse"},
        {"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}
    ]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].get("role").unwrap(), "user");
    assert_eq!(msgs[2].get("content").unwrap(), "Please continue.");
}

#[test]
fn shape_body_approve_always_sentinel_only_appends_user_nudge() {
    // Degenerate curl body: the sentinel is the only message.
    // After removal the array would be empty — still not
    // servable — so a user nudge is appended.
    let body = json!({"messages": [{"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].get("role").unwrap(), "user");
}

#[test]
fn shape_body_approve_always_keeps_tool_tail_untouched() {
    let body = json!({"messages": [
        {"role":"user","content":"hi"},
        {"role":"assistant","content":"","tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"web_fetch","arguments":"{}"}}
        ]},
        {"role":"tool","tool_call_id":"call_1","content":"needs approval"},
        {"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}
    ]});
    let out = shape_permission_body(&body, |_| None).unwrap();
    let msgs = out.get("messages").unwrap().as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].get("role").unwrap(), "tool");
}

struct StubToolAgent {
    name: &'static str,
    permanent: bool,
}

#[async_trait::async_trait]
impl nagent_agents::agents::Agent for StubToolAgent {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "stub for the permanent-permission intercept tests"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }
    async fn invoke(
        &self,
        _ctx: &nagent_agents::UserContext,
        _args: serde_json::Value,
    ) -> Result<String, nagent_agents::agents::AgentError> {
        Ok("{}".into())
    }
    fn allow_permanent_override(&self) -> bool {
        self.permanent
    }
}

async fn sqlite_db(tag: &str) -> nagent_db::Db {
    let opts = nagent_db::DbOptions {
        backend: nagent_db::DbEngine::Sqlite,
        url: format!(
            "sqlite://file:{tag}_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: false,
    };
    let db = nagent_db::Db::connect(&opts).await.expect("connect");
    db.migrate().await.expect("migrate");
    db
}

fn permanent_body(tool: &str) -> serde_json::Value {
    json!({"messages": [
        {"role":"user","content":"hi"},
        {"role":"assistant","content":"","tool_calls":[
            {"id":"c1","type":"function","function":{"name":tool,"arguments":"{}"}}
        ]},
        {"role":"tool","tool_call_id":"c1","content":format!("Tool \"{tool}\" did not run: not approved yet")},
        {"role":"user","content":format!("[APPROVE_PERMANENT:{tool}]")}
    ]})
}

#[tokio::test]
async fn intercept_approve_permanent_persists_grant_and_session_override() {
    let db = sqlite_db("perm_ok").await;
    let user = db
        .admin()
        .users
        .create("tp-ok@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(StubToolAgent {
        name: "stub_tool",
        permanent: true,
    });
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    let out = run_permission_intercept(
        &permanent_body("stub_tool"),
        Some(&registry),
        Some(sid),
        user,
        None,
        store.clone(),
        Some(db.clone()),
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    let (new_body, _frames) = out;
    assert!(
        db.for_user(user)
            .tool_permissions()
            .has("stub_tool")
            .await
            .unwrap()
    );
    assert!(store.has_override(sid, "stub_tool"));
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool row kept");
    assert!(
        tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("NOW approved")
    );
}

#[tokio::test]
async fn intercept_approve_permanent_pinned_tool_degrades_to_session_only() {
    let db = sqlite_db("perm_pinned").await;
    let user = db
        .admin()
        .users
        .create("tp-pin@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(StubToolAgent {
        name: "stub_pinned",
        permanent: false,
    });
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    run_permission_intercept(
        &permanent_body("stub_pinned"),
        Some(&registry),
        Some(sid),
        user,
        None,
        store.clone(),
        Some(db.clone()),
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    assert!(
        !db.for_user(user)
            .tool_permissions()
            .has("stub_pinned")
            .await
            .unwrap()
    );
    assert!(store.has_override(sid, "stub_pinned"));
}

#[tokio::test]
async fn intercept_approve_permanent_kill_switch_off_not_persisted() {
    let db = sqlite_db("perm_ks").await;
    let user = db
        .admin()
        .users
        .create("tp-ks@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(StubToolAgent {
        name: "stub_tool",
        permanent: true,
    });
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    run_permission_intercept(
        &permanent_body("stub_tool"),
        Some(&registry),
        Some(sid),
        user,
        None,
        store.clone(),
        Some(db.clone()),
        false,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    assert!(
        !db.for_user(user)
            .tool_permissions()
            .has("stub_tool")
            .await
            .unwrap()
    );
    assert!(store.has_override(sid, "stub_tool"));
}

#[tokio::test]
async fn intercept_approve_permanent_unknown_tool_not_persisted() {
    let db = sqlite_db("perm_ghost").await;
    let user = db
        .admin()
        .users
        .create("tp-ghost@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let registry = nagent_agents::AgentRegistry::empty();
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    run_permission_intercept(
        &permanent_body("ghost_tool"),
        Some(&registry),
        Some(sid),
        user,
        None,
        store.clone(),
        Some(db.clone()),
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    assert!(
        !db.for_user(user)
            .tool_permissions()
            .has("ghost_tool")
            .await
            .unwrap()
    );
    assert!(store.has_override(sid, "ghost_tool"));
}

/// a forged
/// `[APPROVE_PERMANENT:save_skill]` sentinel must not create a
/// `tool_permissions` row — `SaveSkillAgent::allow_permanent_override()`
/// is `false`, so the grant branch is skipped. The session
/// override recorded by the intercept is then refused by the tool
/// loop's `force_allow` because `allow_session_override()` is
/// `false` too (asserted in `tool_loop.rs` tests).
#[cfg(feature = "skills-agent")]
#[tokio::test]
async fn intercept_approve_permanent_save_skill_never_persisted() {
    let db = sqlite_db("perm_skill").await;
    let user = db
        .admin()
        .users
        .create("tp-skill@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(nagent_agents::agents::skills::SaveSkillAgent::new());
    let agent = registry.get("save_skill").expect("save_skill registered");
    assert!(!agent.allow_permanent_override());
    assert!(!agent.allow_session_override());
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    run_permission_intercept(
        &permanent_body("save_skill"),
        Some(&registry),
        Some(sid),
        user,
        None,
        store,
        Some(db.clone()),
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    assert!(
        !db.for_user(user)
            .tool_permissions()
            .has("save_skill")
            .await
            .unwrap(),
        "no permanent grant row may exist for save_skill"
    );
}

#[test]
fn approval_prompt_save_skill_renders_name_description_and_capped_body() {
    let long_body = "x".repeat(5_000);
    let p = approval_prompt(
        "save_skill",
        &json!({
            "name": "pr-review",
            "description": "review a PR",
            "body": long_body,
            "overwrite": true,
        }),
    );
    assert!(p.body.contains("pr-review"));
    assert!(p.body.contains("review a PR"));
    assert!(p.body.contains("remplacer"));
    assert!(
        p.body.len() < 5_000,
        "the approval card must cap the rendered body, got {} chars",
        p.body.len()
    );
    let p2 = approval_prompt("save_skill", &json!({"name": "x", "body": "short"}));
    assert!(p2.body.contains("créer"));
    assert!(p2.body.contains("short"));
}

#[test]
fn persistable_user_message_strips_sentinels() {
    // The chat history must never carry server-synthesized text: a
    // pure decision sentinel persists nothing, a sentinel with a
    // natural-language carry-over persists the carry-over, and any
    // other text persists verbatim.
    use super::persistable_user_message;
    assert_eq!(
        persistable_user_message("hello there").as_deref(),
        Some("hello there")
    );
    assert_eq!(persistable_user_message("").as_deref(), None);
    assert_eq!(
        persistable_user_message("[APPROVE:abc-123]").as_deref(),
        None
    );
    assert_eq!(
        persistable_user_message("[APPROVE:abc-123] merci").as_deref(),
        Some("merci")
    );
    assert_eq!(
        persistable_user_message("[APPROVE_ALWAYS:local_exec]").as_deref(),
        None
    );
    assert_eq!(
        persistable_user_message("[APPROVE_ALWAYS:local_exec] always ok").as_deref(),
        Some("always ok")
    );
    assert_eq!(persistable_user_message("  ").as_deref(), None);
}

#[tokio::test]
async fn intercept_deny_persists_tool_event_with_reason() {
    let db = sqlite_db("deny_evt").await;
    let user = db
        .admin()
        .users
        .create("tp-deny@example.com", "T", "local", Some(b"h"))
        .await
        .unwrap();
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    // chat_tool_events.session_id is an FK onto chat_sessions — the
    // turn must be bound to a stored session for the deny row to
    // land (same precondition as every other persisted chat row).
    db.for_user(user).chat_sessions().bind(sid).await.unwrap();
    store.set_pending(sid, "c1".to_string(), "local_exec".to_string(), json!({}));
    let body = json!({"messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "local_exec", "arguments": "{}"}}
        ]},
        {"role": "user", "content": "[DENY:c1|pas maintenant]"}
    ]});
    let (new_body, _frames) = run_permission_intercept(
        &body,
        None,
        Some(sid),
        user,
        None,
        store,
        Some(db.clone()),
        false,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    // The wire body carries the reason in the denied tool row.
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "c1")
        .expect("deny tool row");
    assert!(
        tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("pas maintenant")
    );
    // And the denial survives into the store so the L7 rebuild keeps
    // it in every later turn (the dangling-tool_call fix: without a
    // persisted row the denied call vanishes from the model's
    // context after a reload and it could retry it).
    let events = db
        .for_user(user)
        .chat_tool_events()
        .list(sid)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].decision.as_deref(), Some("deny"));
    assert_eq!(events[0].name, "local_exec");
    assert!(!events[0].ok);
    assert!(events[0].content_llm.contains("pas maintenant"));
}

// ---------------------------------------------------------------------------
// `[RETRY:<tool_call_id>]` (plan P2-1 X8): re-dispatch a completed tool
// call with its original arguments; gated tools park on the approval
// card again instead of bypassing `requires_confirmation`.
// ---------------------------------------------------------------------------

struct GatedRetryStubAgent;

#[async_trait::async_trait]
impl nagent_agents::agents::Agent for GatedRetryStubAgent {
    fn name(&self) -> &str {
        "stub_retry_gated"
    }
    fn description(&self) -> &str {
        "stub: always gated (retry park regression guard)"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }
    async fn invoke(
        &self,
        _ctx: &nagent_agents::UserContext,
        _args: serde_json::Value,
    ) -> Result<String, nagent_agents::agents::AgentError> {
        Ok("SHOULD_NOT_RUN".into())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_agents::agents::ConfirmationDecision {
        nagent_agents::agents::ConfirmationDecision::NeedsConfirmation {
            reason: "stub_retry_gated: always requires confirmation".into(),
        }
    }
}

struct UngatedRetryStubAgent;

#[async_trait::async_trait]
impl nagent_agents::agents::Agent for UngatedRetryStubAgent {
    fn name(&self) -> &str {
        "stub_retry_ungated"
    }
    fn description(&self) -> &str {
        "stub: never gated (retry dispatch regression guard)"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }
    async fn invoke(
        &self,
        _ctx: &nagent_agents::UserContext,
        _args: serde_json::Value,
    ) -> Result<String, nagent_agents::agents::AgentError> {
        Ok("{}".into())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_agents::agents::ConfirmationDecision {
        nagent_agents::agents::ConfirmationDecision::Allow
    }
}

#[test]
fn parse_retry() {
    let (d, rest) = parse_decision_prefix("[RETRY:call_1] et maintenant ?").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Retry {
            tool_call_id: "call_1".into()
        }
    );
    assert_eq!(rest, " et maintenant ?");
}

#[test]
fn parse_retry_no_rest() {
    let (d, rest) = parse_decision_prefix("[RETRY:call_1]").unwrap();
    assert_eq!(
        d,
        DecisionPrefix::Retry {
            tool_call_id: "call_1".into()
        }
    );
    assert_eq!(rest, "");
}

#[test]
fn parse_retry_unsafe_id_rejected() {
    assert!(parse_decision_prefix("[RETRY:../etc/passwd]").is_none());
    assert!(parse_decision_prefix("[RETRY:]").is_none());
    assert!(parse_decision_prefix("[RETRY:has space]").is_none());
}

#[test]
fn parse_retry_mid_message_returns_none() {
    assert!(parse_decision_prefix("merci [RETRY:call_1]").is_none());
}

#[test]
fn find_tool_call_entry_extracts_name_and_args() {
    let msgs = vec![
        json!({"role": "user", "content": "hi"}),
        json!({"role": "assistant", "content": "", "tool_calls": [{
            "id": "call_9", "type": "function",
            "function": {"name": "web_fetch", "arguments": "{\"url\": \"https://x.dev\"}"}
        }]}),
        json!({"role": "tool", "tool_call_id": "call_9", "content": "old"}),
    ];
    let found = find_tool_call_entry(&msgs, "call_9").expect("entry found");
    assert_eq!(found.0, "web_fetch");
    assert_eq!(found.1, "{\"url\": \"https://x.dev\"}");
    assert!(find_tool_call_entry(&msgs, "call_missing").is_none());
}

fn retry_body(tool: &str) -> serde_json::Value {
    json!({"messages": [
        {"role": "user", "content": "fetch the page"},
        {"role": "assistant", "content": "", "tool_calls": [{
            "id": "call_r", "type": "function",
            "function": {"name": tool, "arguments": "{}"}
        }]},
        {"role": "tool", "tool_call_id": "call_r", "content": "old result"},
        {"role": "user", "content": "[RETRY:call_r]"}
    ]})
}

#[tokio::test]
async fn intercept_retry_redispatches_an_ungated_call() {
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(UngatedRetryStubAgent);
    let store = PermissionStore::new();
    let body = retry_body("stub_retry_ungated");
    let out = run_permission_intercept(
        &body,
        Some(&registry),
        None,
        Uuid::nil(),
        None,
        store,
        None,
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    let (new_body, frames) = out;
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_r")
        .expect("tool row replaced, not duplicated");
    assert_eq!(tool_msg["content"].as_str().unwrap(), "{}");
    let frames_text: Vec<String> = frames
        .iter()
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    assert!(
        frames_text
            .iter()
            .any(|f| f.starts_with("event: tool_call\n")),
        "tool_call frame emitted: {frames_text:?}"
    );
    let result_frame = frames_text
        .iter()
        .find(|f| f.starts_with("event: tool_result\n"))
        .expect("tool_result frame emitted");
    assert!(result_frame.contains("\"ok\":true"), "{result_frame}");
}

#[tokio::test]
async fn intercept_retry_parks_a_gated_call_on_the_approval_card() {
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(GatedRetryStubAgent);
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    let body = retry_body("stub_retry_gated");
    let out = run_permission_intercept(
        &body,
        Some(&registry),
        Some(sid),
        Uuid::nil(),
        None,
        store.clone(),
        None,
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    let (new_body, frames) = out;
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_r")
        .expect("tool row replaced with the wait message");
    let content = tool_msg["content"].as_str().unwrap();
    assert!(
        content.contains("did not run"),
        "the LLM sees the pause refusal: {content}"
    );
    assert!(
        !content.contains("SHOULD_NOT_RUN"),
        "a gated retry must not dispatch the agent"
    );
    let pending = store.take_pending(sid, "call_r");
    assert!(pending.is_some(), "the retry parks a pending approval");
    let pending = pending.unwrap();
    assert_eq!(pending.tool_name, "stub_retry_gated");
    let frames_text: Vec<String> = frames
        .iter()
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    assert!(
        frames_text
            .iter()
            .any(|f| f.contains("needs_approval") && f.contains("stub_retry_gated")),
        "needs_approval frame emitted: {frames_text:?}"
    );
    assert!(
        frames_text
            .iter()
            .any(|f| f.starts_with("event: round_paused\n")),
        "round_paused frame emitted: {frames_text:?}"
    );
}

#[tokio::test]
async fn intercept_retry_session_override_bypasses_the_gate() {
    let mut registry = nagent_agents::AgentRegistry::empty();
    registry.push_agent(GatedRetryStubAgent);
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();
    store.add_override(sid, "stub_retry_gated".to_string());
    let body = retry_body("stub_retry_gated");
    let out = run_permission_intercept(
        &body,
        Some(&registry),
        Some(sid),
        Uuid::nil(),
        None,
        store,
        None,
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    let (new_body, _frames) = out;
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_r")
        .expect("tool row replaced");
    assert_eq!(
        tool_msg["content"].as_str().unwrap(),
        "SHOULD_NOT_RUN",
        "the session override must let the retry dispatch"
    );
}

#[tokio::test]
async fn intercept_retry_unknown_call_reports_an_error() {
    let registry = nagent_agents::AgentRegistry::empty();
    let store = PermissionStore::new();
    let body = json!({"messages": [
        {"role": "user", "content": "retry something that never ran"},
        {"role": "user", "content": "[RETRY:call_missing]"}
    ]});
    let out = run_permission_intercept(
        &body,
        Some(&registry),
        None,
        Uuid::nil(),
        None,
        store,
        None,
        true,
        None,
        None,
        None,
        None,
        None,
        &crate::config::LlmConfig::default(),
    )
    .await
    .expect("sentinel handled");
    let (new_body, frames) = out;
    assert!(frames.is_empty(), "no tool frames for an unknown call");
    let msgs = new_body["messages"].as_array().unwrap();
    let tool_msg = msgs
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("error tool row spliced");
    assert!(
        tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("cannot retry `call_missing`"),
        "clear error to the user: {:?}",
        tool_msg["content"]
    );
}

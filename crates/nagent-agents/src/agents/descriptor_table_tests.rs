use super::*;
use crate::config::AgentConfigs;

#[test]
fn every_descriptor_id_is_unique() {
    let mut seen = std::collections::HashSet::new();
    for d in AGENT_DESCRIPTORS {
        assert!(seen.insert(d.id), "duplicate AgentDescriptor id: {}", d.id);
        assert!(!d.id.is_empty(), "AgentDescriptor id must be non-empty");
        assert!(
            !d.feature.is_empty(),
            "AgentDescriptor feature must be non-empty"
        );
    }
}

/// The CalDAV plugin ships six LLM tools (list / get /
/// create / update / delete / suggest_slots).
/// `caldav_list_calendars` must
/// NOT be registered in `AGENT_DESCRIPTORS` — a model that
/// tries to call it gets `"unknown tool"`; the setup-only
/// probe endpoint is the only path to calendar discovery.
#[cfg(feature = "caldav-agent")]
#[test]
fn caldav_descriptor_table_registers_six_tools_but_not_list_calendars() {
    let expected = [
        "caldav_list_events",
        "caldav_get_event",
        "caldav_create_event",
        "caldav_update_event",
        "caldav_delete_event",
        "caldav_suggest_slots",
    ];
    let registered: std::collections::HashSet<&str> =
        AGENT_DESCRIPTORS.iter().map(|d| d.id).collect();
    for name in expected {
        assert!(
            registered.contains(name),
            "`{name}` must be registered as an LLM tool; got: {registered:?}"
        );
    }
    assert!(
        !registered.contains("caldav_list_calendars"),
        "`caldav_list_calendars` is a setup-only HTTP endpoint, not a chat tool"
    );
}

/// The email plugin ships six LLM tools (list / get / search /
/// send / mark_read / draft_reply). `email_draft_reply` saves a
/// reply as an IMAP draft and never sends — it must stay
/// registered next to `email_send`, whose always-ask pin it does
/// NOT change.
#[cfg(feature = "email-agent")]
#[test]
fn email_descriptor_table_registers_six_tools() {
    let expected = [
        "email_list_inbox",
        "email_get_message",
        "email_search",
        "email_send",
        "email_mark_read",
        "email_draft_reply",
    ];
    let registered: std::collections::HashSet<&str> =
        AGENT_DESCRIPTORS.iter().map(|d| d.id).collect();
    for name in expected {
        assert!(
            registered.contains(name),
            "`{name}` must be registered as an LLM tool; got: {registered:?}"
        );
    }
}

/// HL12: the PR review bundle must be registered as an LLM tool —
/// a model asking to "review PR #123" routes to `github_review_pr`
/// (one call) rather than hand-rolling the three-endpoint dance.
#[cfg(feature = "github-agent")]
#[test]
fn github_descriptor_table_registers_review_pr() {
    let registered: std::collections::HashSet<&str> =
        AGENT_DESCRIPTORS.iter().map(|d| d.id).collect();
    assert!(
        registered.contains("github_review_pr"),
        "`github_review_pr` must be registered as an LLM tool; got: {registered:?}"
    );
}

/// HL13: `query_metrics` must be registered as an LLM tool — a
/// natural-language question over the user's own metrics stack
/// routes to it (PromQL translation + read-only execution).
#[cfg(feature = "metrics-agent")]
#[test]
fn metrics_descriptor_table_registers_query_metrics() {
    let registered: std::collections::HashSet<&str> =
        AGENT_DESCRIPTORS.iter().map(|d| d.id).collect();
    assert!(
        registered.contains("query_metrics"),
        "`query_metrics` must be registered as an LLM tool; got: {registered:?}"
    );
}

#[test]
fn every_descriptor_builds_an_agent_with_matching_id() {
    // End-to-end check: every descriptor in the table
    // produces an agent whose `name()` matches the
    // descriptor's `id`. Guards against a future
    // copy-paste typo in either field.
    #[cfg_attr(not(feature = "local-fs-agent"), allow(unused_mut))]
    let mut cfgs = AgentConfigs::default();
    // The local-fs descriptors refuse to build with an empty
    // `allowed_roots` (feature disabled) — give them a real
    // directory so the build succeeds here.
    #[cfg(feature = "local-fs-agent")]
    {
        cfgs.local_fs.allowed_roots = vec![std::env::temp_dir()];
    }
    // The Twelve Data stock descriptor refuses to build without an
    // operator API key (startup guard — the registry skips it with a
    // warning) — give it a placeholder
    // key so the id-match check below runs. The refuse-on-empty
    // posture itself is covered by the stock agent's own
    // `missing_key_refuses_registration` test.
    #[cfg(feature = "stock-agent")]
    {
        cfgs.stock.api_key = "descriptor-table-test-key".to_string();
    }
    // The `spec_write` descriptor refuses to build when `[sandboxes]`
    // is off (spec documents live in the chat worktrees — plan
    // 1797495944528, HL6) — enable the sandboxes config so the
    // id-match check below runs. The refuse-on-sandboxes-off posture
    // itself is covered by the agent's own fail-closed tests.
    #[cfg(feature = "spec-write-agent")]
    {
        cfgs.sandboxes.sandbox_enabled = true;
    }
    let pool = EgressPool::new();
    for d in AGENT_DESCRIPTORS {
        let agent = (d.build)(&cfgs, &pool)
            .unwrap_or_else(|e| panic!("descriptor {} build() failed: {e}", d.id));
        assert_eq!(
            agent.name(),
            d.id,
            "descriptor {} built an agent with name() = {}",
            d.id,
            agent.name()
        );
        // Stage 1: the descriptor's declared fencing policy
        // and the built agent's `untrusted_output()` must never
        // drift. Migrated agents implement the method as
        // `Self::DESCRIPTOR.untrusted_output` (compile-enforced);
        // this assertion also catches a hand-written override that
        // contradicts the `untrusted:` declaration on a default-arm
        // descriptor.
        assert_eq!(
            agent.untrusted_output(),
            d.untrusted_output,
            "descriptor {} declares untrusted_output={} but the built \
             agent returns {} — the declaration site and the enforcement \
             point must agree",
            d.id,
            d.untrusted_output,
            agent.untrusted_output()
        );
    }
}

/// The local-fs descriptors must refuse to register when
/// `allowed_roots` is empty (feature disabled) — the build
/// closure returns `Err` and the registry skips the agents
/// with a warning instead of exposing disk-accessing tools.
/// Covers the `local-write-agent` descriptors too (that feature
/// implies `local-fs-agent`, so this test compiles whenever the
/// write tools are compiled in).
#[cfg(feature = "local-fs-agent")]
#[test]
fn local_fs_descriptors_refuse_empty_allowed_roots() {
    let cfgs = AgentConfigs::default();
    let pool = EgressPool::new();
    for d in AGENT_DESCRIPTORS {
        if d.feature == "local-fs-agent" || d.feature == "local-write-agent" {
            assert!(
                (d.build)(&cfgs, &pool).is_err(),
                "descriptor {} must refuse an empty allowed_roots",
                d.id
            );
        }
    }
}

/// Same fail-closed posture for `local_exec`: an empty `allowed_roots` must make the descriptor
/// refuse to build so the registry never exposes a tool that
/// could exec outside the sandbox.
#[cfg(feature = "local-exec-agent")]
#[test]
fn local_exec_descriptor_refuses_empty_allowed_roots() {
    let cfgs = AgentConfigs::default();
    let pool = EgressPool::new();
    for d in AGENT_DESCRIPTORS {
        if d.feature == "local-exec-agent" {
            assert!(
                (d.build)(&cfgs, &pool).is_err(),
                "descriptor {} must refuse an empty allowed_roots",
                d.id
            );
        }
    }
}

#[test]
fn descriptor_table_is_nonempty_when_any_feature_is_on() {
    // The `all-agents` meta-feature turns every per-agent
    // feature on. The CI default build runs with
    // --features all-agents,test/,so AGENT_DESCRIPTORS must
    // be non-empty there. If the meta-feature is dropped
    // (e.g. a contributor built only `--features agent` for
    // a faster check), the assertion is best-effort and
    // stays harmless.
    #[cfg(all(
        feature = "all-agents",
        any(
            feature = "web-agent",
            feature = "datetime-agent",
            feature = "weather-agent",
            feature = "stock-agent",
            feature = "calculate-agent",
            feature = "unit-convert-agent",
            feature = "wikipedia-agent",
            feature = "dictionary-agent",
        )
    ))]
    assert!(
        !AGENT_DESCRIPTORS.is_empty(),
        "AGENT_DESCRIPTORS must list at least one agent when all-agents is on"
    );
}

/// the `load_skill` / `save_skill`
/// descriptors register when the `skills-agent` feature is on and
/// build only while `[skills].enabled` is true
/// (`SKILLS_ENABLED=false` makes the build refuse so the registry
/// skips both agents — same warn-and-skip path as the local-fs
/// fail-closed gate).
#[cfg(feature = "skills-agent")]
#[test]
fn skills_descriptors_build_only_when_subsystem_enabled() {
    let pool = EgressPool::new();
    let mut cfgs = AgentConfigs::default();
    for d in AGENT_DESCRIPTORS {
        if d.feature == "skills-agent" {
            assert!(
                matches!(d.id, "load_skill" | "save_skill"),
                "unexpected skills-agent descriptor id: {}",
                d.id
            );
            let agent = (d.build)(&cfgs, &pool)
                .unwrap_or_else(|e| panic!("descriptor {} must build when enabled: {e}", d.id));
            assert_eq!(agent.name(), d.id);
            cfgs.skills.enabled = false;
            assert!(
                (d.build)(&cfgs, &pool).is_err(),
                "descriptor {} must refuse to build when SKILLS_ENABLED=false",
                d.id
            );
            cfgs.skills.enabled = true;
        }
    }
}

/// Stage 2: the descriptor's declared `confirm` policy and the built
/// agent's enforcement must never drift — the declaration site is the
/// reviewable policy surface, the enforcement is the trait method.
///
/// `OnArgs` agents are argument-aware (allowlist, argv, tool
/// annotations): their decision depends on the call, so the drift
/// check only pins the declarative policies. A descriptor flipped to
/// `Never` while its agent still asks (or the reverse) trips this
/// test.
#[test]
fn confirm_policy_declaration_matches_enforcement() {
    #[cfg_attr(not(feature = "local-fs-agent"), allow(unused_mut))]
    let mut cfgs = AgentConfigs::default();
    #[cfg(feature = "local-fs-agent")]
    {
        cfgs.local_fs.allowed_roots = vec![std::env::temp_dir()];
    }
    #[cfg(feature = "stock-agent")]
    {
        cfgs.stock.api_key = "descriptor-table-test-key".to_string();
    }
    #[cfg(feature = "spec-write-agent")]
    {
        cfgs.sandboxes.sandbox_enabled = true;
    }
    let pool = EgressPool::new();
    let dummy_ctx = UserContext::for_tests(Uuid::nil(), crate::ServiceRegistry::empty().into_arc());
    for d in AGENT_DESCRIPTORS {
        let agent = (d.build)(&cfgs, &pool)
            .unwrap_or_else(|e| panic!("descriptor {} build() failed: {e}", d.id));
        let decision = agent.requires_confirmation(&dummy_ctx, &Value::Null);
        match d.confirm {
            ConfirmPolicy::Never => assert!(
                decision.is_allowed(),
                "descriptor {} declares confirm=never but the built agent \
                 requires confirmation: {decision:?}",
                d.id
            ),
            ConfirmPolicy::Always | ConfirmPolicy::OnRead | ConfirmPolicy::OnWrite => {
                assert!(
                    matches!(decision, ConfirmationDecision::NeedsConfirmation { .. }),
                    "descriptor {} declares confirm={:?} but the built agent \
                     allows the call without confirmation: {decision:?}",
                    d.id,
                    d.confirm
                );
            }
            ConfirmPolicy::OnArgs => {
                // Argument-aware: any posture is valid for a fixed
                // argument set; the declaration documents the intent.
            }
        }
    }
}

/// The `ConfirmPolicy` wire format: snake_case strings (surfaced by
/// `GET /v1/agents` as `confirm_policy`) and a matching `as_str`.
#[test]
fn confirm_policy_wire_format() {
    let cases = [
        (ConfirmPolicy::Never, "never"),
        (ConfirmPolicy::Always, "always"),
        (ConfirmPolicy::OnRead, "on_read"),
        (ConfirmPolicy::OnWrite, "on_write"),
        (ConfirmPolicy::OnArgs, "on_args"),
    ];
    for (policy, wire) in cases {
        assert_eq!(policy.as_str(), wire);
        let json = serde_json::to_string(&policy).unwrap();
        assert_eq!(json, format!("\"{wire}\""));
        let back: ConfirmPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(back, policy);
    }
}

/// [`baseline_confirmation`] maps every declarative policy to the
/// decision the enforcement test above pins.
#[test]
fn baseline_confirmation_maps_each_policy() {
    assert!(baseline_confirmation(ConfirmPolicy::Never, "demo").is_allowed());
    for policy in [
        ConfirmPolicy::Always,
        ConfirmPolicy::OnRead,
        ConfirmPolicy::OnWrite,
    ] {
        match baseline_confirmation(policy, "demo") {
            ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("demo"), "reason names the agent: {reason}");
            }
            ConfirmationDecision::Allow => {
                panic!("{policy:?} must require confirmation, got Allow")
            }
        }
    }
    // `OnArgs` is the argument-aware posture: the baseline is a
    // fixed default-deny marker (the agent's custom impl refines on
    // top), not an agent-specific reason.
    match baseline_confirmation(ConfirmPolicy::OnArgs, "demo") {
        ConfirmationDecision::NeedsConfirmation { reason } => {
            assert!(reason.contains("default-deny"), "got {reason}");
        }
        ConfirmationDecision::Allow => panic!("OnArgs baseline must require confirmation"),
    }
}

/// Stage-2 probe agents: one per macro arm, used to pin the
/// `confirm:` clause parsing and the `OnArgs` default.
struct PolicyProbeAgent;

#[async_trait::async_trait]
impl Agent for PolicyProbeAgent {
    fn name(&self) -> &str {
        "policy_probe"
    }
    fn description(&self) -> &str {
        "test stub"
    }
    fn parameters_schema(&self) -> Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Ok("{}".into())
    }
}

// Default arm: no `confirm:` clause → `OnArgs` (the safest default,
// preserving the pre-stage-2 custom impls).
crate::agents::agent_descriptor!(
    PolicyProbeAgent,
    "policy_probe",
    "test-feature",
    |_cfgs, _pool| { Ok(Box::new(PolicyProbeAgent)) }
);

// Explicit `confirm:` clause, no `untrusted:` clause.
crate::agents::agent_descriptor!(
    PolicyProbeAgent,
    DESCRIPTOR_EXPLICIT,
    "policy_probe_explicit",
    "test-feature",
    confirm: Never,
    |_cfgs, _pool| { Ok(Box::new(PolicyProbeAgent)) }
);

// Both clauses: `untrusted:` and `confirm:`.
crate::agents::agent_descriptor!(
    PolicyProbeAgent,
    DESCRIPTOR_BOTH,
    "policy_probe_both",
    "test-feature",
    untrusted: false,
    confirm: OnRead,
    |_cfgs, _pool| { Ok(Box::new(PolicyProbeAgent)) }
);

#[test]
fn agent_descriptor_macro_confirm_clause() {
    // Read the consts through locals: asserting directly on a const
    // field trips `clippy::assertions_on_constants`.
    let default_desc = PolicyProbeAgent::DESCRIPTOR;
    let explicit_desc = PolicyProbeAgent::DESCRIPTOR_EXPLICIT;
    let both_desc = PolicyProbeAgent::DESCRIPTOR_BOTH;
    assert_eq!(
        default_desc.confirm,
        ConfirmPolicy::OnArgs,
        "the default arm must declare OnArgs"
    );
    assert!(default_desc.untrusted_output);
    assert_eq!(explicit_desc.confirm, ConfirmPolicy::Never);
    assert!(explicit_desc.untrusted_output);
    assert_eq!(both_desc.confirm, ConfirmPolicy::OnRead);
    assert!(!both_desc.untrusted_output);
}

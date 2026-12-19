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

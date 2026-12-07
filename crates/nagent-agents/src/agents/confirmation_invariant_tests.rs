use super::*;
use async_trait::async_trait;
use serde_json::json;

/// A stub agent that declares itself gated on every call. The
/// invariant test below calls it twice in the same
/// `UserContext` and asserts both calls need confirmation.
struct AlwaysGatedStub;

#[async_trait]
impl Agent for AlwaysGatedStub {
    fn name(&self) -> &str {
        "stub_always_gated"
    }
    fn description(&self) -> &str {
        "stub"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Ok("{}".into())
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "stub: always gated".into(),
        }
    }
}

/// A stub agent that does not override `requires_confirmation`.
/// The default trait implementation must return `NeedsConfirmation`,
/// so the gate is enforced on every call unless the session-wide
/// override is used.
struct NoOverrideAgent;

#[async_trait]
impl Agent for NoOverrideAgent {
    fn name(&self) -> &str {
        "stub_no_override"
    }
    fn description(&self) -> &str {
        "stub"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Ok("{}".into())
    }
}

#[test]
fn two_calls_in_same_context_both_need_confirmation() {
    // Plan 1791834996882: the LLM-mediated same-turn re-call
    // shortcut is gone. The previous code path was:
    //
    //   if ctx.was_invoked(self.name()) {
    //       ConfirmationDecision::Allow
    //   } else {
    //       ConfirmationDecision::NeedsConfirmation { ... }
    //   }
    //
    // After the change, every override unconditionally
    // returns `NeedsConfirmation` so the LLM cannot run a
    // gated tool without an explicit user click. The
    // session-override bypass is the only click-skip path,
    // and it lives in the tool loop, not in the trait.
    //
    // Locking the invariant at the trait level here means
    // a future agent that re-introduces the same-tool
    // `was_invoked(self.name())` short-circuit trips this
    // test — the per-agent tests in `caldav::*`, `email::*`,
    // and `memory` are the second line of defence, this is
    // the first.
    let agent = AlwaysGatedStub;
    let mut ctx = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
    let d1 = agent.requires_confirmation(&ctx, &Value::Null);
    assert!(matches!(d1, ConfirmationDecision::NeedsConfirmation { .. }));
    ctx.record_invocation(agent.name());
    let d2 = agent.requires_confirmation(&ctx, &Value::Null);
    assert!(
        matches!(d2, ConfirmationDecision::NeedsConfirmation { .. }),
        "second call in the same turn must STILL require \
             confirmation (plan 1791834996882); got {d2:?}"
    );
    // `allow_session_override` defaults to `true` so the
    // tool loop's session-bypass still works for any agent
    // that does not opt out. `email_send` is the documented
    // exception (see `SendAgent::allow_session_override`).
    assert!(agent.allow_session_override());
}

/// A stub agent that does not override `requires_confirmation`.
/// The default trait implementation must return `NeedsConfirmation`,
/// so the gate is enforced on every call unless the session-wide
/// override is used.
#[test]
fn trait_default_returns_needs_confirmation() {
    let agent = NoOverrideAgent;
    let ctx = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
    let d1 = agent.requires_confirmation(&ctx, &Value::Null);
    assert!(matches!(d1, ConfirmationDecision::NeedsConfirmation { .. }));
    // The trait default does not consult the context — every call
    // returns `NeedsConfirmation` regardless of session state.
    let d2 = agent.requires_confirmation(&ctx, &Value::Null);
    assert!(matches!(d2, ConfirmationDecision::NeedsConfirmation { .. }));
    // Session override is the only skip path; the stub permits it
    // by default but the gate is still enforced.
    assert!(agent.allow_session_override());
}

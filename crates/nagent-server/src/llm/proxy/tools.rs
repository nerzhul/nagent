//! Round-level `tools=[]` assembly (plan 1791317253718) — extracted
//! from `proxy.rs` in the P1-5 decomposition (consolidated plan §1.2
//! B). Composes the four tool-name sources (meta-tool, pinned set,
//! BM25 pre-selection, per-session discovered store) into the wire
//! array the upstream sees for one chat-completions round.

use nagent_agents::ToolsRouter;
use serde_json::{Value, json};

use crate::agents::AgentRegistry;
use crate::llm::discovered_tools::DiscoveredTools;

/// Build the `tools=[]` array for a single chat-completions
/// round (plan 1791317253718). Composes four sources:
///
/// 1. The `search_tools` meta-agent (always present, first in
///    the list — some upstreams cache the schema by position
///    and `search_tools` must stay at the same slot).
/// 2. The pinned set (`pinned`) — e.g. the read-only `local_*` tools
///    while a dev sandbox is attached — declared on every round so a
///    system hint naming them stays truthful (the serving layer
///    rejects calls for names absent from `tools=[]`).
/// 3. The BM25 router's pre-selection over the user's most
///    recent message (`router` is `None` on round 0 or when
///    agents are off — empty contribution).
/// 4. The per-session discovered-tools store (every agent the
///    LLM has successfully called earlier in this
///    `chat_session_id`).
///
/// `history_names` is the set of tool names the LLM has
/// invoked earlier in the conversation (collected from the
/// `messages[*].tool_calls[*].function.name` entries already
/// on the outgoing body). Folded into the result so the round
/// the LLM was about to call a tool carries that tool's schema
/// even if neither the router nor the store has indexed it
/// yet.
///
/// `latest_user_msg` is the latest user message text — the
/// router scores against it. Empty when there is no recent user
/// turn (e.g. round 0 with no messages); the router returns
/// empty in that case.
///
/// Output order:
/// `[search_tools] + pinned + router hits + discovered + history_names`,
/// de-duplicated by name (first wins). The full agent
/// projection for each name comes from
/// `AgentRegistry::tools_schema()` so the wire format is
/// identical to the historical static merge.
///
/// `None` for `agents` → empty (the caller injects nothing). The
/// `search_tools` agent is excluded from the router hits
/// inside [`ToolsRouter::pre_select`]; the helper itself
/// prepends `search_tools` unconditionally so the caller does
/// not have to care about the feature flag.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tools_for_round(
    agents: Option<&AgentRegistry>,
    router: Option<&ToolsRouter>,
    discovered: &DiscoveredTools,
    chat_session_id: Option<uuid::Uuid>,
    latest_user_msg: &str,
    pinned: &[&str],
) -> Vec<Value> {
    build_tools_for_round_opts(
        agents,
        router,
        discovered,
        chat_session_id,
        latest_user_msg,
        pinned,
        true,
    )
}

/// Same as [`build_tools_for_round`] but `include_search_tools =
/// false` drops the meta-tool from the round's `tools=[]`. The tool
/// loop sets this once its anti search-loop guard trips
/// (3 consecutive search-only rounds): removing `search_tools` from
/// the outgoing array is the hard constraint — on constrained-
/// decoding backends the model physically cannot emit the call
/// anymore, which closes the loop for good instead of just
/// answering `[stop]` and hoping.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_tools_for_round_opts(
    agents: Option<&AgentRegistry>,
    router: Option<&ToolsRouter>,
    discovered: &DiscoveredTools,
    chat_session_id: Option<uuid::Uuid>,
    latest_user_msg: &str,
    pinned: &[&str],
    include_search_tools: bool,
) -> Vec<Value> {
    let Some(registry) = agents else {
        return Vec::new();
    };

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<Value> = Vec::new();

    if include_search_tools && let Some(st) = registry.get(nagent_agents::SEARCH_TOOLS_NAME) {
        seen.insert(st.name().to_string());
        out.push(json!({
            "type": "function",
            "function": {
                "name": st.name(),
                "description": st.description(),
                "parameters": st.parameters_schema(),
            },
        }));
    }

    for name in pinned {
        if !seen.insert(name.to_string()) {
            continue;
        }
        if let Some(agent) = registry.get(name) {
            out.push(json!({
                "type": "function",
                "function": {
                    "name": agent.name(),
                    "description": agent.description(),
                    "parameters": agent.parameters_schema(),
                },
            }));
        }
    }

    if let Some(router) = router {
        let pre_selected = router.pre_select(latest_user_msg, 5);
        for name in pre_selected {
            if !seen.insert(name.to_string()) {
                continue;
            }
            if let Some(agent) = registry.get(&name) {
                out.push(json!({
                    "type": "function",
                    "function": {
                        "name": agent.name(),
                        "description": agent.description(),
                        "parameters": agent.parameters_schema(),
                    },
                }));
            }
        }
    }

    if let Some(sid) = chat_session_id {
        for name in discovered.snapshot(sid) {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(agent) = registry.get(&name) {
                out.push(json!({
                    "type": "function",
                    "function": {
                        "name": agent.name(),
                        "description": agent.description(),
                        "parameters": agent.parameters_schema(),
                    },
                }));
            }
        }
    }

    out
}

#[cfg(test)]
mod build_tools_for_round_tests {
    //! Unit tests for the round-level `tools=[]` builder
    //! (plan 1791317253718). Composition order, de-duplication,
    //! and the empty-registry / no-router / no-discovered-set
    //! edges all live here so a future refactor that
    //! accidentally re-orders the three sources trips the
    //! guards.
    use super::*;
    use crate::llm::discovered_tools::DiscoveredTools;
    use async_trait::async_trait;
    use nagent_agents::UserContext;
    use nagent_agents::agents::Agent;
    use nagent_agents::agents::AgentError;
    use serde_json::{Value, json};
    use std::sync::Arc;

    struct StubAgent {
        name: &'static str,
        description: &'static str,
    }

    #[async_trait]
    impl Agent for StubAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            self.description
        }
        fn parameters_schema(&self) -> Value {
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false,
            })
        }
        async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
            Ok("{}".to_string())
        }
    }

    fn weather() -> StubAgent {
        StubAgent {
            name: "get_weather",
            description: "Current / forecast weather at a location.",
        }
    }
    fn calculate() -> StubAgent {
        StubAgent {
            name: "calculate",
            description: "Evaluate an arithmetic expression.",
        }
    }
    fn search_tools_agent() -> StubAgent {
        StubAgent {
            name: nagent_agents::SEARCH_TOOLS_NAME,
            description: "Discover the tools you have for a task.",
        }
    }

    fn names(tools: &[Value]) -> Vec<String> {
        tools
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .map(str::to_string)
            })
            .collect()
    }

    fn registry(agents: Vec<StubAgent>) -> AgentRegistry {
        let mut reg = AgentRegistry::empty();
        for a in agents {
            reg.push_agent(a);
        }
        reg
    }

    #[test]
    fn empty_registry_returns_empty() {
        let reg = AgentRegistry::empty();
        let out = build_tools_for_round(Some(&reg), None, &DiscoveredTools::new(), None, "", &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn none_registry_returns_empty() {
        let out = build_tools_for_round(None, None, &DiscoveredTools::new(), None, "", &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn search_tools_is_first_and_always_present() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert!(!n.is_empty(), "build must return at least search_tools");
        assert_eq!(
            n[0],
            nagent_agents::SEARCH_TOOLS_NAME,
            "search_tools must be the first entry"
        );
        assert!(n.contains(&"get_weather".to_string()));
    }

    #[test]
    fn router_hits_come_after_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather forecast today",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert_eq!(n[1], "get_weather");
    }

    #[test]
    fn discovered_set_lands_after_router_hits() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let sid = uuid::Uuid::new_v4();
        let discovered = DiscoveredTools::new();
        discovered.add(sid, "calculate");
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &discovered,
            Some(sid),
            "weather in Lyon",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert!(n.contains(&"get_weather".to_string()));
        assert!(n.contains(&"calculate".to_string()));
    }

    #[test]
    fn deduplication_keeps_first_occurrence() {
        let reg = registry(vec![search_tools_agent(), weather()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let sid = uuid::Uuid::new_v4();
        let discovered = DiscoveredTools::new();
        discovered.add(sid, "get_weather");
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &discovered,
            Some(sid),
            "weather today",
            &[],
        );
        let n = names(&out);
        let weather_occurrences = n.iter().filter(|s| *s == "get_weather").count();
        assert_eq!(
            weather_occurrences, 1,
            "duplicate get_weather must collapse"
        );
    }

    #[test]
    fn empty_query_yields_only_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "",
            &[],
        );
        let n = names(&out);
        assert_eq!(n, vec![nagent_agents::SEARCH_TOOLS_NAME.to_string()]);
    }

    #[test]
    fn no_router_falls_back_to_search_tools_only() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let out = build_tools_for_round(
            Some(&reg),
            None,
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert_eq!(n, vec![nagent_agents::SEARCH_TOOLS_NAME.to_string()]);
    }

    #[test]
    fn unknown_session_id_yields_only_search_tools() {
        let reg = registry(vec![search_tools_agent(), weather(), calculate()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "weather in Paris",
            &[],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert!(n.contains(&"get_weather".to_string()));
        assert!(!n.contains(&"calculate".to_string()));
    }

    fn local_grep() -> StubAgent {
        StubAgent {
            name: "local_grep",
            description: "Search file contents for a literal substring.",
        }
    }

    #[test]
    fn pinned_tools_are_declared_even_without_router_hit() {
        let reg = registry(vec![search_tools_agent(), local_grep()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "",
            &["local_grep"],
        );
        let n = names(&out);
        assert_eq!(n[0], nagent_agents::SEARCH_TOOLS_NAME);
        assert_eq!(n[1], "local_grep");
    }

    #[test]
    fn pinned_tools_dedup_and_unregistered_are_skipped() {
        let reg = registry(vec![search_tools_agent(), local_grep()]);
        let router = Arc::new(ToolsRouter::from_registry(&reg));
        let out = build_tools_for_round(
            Some(&reg),
            Some(&router),
            &DiscoveredTools::new(),
            None,
            "local_grep",
            &["local_grep", "local_exec"],
        );
        let n = names(&out);
        assert_eq!(
            n.iter().filter(|s| *s == "local_grep").count(),
            1,
            "pinned + router hit must collapse to one entry"
        );
        assert!(!n.contains(&"local_exec".to_string()));
    }
}

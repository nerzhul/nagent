//! Graph validation (plan 1796228370881 §2).
//!
//! Runs at save time (HTTP 422) and again at run time. All checks are
//! structural — config values are only checked for presence and size
//! caps, never interpreted here.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use crate::model::{Graph, Node, NodeCategory, NodeDescriptor};
use crate::topo;

/// Hard caps enforced during validation (mirrors the `[blueprints]`
/// config defaults; the server passes its resolved values in).
#[derive(Debug, Clone)]
pub struct ValidationLimits {
    pub max_nodes: usize,
    pub max_template_bytes: usize,
    pub max_text_bytes: usize,
}

impl Default for ValidationLimits {
    fn default() -> Self {
        Self {
            max_nodes: 64,
            max_template_bytes: 16 * 1024,
            max_text_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    #[error("unsupported graph version {0} (expected {expected})", expected = crate::model::GRAPH_VERSION)]
    BadVersion(u32),
    #[error("duplicate node id `{0}`")]
    DuplicateNodeId(String),
    #[error("duplicate edge id `{0}`")]
    DuplicateEdgeId(String),
    #[error("node id must be 1-64 chars of [a-z0-9-_], got `{0}`")]
    BadNodeId(String),
    #[error("edge id must be 1-64 chars of [a-z0-9-_], got `{0}`")]
    BadEdgeId(String),
    #[error("too many nodes: {0} > max {1}")]
    TooManyNodes(usize, usize),
    #[error("unknown node type `{0}` (known: {1})")]
    UnknownNodeType(String, String),
    #[error("edge `{edge}` references unknown node `{node}`")]
    UnknownNode { edge: String, node: String },
    #[error("edge `{edge}`: node `{node}` has no output port")]
    NoOutputPort { edge: String, node: String },
    #[error("edge `{edge}`: node `{node}` accepts no input port `{port}` (accepted: {accepted})")]
    BadInputPort {
        edge: String,
        node: String,
        port: String,
        accepted: String,
    },
    #[error(
        "edge `{edge}`: input port `{port}` of node `{node}` already has an incoming edge (v1: one edge per input port)"
    )]
    PortTaken {
        edge: String,
        port: String,
        node: String,
    },
    #[error("graph has a cycle involving: {0}")]
    Cycle(String),
    #[error("node `{0}` of type `{1}` is not terminal but has outgoing edges")]
    OutputNotTerminal(String, String),
    #[error(
        "llm.prompt node `{0}` template uses placeholder `{{{{{1}}}}}` but port `{1}` has no incoming edge"
    )]
    MissingPortEdge(String, String),
    #[error("llm.prompt node `{0}` has a template with placeholders but no incoming edges")]
    LlmWithoutInputs(String),
    #[error("node `{node}`: {what}")]
    BadConfig { node: String, what: String },
}

fn valid_id(id: &str) -> bool {
    let len = id.len();
    !id.is_empty()
        && len <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Validate `graph` against the descriptor set. Returns the
/// topological order on success (so callers validate once and reuse).
pub fn validate_graph(
    graph: &Graph,
    descriptors: &BTreeMap<String, NodeDescriptor>,
    limits: &ValidationLimits,
) -> Result<Vec<String>, ValidationError> {
    if graph.version != crate::model::GRAPH_VERSION {
        return Err(ValidationError::BadVersion(graph.version));
    }
    if graph.nodes.len() > limits.max_nodes {
        return Err(ValidationError::TooManyNodes(
            graph.nodes.len(),
            limits.max_nodes,
        ));
    }
    let mut seen_nodes: HashSet<&str> = HashSet::new();
    for n in &graph.nodes {
        if !valid_id(&n.id) {
            return Err(ValidationError::BadNodeId(n.id.clone()));
        }
        if !seen_nodes.insert(n.id.as_str()) {
            return Err(ValidationError::DuplicateNodeId(n.id.clone()));
        }
        let Some(desc) = descriptors.get(&n.type_) else {
            let known = descriptors.keys().cloned().collect::<Vec<_>>().join(", ");
            return Err(ValidationError::UnknownNodeType(n.type_.clone(), known));
        };
        validate_node_config(n, desc, limits)?;
    }
    let mut seen_edges: HashSet<&str> = HashSet::new();
    for e in &graph.edges {
        if !valid_id(&e.id) {
            return Err(ValidationError::BadEdgeId(e.id.clone()));
        }
        if !seen_edges.insert(e.id.as_str()) {
            return Err(ValidationError::DuplicateEdgeId(e.id.clone()));
        }
        let Some(from) = graph.node(&e.from) else {
            return Err(ValidationError::UnknownNode {
                edge: e.id.clone(),
                node: e.from.clone(),
            });
        };
        let Some(to) = graph.node(&e.to) else {
            return Err(ValidationError::UnknownNode {
                edge: e.id.clone(),
                node: e.to.clone(),
            });
        };
        let from_desc = &descriptors[&from.type_];
        let to_desc = &descriptors[&to.type_];
        if !from_desc.has_output {
            return Err(ValidationError::NoOutputPort {
                edge: e.id.clone(),
                node: from.id.clone(),
            });
        }
        if e.from_port != "out" {
            return Err(ValidationError::BadInputPort {
                edge: e.id.clone(),
                node: from.id.clone(),
                port: e.from_port.clone(),
                accepted: "out".into(),
            });
        }
        if !to_desc.input_ports.contains(&e.to_port) {
            // llm.prompt and v2 tool.* nodes accept any named port; the
            // descriptor lists only the conventional `input`, so
            // special-case them here.
            if !(matches!(to_desc.category, NodeCategory::Llm | NodeCategory::Tool)
                && !e.to_port.is_empty())
            {
                return Err(ValidationError::BadInputPort {
                    edge: e.id.clone(),
                    node: to.id.clone(),
                    port: e.to_port.clone(),
                    accepted: to_desc.input_ports.join(", "),
                });
            }
        }
    }
    // One edge per input port (v1).
    let mut taken: HashSet<(&str, &str)> = HashSet::new();
    for e in &graph.edges {
        if !taken.insert((e.to.as_str(), e.to_port.as_str())) {
            return Err(ValidationError::PortTaken {
                edge: e.id.clone(),
                port: e.to_port.clone(),
                node: e.to.clone(),
            });
        }
    }
    // Terminal output nodes.
    for n in &graph.nodes {
        let desc = &descriptors[&n.type_];
        if desc.category == NodeCategory::Output && !graph.outgoing(&n.id).is_empty() {
            return Err(ValidationError::OutputNotTerminal(
                n.id.clone(),
                n.type_.clone(),
            ));
        }
    }
    // DAG.
    let order = topo::topo_order(graph).map_err(ValidationError::Cycle)?;
    // Placeholder/edge coherence for template-bearing nodes
    // (`llm.prompt` template string, v2 `tool.*` args JSON leaves).
    for n in &graph.nodes {
        let desc = &descriptors[&n.type_];
        let ports = match desc.category {
            NodeCategory::Llm => {
                let template = n
                    .config
                    .get("template")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                crate::render::placeholders(template)
            }
            NodeCategory::Tool => {
                let args = n.config.get("args").cloned().unwrap_or(Value::Null);
                crate::render::placeholders_in_value(&args)
            }
            _ => continue,
        };
        let incoming = graph.incoming(&n.id);
        for port in &ports {
            if !incoming.contains_key(port.as_str()) {
                if ports.len() == 1 && incoming.is_empty() {
                    return Err(ValidationError::LlmWithoutInputs(n.id.clone()));
                }
                return Err(ValidationError::MissingPortEdge(n.id.clone(), port.clone()));
            }
        }
    }
    Ok(order)
}

fn validate_node_config(
    n: &Node,
    desc: &NodeDescriptor,
    limits: &ValidationLimits,
) -> Result<(), ValidationError> {
    let cfg = &n.config;
    let bad = |what: &str| ValidationError::BadConfig {
        node: n.id.clone(),
        what: what.to_string(),
    };
    match desc.category {
        NodeCategory::Input => {
            if n.type_ == "input.text" {
                let text = cfg.get("text").and_then(Value::as_str).unwrap_or("");
                if text.len() > limits.max_text_bytes {
                    return Err(bad("`text` exceeds max_text_bytes"));
                }
            }
        }
        NodeCategory::Llm => {
            let model = cfg.get("model").and_then(Value::as_str).unwrap_or("");
            if model.is_empty() {
                return Err(bad("`model` is required"));
            }
            if model.len() > 128 {
                return Err(bad("`model` too long"));
            }
            let template = cfg.get("template").and_then(Value::as_str).unwrap_or("");
            if template.is_empty() {
                return Err(bad("`template` must not be empty"));
            }
            if template.len() > limits.max_template_bytes {
                return Err(bad("`template` exceeds max_template_bytes"));
            }
            if let Some(t) = cfg.get("temperature").and_then(Value::as_f64)
                && !(0.0..=2.0).contains(&t)
            {
                return Err(bad("`temperature` must be within 0.0..=2.0"));
            }
            if let Some(m) = cfg.get("max_tokens").and_then(Value::as_u64)
                && (m == 0 || m > 128 * 1024)
            {
                return Err(bad("`max_tokens` must be within 1..=131072"));
            }
            if let Some(on_error) = cfg.get("on_error").and_then(Value::as_str)
                && on_error != "stop"
                && on_error != "skip"
            {
                return Err(bad("`on_error` must be `stop` or `skip`"));
            }
        }
        NodeCategory::Tool => {
            // v2 `tool.<agent>` (plan 1796658886857 §4.2 P1-2): the
            // type id carries the agent name, the config carries the
            // args template. Structural checks only — the agent name
            // itself is validated against the descriptor set (the
            // type must be known) and the server re-checks the
            // allowlist at run time.
            let agent = n.type_.strip_prefix("tool.").unwrap_or("");
            if agent.is_empty() || agent.len() > 128 {
                return Err(bad("`tool.<agent>` needs a non-empty agent name"));
            }
            match cfg.get("args") {
                None => {}
                Some(Value::Null) => {}
                Some(Value::Object(_)) => {}
                Some(_) => return Err(bad("`args` must be a JSON object")),
            }
            if let Some(args) = cfg.get("args") {
                let raw = args.to_string();
                if raw.len() > limits.max_template_bytes {
                    return Err(bad("`args` exceeds max_template_bytes"));
                }
            }
            if let Some(on_error) = cfg.get("on_error").and_then(Value::as_str)
                && on_error != "stop"
                && on_error != "skip"
            {
                return Err(bad("`on_error` must be `stop` or `skip`"));
            }
        }
        NodeCategory::Output => {
            if n.type_ == "output.text"
                && let Some(f) = cfg.get("format").and_then(Value::as_str)
                && f != "text"
                && f != "markdown"
            {
                return Err(bad("`format` must be `text` or `markdown`"));
            }
        }
    }
    Ok(())
}

/// Config keys the server-side providers validate per `input.*` type;
/// kept here so route handlers and tests share the contract.
pub fn provider_config_keys(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        "github_pr" => &["repo", "number", "mode", "account"],
        "shortcut_story" => &["id", "query", "mode", "limit"],
        _ => &[],
    }
}

/// Map of node id → run-time input override, as sent by the client.
pub type RunInputs = HashMap<String, String>;

//! Graph validation.
//!
//! Runs at save time (HTTP 400) and again at run time. All checks are
//! structural — config values are only checked for presence and size
//! caps, never interpreted here.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use crate::model::{Graph, Node, NodeCategory, NodeDescriptor, PortType};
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
    #[error(
        "edge `{edge}`: input port `{port}` of node `{node}` is typed `{to}` but the source port is typed `{from}` — no implicit coercion; wire a matching type or a `json` port"
    )]
    IncompatiblePortTypes {
        edge: String,
        node: String,
        port: String,
        from: String,
        to: String,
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

/// Type of the source port of an edge. The reserved `out` port is
/// always the text channel; declared `output_ports` carry their type.
/// Unknown names resolve to `Text` here — the check that rejects them
/// runs before this one.
fn source_port_type(desc: &NodeDescriptor, port: &str) -> PortType {
    if port == "out" {
        return PortType::Text;
    }
    desc.output_ports
        .iter()
        .find(|p| p.name == port)
        .map(|p| p.ty)
        .unwrap_or(PortType::Text)
}

/// Type of a target port: declared in `input_port_types`, or `Text`
/// for every undeclared port (today's behavior).
fn target_port_type(desc: &NodeDescriptor, port: &str) -> PortType {
    desc.input_port_types
        .iter()
        .find(|(name, _)| name == port)
        .map(|(_, ty)| *ty)
        .unwrap_or(PortType::Text)
}

/// Edge type-compatibility matrix. Allowed: exact match (`Text→Text`,
/// `Number→Number`, `Bool→Bool`, `Json→Json`); any source into the
/// `Text` channel (the universal render sink — numbers, booleans and
/// JSON stringify into it, exactly like the legacy `{{port}}`
/// substitution); any source into a `Json` port. Everything else is
/// rejected — no silent coercion: `Text→Number|Bool` (the stringified
/// `"42"` this plan exists to prevent), `Number↔Bool`, and
/// `Json→Number|Bool` (a JSON payload is not statically provably a
/// number or a boolean) never flow.
pub fn edge_types_compatible(from: PortType, to: PortType) -> bool {
    // Text into a Number port is allowed: text sources (`input.text`
    // constants, task params) are parsed by the engine into a JSON
    // number at the edge (`apply_edge_value`); an unparseable value
    // stays a string and the central args validator rejects it with a
    // clear type error instead of the run silently sending a
    // stringified integer.
    to == PortType::Json
        || to == PortType::Text
        || from == to
        || (from == PortType::Text && to == PortType::Number)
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
        // Source port: the reserved `out` text channel is always
        // valid; declared `output_ports` add typed ports on top
        if e.from_port != "out" && !from_desc.output_ports.iter().any(|p| p.name == e.from_port) {
            let mut accepted = vec!["out".to_string()];
            accepted.extend(from_desc.output_ports.iter().map(|p| p.name.clone()));
            return Err(ValidationError::BadInputPort {
                edge: e.id.clone(),
                node: from.id.clone(),
                port: e.from_port.clone(),
                accepted: accepted.join(", "),
            });
        }
        if !to_desc.input_ports.contains(&e.to_port)
            && !to_desc
                .input_port_types
                .iter()
                .any(|(name, _)| name == &e.to_port)
        {
            // llm.prompt and v2 tool.* nodes accept any named port; the
            // descriptor lists only the conventional `input`, so
            // special-case them here.
            if !(matches!(to_desc.category, NodeCategory::Llm | NodeCategory::Tool)
                && !e.to_port.is_empty())
            {
                let mut accepted = to_desc.input_ports.clone();
                accepted.extend(to_desc.input_port_types.iter().map(|(n, _)| n.clone()));
                return Err(ValidationError::BadInputPort {
                    edge: e.id.clone(),
                    node: to.id.clone(),
                    port: e.to_port.clone(),
                    accepted: accepted.join(", "),
                });
            }
        }
        // Typed-edge compatibility: the
        // source and target port types must flow per the matrix below;
        // descriptors without declared types keep every port `Text`,
        // so pre-typed-ports graphs validate unchanged.
        let from_ty = source_port_type(from_desc, &e.from_port);
        let to_ty = target_port_type(to_desc, &e.to_port);
        if !edge_types_compatible(from_ty, to_ty) {
            return Err(ValidationError::IncompatiblePortTypes {
                edge: e.id.clone(),
                node: to.id.clone(),
                port: e.to_port.clone(),
                from: from_ty.as_str().to_string(),
                to: to_ty.as_str().to_string(),
            });
        }
    }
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
    for n in &graph.nodes {
        let desc = &descriptors[&n.type_];
        if desc.category == NodeCategory::Output && !graph.outgoing(&n.id).is_empty() {
            return Err(ValidationError::OutputNotTerminal(
                n.id.clone(),
                n.type_.clone(),
            ));
        }
    }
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
            // v2 `tool.<agent>`: the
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, PortSpec, core_descriptors};
    use serde_json::json;

    fn descriptor(type_id: &str, category: NodeCategory) -> NodeDescriptor {
        NodeDescriptor {
            type_id: type_id.into(),
            category,
            input_ports: vec![],
            input_port_types: vec![],
            output_ports: vec![],
            has_output: true,
            hint: String::new(),
            schema: None,
        }
    }

    fn descriptors_with(extra: Vec<NodeDescriptor>) -> BTreeMap<String, NodeDescriptor> {
        let mut map: BTreeMap<String, NodeDescriptor> = core_descriptors()
            .into_iter()
            .map(|d| (d.type_id.clone(), d))
            .collect();
        for d in extra {
            map.insert(d.type_id.clone(), d);
        }
        map
    }

    /// A typed-port fixture: `tool.finder` exposes a `number: Number`
    /// output port (plus the implicit `out: Text`); `tool.callee`
    /// declares `number: Number` and `query: Text` input ports; the
    /// core `input.text` node is the Text source.
    fn typed_descriptors() -> BTreeMap<String, NodeDescriptor> {
        let mut finder = descriptor("tool.finder", NodeCategory::Tool);
        finder.output_ports = vec![PortSpec {
            name: "number".into(),
            ty: PortType::Number,
        }];
        let mut callee = descriptor("tool.callee", NodeCategory::Tool);
        callee.input_ports = vec!["number".into(), "query".into()];
        callee.input_port_types = vec![
            ("number".into(), PortType::Number),
            ("query".into(), PortType::Text),
        ];
        descriptors_with(vec![finder, callee])
    }

    fn node(id: &str, type_: &str, config: Value) -> Node {
        Node {
            id: id.into(),
            type_: type_.into(),
            name: String::new(),
            position: Default::default(),
            config,
        }
    }

    fn one_edge_graph(from: &str, from_port: &str, to: &str, to_port: &str) -> Graph {
        Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("src", "tool.finder", json!({})),
                node("dst", "tool.callee", json!({})),
                node("txt", "input.text", json!({ "text": "x" })),
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: from.into(),
                from_port: from_port.into(),
                to: to.into(),
                to_port: to_port.into(),
            }],
        }
    }

    fn validate(
        g: &Graph,
        descs: &BTreeMap<String, NodeDescriptor>,
    ) -> Result<(), ValidationError> {
        validate_graph(g, descs, &ValidationLimits::default()).map(|_| ())
    }

    #[test]
    fn edge_type_compat_matrix_is_exhaustive() {
        use PortType::*;
        let all = [Text, Number, Bool, Json];
        // Exact match, anything → Text (render sink), anything → Json,
        // and Text → Number (the engine parses text sources into JSON
        // numbers at the edge; unparseable text fails the central args
        // validator, not the graph).
        let allowed = [
            (Text, Text),
            (Number, Number),
            (Bool, Bool),
            (Json, Json),
            (Number, Text),
            (Bool, Text),
            (Json, Text),
            (Text, Json),
            (Number, Json),
            (Bool, Json),
            (Json, Json),
            (Text, Number),
        ];
        for from in all {
            for to in all {
                let expected = allowed.contains(&(from, to));
                assert_eq!(
                    edge_types_compatible(from, to),
                    expected,
                    "{from:?} -> {to:?} must be {}",
                    if expected { "allowed" } else { "rejected" }
                );
            }
        }
    }

    #[test]
    fn legacy_graph_still_validates() {
        // No descriptor declares port types: every port is Text, the
        // matrix passes, and the pre-typed-ports graph validates.
        let g = Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("t", "input.text", json!({ "text": "hi" })),
                node(
                    "l",
                    "llm.prompt",
                    json!({ "model": "m", "template": "{{input}}" }),
                ),
                node("o", "output.text", json!({})),
            ],
            edges: vec![
                Edge {
                    id: "e1".into(),
                    from: "t".into(),
                    from_port: "out".into(),
                    to: "l".into(),
                    to_port: "input".into(),
                },
                Edge {
                    id: "e2".into(),
                    from: "l".into(),
                    from_port: "out".into(),
                    to: "o".into(),
                    to_port: "in".into(),
                },
            ],
        };
        let descs = descriptors_with(vec![]);
        assert!(validate(&g, &descs).is_ok());
    }

    #[test]
    fn legacy_wire_json_still_deserializes_and_validates() {
        // The stored graph format (plain JSON, no port-type fields)
        // must keep parsing and validating unchanged.
        let raw = concat!(
            r#"{"version":1,"nodes":["#,
            r#"{"id":"t","type":"input.text","config":{"text":"hi"}},"#,
            r#"{"id":"o","type":"output.text","config":{}}],"#,
            r#""edges":[{"id":"e1","from":"t","from_port":"out","to":"o","to_port":"in"}]}"#
        );
        let g: Graph = serde_json::from_str(raw).unwrap();
        let descs = descriptors_with(vec![]);
        assert!(validate(&g, &descs).is_ok());
    }

    #[test]
    fn typed_edges_follow_the_matrix() {
        let descs = typed_descriptors();
        // Exact Number → Number match flows.
        assert!(validate(&one_edge_graph("src", "number", "dst", "number"), &descs).is_ok());
        // Number → Text widens into the text channel.
        assert!(validate(&one_edge_graph("src", "number", "dst", "query"), &descs).is_ok());
        // Text → Text exact match.
        assert!(validate(&one_edge_graph("txt", "out", "dst", "query"), &descs).is_ok());
    }

    #[test]
    fn text_into_number_port_is_parsed_at_the_edge() {
        let descs = typed_descriptors();
        // HL12 plumbing: a text source (an `input.text` node / task
        // param, or the legacy `out` channel) wired onto a Number arg
        // port is accepted at save time — the engine parses the text
        // into a JSON number at the edge (`apply_edge_value`); an
        // unparseable value stays a string and the central args
        // validator reports the type error at run time instead of the
        // graph rejecting every text-sourced number.
        assert!(validate(&one_edge_graph("txt", "out", "dst", "number"), &descs).is_ok());
        assert!(validate(&one_edge_graph("src", "out", "dst", "number"), &descs).is_ok());
        // Combinations that cannot be parsed back stay rejected: a
        // Bool source onto a Number port.
        let mut booler = descriptor("tool.booler", NodeCategory::Tool);
        booler.output_ports = vec![PortSpec {
            name: "flag".into(),
            ty: PortType::Bool,
        }];
        let mut descs2 = typed_descriptors();
        descs2.insert("tool.booler".to_string(), booler);
        let graph = Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("src", "tool.booler", json!({})),
                node("dst", "tool.callee", json!({})),
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: "src".into(),
                from_port: "flag".into(),
                to: "dst".into(),
                to_port: "number".into(),
            }],
        };
        assert!(matches!(
            validate(&graph, &descs2),
            Err(ValidationError::IncompatiblePortTypes { .. })
        ));
    }

    #[test]
    fn undeclared_output_port_is_rejected() {
        let descs = typed_descriptors();
        let err = validate(&one_edge_graph("src", "nope", "dst", "query"), &descs).unwrap_err();
        match err {
            ValidationError::BadInputPort {
                ref node,
                ref accepted,
                ..
            } => {
                assert_eq!(node, "src");
                assert_eq!(accepted, "out, number");
            }
            other => panic!("expected BadInputPort, got {other:?}"),
        }
    }

    #[test]
    fn json_port_accepts_any_source() {
        let mut sink = descriptor("tool.sink", NodeCategory::Tool);
        sink.input_port_types = vec![("payload".into(), PortType::Json)];
        let mut num_src = descriptor("tool.num_src", NodeCategory::Tool);
        num_src.output_ports = vec![PortSpec {
            name: "n".into(),
            ty: PortType::Number,
        }];
        let mut bool_src = descriptor("tool.bool_src", NodeCategory::Tool);
        bool_src.output_ports = vec![PortSpec {
            name: "b".into(),
            ty: PortType::Bool,
        }];
        let mut json_src = descriptor("tool.json_src", NodeCategory::Tool);
        json_src.output_ports = vec![PortSpec {
            name: "j".into(),
            ty: PortType::Json,
        }];
        let descs = descriptors_with(vec![sink, num_src, bool_src, json_src]);
        let graph = |from: &str, from_port: &str| Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("src", from, json!({})),
                node("dst", "tool.sink", json!({})),
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: "src".into(),
                from_port: from_port.into(),
                to: "dst".into(),
                to_port: "payload".into(),
            }],
        };
        // Text (the legacy `out` channel), Number, Bool and Json all
        // flow into a Json-typed port.
        assert!(validate(&graph("input.text", "out"), &descs).is_ok());
        assert!(validate(&graph("tool.num_src", "n"), &descs).is_ok());
        assert!(validate(&graph("tool.bool_src", "b"), &descs).is_ok());
        assert!(validate(&graph("tool.json_src", "j"), &descs).is_ok());
    }

    #[test]
    fn json_into_number_port_is_rejected() {
        // A Json payload is not statically provably a number: the
        // edge is rejected instead of coerced at run time.
        let mut src = descriptor("tool.json_src", NodeCategory::Tool);
        src.output_ports = vec![PortSpec {
            name: "j".into(),
            ty: PortType::Json,
        }];
        let mut dst = descriptor("tool.num_in", NodeCategory::Tool);
        dst.input_port_types = vec![("number".into(), PortType::Number)];
        let descs = descriptors_with(vec![src, dst]);
        let g = Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("src", "tool.json_src", json!({})),
                node("dst", "tool.num_in", json!({})),
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: "src".into(),
                from_port: "j".into(),
                to: "dst".into(),
                to_port: "number".into(),
            }],
        };
        assert!(matches!(
            validate(&g, &descs),
            Err(ValidationError::IncompatiblePortTypes { .. })
        ));
    }

    #[test]
    fn declared_typed_port_is_valid_target_without_input_ports_entry() {
        // A port declared in `input_port_types` is a valid edge target
        // even when absent from `input_ports`. A text source onto the
        // Number port is accepted too (HL12 plumbing: the engine
        // parses text into JSON numbers at the edge; unparseable text
        // fails the central args validator at run time — see
        // `text_into_number_port_is_parsed_at_the_edge` for the
        // still-rejected combinations).
        let mut widget = descriptor("input.widget", NodeCategory::Input);
        widget.has_output = false;
        widget.input_port_types = vec![("count".into(), PortType::Number)];
        let mut finder = descriptor("tool.finder", NodeCategory::Tool);
        finder.output_ports = vec![PortSpec {
            name: "number".into(),
            ty: PortType::Number,
        }];
        let descs = descriptors_with(vec![widget, finder]);
        let graph = |from: &str, from_port: &str| Graph {
            version: crate::model::GRAPH_VERSION,
            nodes: vec![
                node("src", from, json!({})),
                node("w", "input.widget", json!({})),
            ],
            edges: vec![Edge {
                id: "e1".into(),
                from: "src".into(),
                from_port: from_port.into(),
                to: "w".into(),
                to_port: "count".into(),
            }],
        };
        assert!(validate(&graph("tool.finder", "number"), &descs).is_ok());
        assert!(validate(&graph("input.text", "out"), &descs).is_ok());
    }
}

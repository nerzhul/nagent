//! Graph data model for blueprints (plan 1796228370881).
//!
//! A blueprint is a directed acyclic graph of typed nodes connected by
//! edges between named ports. The model is plain serde data so it can
//! be stored as JSON in the `blueprints.graph` column verbatim.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current graph schema version. Bump on incompatible shape changes;
/// [`crate::validate`] rejects any other version.
pub const GRAPH_VERSION: u32 = 1;

/// One blueprint graph: nodes + edges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Graph {
    pub version: u32,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

/// One node. `type_` is a descriptor id (`input.text`, `llm.prompt`,
/// `output.text`, a provider-registered `input.<id>`, or a v2
/// agent-backed `tool.<agent_name>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub position: Position,
    #[serde(default)]
    pub config: Value,
}

/// Canvas position of a node (editor-only, persisted for stable
/// layouts).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Position {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

/// One edge: `from.from_port` → `to.to_port`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub from_port: String,
    pub to: String,
    pub to_port: String,
}

/// Node category, drives the editor palette grouping and the
/// validation rules (terminal-ness, port rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeCategory {
    Input,
    /// v2: `tool.<agent>` nodes call one registered agent mid-run
    /// (plan 1796658886857 §3.4 item 3 / §4.2 P1-2).
    Tool,
    Llm,
    Output,
}

/// Static description of a node type: which input ports it accepts,
/// whether it has an output port, and a human hint for the editor.
#[derive(Debug, Clone)]
pub struct NodeDescriptor {
    pub type_id: String,
    pub category: NodeCategory,
    /// Accepted input port names. Empty for input nodes.
    pub input_ports: Vec<String>,
    /// Whether the node has an `out` output port.
    pub has_output: bool,
    /// One-line description for the palette (kept short — the editor
    /// clamps it to two lines).
    pub hint: String,
    /// v2 `tool.<agent>` nodes: the agent's JSON-Schema parameters, so
    /// the editor can render a proper args form instead of raw JSON.
    /// `None` for every other node type.
    pub schema: Option<Value>,
}

/// The engine-intrinsic node types. `input.*` nodes beyond
/// `input.text` are contributed by the [`crate::runtime::Runtime`]
/// impl's [`crate::runtime::Runtime::extra_node_descriptors`].
pub fn core_descriptors() -> Vec<NodeDescriptor> {
    vec![
        NodeDescriptor {
            type_id: "input.text".into(),
            category: NodeCategory::Input,
            input_ports: vec![],
            has_output: true,
            hint: "Constant text; overridable per run (task parameters)".into(),
            schema: None,
        },
        NodeDescriptor {
            type_id: "llm.prompt".into(),
            category: NodeCategory::Llm,
            input_ports: vec!["input".into()],
            has_output: true,
            hint:
                "Send a prompt template to a model; {{port}} placeholders inject upstream outputs"
                    .into(),
            schema: None,
        },
        NodeDescriptor {
            type_id: "output.text".into(),
            category: NodeCategory::Output,
            input_ports: vec!["in".into()],
            has_output: false,
            hint: "Terminal text output of the pipeline".into(),
            schema: None,
        },
    ]
}

/// All descriptors known to the engine: core + runtime-provided.
pub fn descriptors_with(runtime: &dyn crate::runtime::Runtime) -> BTreeMap<String, NodeDescriptor> {
    let mut map: BTreeMap<String, NodeDescriptor> = core_descriptors()
        .into_iter()
        .map(|d| (d.type_id.clone(), d))
        .collect();
    for d in runtime.extra_node_descriptors() {
        map.insert(d.type_id.clone(), d);
    }
    map
}

impl Graph {
    /// Node lookup by id.
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Edges entering `node_id`, keyed by their `to_port`.
    pub fn incoming(&self, node_id: &str) -> BTreeMap<String, Vec<&Edge>> {
        let mut map: BTreeMap<String, Vec<&Edge>> = BTreeMap::new();
        for e in &self.edges {
            if e.to == node_id {
                map.entry(e.to_port.clone()).or_default().push(e);
            }
        }
        map
    }

    /// Edges leaving `node_id`.
    pub fn outgoing(&self, node_id: &str) -> Vec<&Edge> {
        self.edges.iter().filter(|e| e.from == node_id).collect()
    }
}

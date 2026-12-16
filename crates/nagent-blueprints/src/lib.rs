//! `nagent-blueprints` — pure blueprint pipeline engine (plan
//! 1796228370881).
//!
//! A blueprint is a user-authored DAG of typed nodes (UE5/Comfy-style
//! graph): `input.*` nodes fetch data, `llm.prompt` nodes send a
//! template to a model with upstream outputs injected as `{{port}}`
//! placeholders, `output.*` nodes terminate the pipeline.
//!
//! This crate owns everything that is pure data: the [`model`] graph
//! types, [`validate`] (structure + DAG + caps), [`topo`] (deterministic
//! topological order), [`render`] (`{{port}}` substitution with the
//! untrusted-input fence) and the [`engine`], which walks the graph and
//! drives the outside world exclusively through the
//! [`runtime::Runtime`] trait. The server implements that trait with
//! the LLM client, the GitHub / Shortcut fetchers and (v2) the agent
//! registry, which keeps this crate unit-testable without a server, a
//! DB or a network — the same split as `nagent-github` /
//! `nagent-shortcut`.

pub mod engine;
pub mod model;
pub mod render;
pub mod runtime;
pub mod topo;
pub mod validate;

pub use engine::{Engine, EngineError, EngineLimits};
pub use model::{
    Edge, GRAPH_VERSION, Graph, Node, NodeCategory, NodeDescriptor, PortSpec, PortType, Position,
    core_descriptors, descriptors_with,
};
pub use render::{
    PortValue, RenderError, placeholders, placeholders_in_value, render_args, render_template,
};
pub use runtime::{
    LlmRequest, NodeOutput, RunCtx, RunEvent, RunResult, Runtime, RuntimeError, ToolCall,
};
pub use topo::topo_order;
pub use validate::{
    RunInputs, ValidationError, ValidationLimits, edge_types_compatible, validate_graph,
};

//! Runtime primitives the engine calls into (plan 1796228370881 §3).
//!
//! The crate stays pure: everything that touches the network, the
//! vault or the LLM goes through [`Runtime`], implemented by the
//! server (`nagent-server/src/blueprints/`).

use std::collections::BTreeMap;
use std::time::Instant;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;

use crate::model::{Node, NodeDescriptor};

/// One LLM call requested by an `llm.prompt` node. Single-shot: no
/// tool loop in v1.
#[derive(Debug, Clone)]
pub struct LlmRequest {
    /// `provider/model` full id, or a bare model id (`internal`).
    pub model: String,
    pub system: Option<String>,
    /// The rendered template (placeholders already substituted).
    pub user: String,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
}

/// Output of one node execution.
#[derive(Debug, Clone)]
pub struct NodeOutput {
    pub text: String,
    pub meta: Value,
}

/// Per-run context handed to the runtime: who runs, and the budget
/// left. Providers must enforce the caps close to the source.
#[derive(Debug, Clone)]
pub struct RunCtx {
    pub user_id: Uuid,
    pub run_id: Uuid,
    pub deadline: Instant,
    pub max_node_output_bytes: usize,
}

/// Events emitted while the engine walks the DAG; the server maps them
/// 1:1 onto SSE frames for the editor's live run view.
#[derive(Debug, Clone)]
pub enum RunEvent {
    NodeStarted {
        node_id: String,
        node_type: String,
    },
    NodeOutput {
        node_id: String,
        output: NodeOutput,
    },
    NodeSkipped {
        node_id: String,
        reason: String,
    },
    NodeError {
        node_id: String,
        error: String,
    },
    RunFinished {
        result: Box<RunResult>,
    },
    /// Emitted when the run aborts (`on_error: stop`); the run is
    /// persisted as failed server-side.
    RunFailed {
        error: String,
    },
}

/// Final run result: every node's output (capped) + warnings.
#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub outputs: BTreeMap<String, NodeOutput>,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("{0}")]
    Failed(String),
    #[error("deadline exceeded")]
    Deadline,
}

/// The outside world for the engine.
#[async_trait]
pub trait Runtime: Send + Sync {
    /// Extra `input.*` node descriptors this runtime provides
    /// (e.g. `input.github_pr`, `input.shortcut_story`).
    fn extra_node_descriptors(&self) -> Vec<NodeDescriptor>;

    /// Execute an `input.*` node (provider id = the part after
    /// `input.`). `input.text` never reaches this call — the engine
    /// handles it inline.
    async fn run_input(
        &self,
        provider: &str,
        node: &Node,
        ctx: &RunCtx,
    ) -> Result<NodeOutput, RuntimeError>;

    /// Execute one single-shot LLM call.
    async fn run_llm(&self, req: LlmRequest, ctx: &RunCtx) -> Result<NodeOutput, RuntimeError>;
}

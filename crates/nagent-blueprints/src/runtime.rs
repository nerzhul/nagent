//! Runtime primitives the engine calls into.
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
    /// Client-facing reasoning level; `auto` and unknown values are
    /// dropped by the wire adapter (fail-open, like the chat client).
    pub reasoning_level: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NodeOutput {
    pub text: String,
    pub meta: Value,
}

/// One `tool.<agent>` node call requested by the engine: the agent
/// name (the `tool.` suffix) and the rendered JSON arguments (v2).
/// The server resolves the agent in
/// its registry and enforces the confirmation ladder before invoking.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub agent: String,
    pub args: Value,
}

/// Per-run context handed to the runtime: who runs, and the budget
/// left. Providers must enforce the caps close to the source.
#[derive(Debug, Clone)]
pub struct RunCtx {
    pub user_id: Uuid,
    pub run_id: Uuid,
    pub deadline: Instant,
    pub max_node_output_bytes: usize,
    /// Active per-user dev sandbox for this run,
    /// resolved server-side from the task's (or chat session's)
    /// `sandbox_id`. `None` = no sandbox attached.
    pub sandbox_root: Option<std::path::PathBuf>,
    /// Effective write capability inside the sandbox (global lock ??
    /// user pref ?? default true).
    pub sandbox_write: bool,
    pub sandbox_exec: bool,
    /// The task that launched this run, when any (P0-1 / HL2). Scoped
    /// tool grants apply only to runs of their own task; `None` = a
    /// manual or non-task run, where no scoped grant can fire.
    pub task_id: Option<Uuid>,
    /// `tasks.require_green_ci` of the launching task. When set,
    /// scoped auto-approvals are withheld — the head branch is not
    /// human-pushed yet at approval time, so CI cannot be verified and
    /// the call fails closed to the human. `false` when `task_id` is
    /// `None`.
    pub task_require_green_ci: bool,
}

/// Events emitted while the engine walks the DAG; the server maps them
/// 1:1 onto SSE frames for the editor's live run view.
#[derive(Debug, Clone)]
pub enum RunEvent {
    /// First event of every run; carries the persisted run row id so
    /// SSE clients can address the approve/deny endpoints of parked
    /// `tool.*` nodes.
    RunStarted {
        run_id: Uuid,
    },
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
    /// v2: a `tool.<agent>` node needs human approval before it runs.
    /// The server parks the call (persisted `pending_approvals` row)
    /// and blocks in `run_tool` until the approve/deny endpoint
    /// resolves it; `preview` is the capped, redacted summary shown
    /// on the approval card. Never contains a credential (AGENTS.md §6).
    NodeAwaitingApproval {
        node_id: String,
        agent: String,
        preview: Value,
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

    async fn run_llm(&self, req: LlmRequest, ctx: &RunCtx) -> Result<NodeOutput, RuntimeError>;

    /// v2: ask whether `call` may run without human approval. `Ok(None)`
    /// means "run it now" (L0, or a persisted scoped grant); `Ok(Some(preview))`
    /// means "park it" — the engine emits [`RunEvent::NodeAwaitingApproval`]
    /// and `run_tool` is expected to block until the approval is decided.
    async fn tool_preview(
        &self,
        call: &ToolCall,
        ctx: &RunCtx,
    ) -> Result<Option<Value>, RuntimeError>;

    /// v2: execute one `tool.<agent>` node. Implementations enforce the
    /// confirmation ladder themselves (persisted grants, then the
    /// parked-approval wait bounded by `ctx.deadline`) before invoking
    /// the agent; a denied or expired approval is a `RuntimeError`.
    async fn run_tool(&self, call: ToolCall, ctx: &RunCtx) -> Result<NodeOutput, RuntimeError>;
}

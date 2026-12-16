//! The DAG execution engine (plan 1796228370881 §3).
//!
//! [`Engine::run`] validates the graph, walks it in topological order,
//! and drives the [`crate::runtime::Runtime`] for the nodes that need
//! the outside world. Progress is reported through a callback as
//! [`RunEvent`]s so the server can stream them to the editor.

use std::collections::{BTreeMap, HashMap};

use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::model::{Graph, NodeCategory};
use crate::render::{PortValue, render_template};
use crate::runtime::{LlmRequest, NodeOutput, RunCtx, RunEvent, RunResult, Runtime, RuntimeError};
use crate::validate::{ValidationError, ValidationLimits, validate_graph};

/// One finished node of a wave: its id plus the node result (output
/// and the optional parked-approval event it wants announced).
type WaveResult = (String, Result<(NodeOutput, Option<RunEvent>), RuntimeError>);

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("invalid graph: {0}")]
    Validation(#[from] ValidationError),
    #[error("node `{node_id}` failed: {error}")]
    NodeFailed { node_id: String, error: String },
}

/// Engine knobs (resolved `[blueprints]` config on the server side).
#[derive(Debug, Clone)]
pub struct EngineLimits {
    pub validation: ValidationLimits,
    pub max_node_output_bytes: usize,
    /// Upper bound on nodes executed concurrently inside one dependency
    /// wave. Defaults to 4 so a wide graph cannot fan out unbounded
    /// against the LLM / integration providers.
    pub max_parallel_nodes: usize,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            validation: ValidationLimits::default(),
            max_node_output_bytes: 256 * 1024,
            max_parallel_nodes: 4,
        }
    }
}

#[derive(Clone)]
pub struct Engine {
    pub limits: EngineLimits,
}

impl Engine {
    pub fn new(limits: EngineLimits) -> Self {
        Self { limits }
    }

    /// Run `graph` with per-run input overrides (`node_id` → text for
    /// `input.text` nodes). `ctx` carries the user + budget.
    /// `emit` receives every event as it happens.
    ///
    /// Nodes run in dependency **waves**: every node of a wave only
    /// depends on already-finished nodes, so the members of one wave run
    /// concurrently (bounded by [`EngineLimits::max_parallel_nodes`]).
    /// The wave barrier keeps the semantics of the sequential walk —
    /// a node never observes a half-written dependency — while
    /// independent branches overlap. Event order within a wave is
    /// therefore not deterministic; per-node results are.
    pub async fn run(
        &self,
        graph: &Graph,
        inputs: &HashMap<String, String>,
        ctx: &RunCtx,
        runtime: &dyn Runtime,
        emit: &mut (dyn FnMut(RunEvent) + Send),
    ) -> Result<RunResult, EngineError> {
        let descriptors = crate::model::descriptors_with(runtime);
        validate_graph(graph, &descriptors, &self.limits.validation)?;
        let waves = crate::topo::topo_waves(graph).map_err(ValidationError::Cycle)?;
        let mut outputs: BTreeMap<String, NodeOutput> = BTreeMap::new();
        let mut warnings: Vec<String> = Vec::new();

        emit(RunEvent::RunStarted { run_id: ctx.run_id });
        let parallelism = self.limits.max_parallel_nodes.max(1);
        for wave in &waves {
            for node_id in wave {
                let node = graph
                    .node(node_id)
                    .expect("topo order only yields real nodes");
                emit(RunEvent::NodeStarted {
                    node_id: node.id.clone(),
                    node_type: node.type_.clone(),
                });
            }
            // Concurrency is bounded by `max_parallel_nodes`; the wave
            // barrier guarantees every dependency is already in
            // `outputs` before a wave starts.
            let (gated, parallel): (Vec<&String>, Vec<&String>) = wave
                .iter()
                .partition(|id| graph.node(id).is_some_and(|n| n.type_.starts_with("tool.")));
            let exec_ctx = NodeExec {
                graph,
                inputs,
                outputs: &outputs,
                run: ctx,
                runtime,
                descriptors: &descriptors,
            };
            let exec_ref = &exec_ctx;
            let nodes: Vec<&crate::model::Node> = parallel
                .into_iter()
                .map(|id| graph.node(id).expect("topo order only yields real nodes"))
                .collect();
            let futures: Vec<_> = nodes
                .iter()
                .map(|node| self.run_node(node, exec_ref))
                .collect();
            let mut results: Vec<WaveResult> = Vec::new();
            for (node, out) in nodes.iter().zip(run_bounded(futures, parallelism).await) {
                results.push((node.id.clone(), out));
            }
            for node_id in gated {
                let node = graph
                    .node(node_id)
                    .expect("topo order only yields real nodes");
                let out = self.run_node(node, exec_ref).await;
                results.push((node_id.clone(), out));
            }
            for (node_id, result) in results {
                let node = graph
                    .node(&node_id)
                    .expect("topo order only yields real nodes");
                match result {
                    Ok((out, approval)) => {
                        if let Some(ev) = approval {
                            emit(ev);
                        }
                        outputs.insert(node.id.clone(), out.clone());
                        emit(RunEvent::NodeOutput {
                            node_id: node.id.clone(),
                            output: out,
                        });
                    }
                    Err(e) => {
                        let on_error = node
                            .config
                            .get("on_error")
                            .and_then(Value::as_str)
                            .unwrap_or("stop");
                        emit(RunEvent::NodeError {
                            node_id: node.id.clone(),
                            error: e.to_string(),
                        });
                        if on_error == "skip" {
                            warnings.push(format!("node `{}` skipped: {e}", node.id));
                            outputs.insert(
                                node.id.clone(),
                                NodeOutput {
                                    text: String::new(),
                                    meta: json!({ "skipped": true, "error": e.to_string() }),
                                },
                            );
                            emit(RunEvent::NodeSkipped {
                                node_id: node.id.clone(),
                                reason: e.to_string(),
                            });
                            continue;
                        }
                        let error = e.to_string();
                        emit(RunEvent::RunFailed {
                            error: error.clone(),
                        });
                        return Err(EngineError::NodeFailed {
                            node_id: node.id.clone(),
                            error,
                        });
                    }
                }
            }
        }

        let result = RunResult { outputs, warnings };
        emit(RunEvent::RunFinished {
            result: Box::new(result.clone()),
        });
        Ok(result)
    }

    /// Run one node. The only event a node produces itself is the
    /// parked-approval announcement, returned here so the wave loop can
    /// emit it in order (the callback is not shareable across the
    /// concurrent branches of a wave).
    async fn run_node(
        &self,
        node: &crate::model::Node,
        exec: &NodeExec<'_>,
    ) -> Result<(NodeOutput, Option<RunEvent>), RuntimeError> {
        let NodeExec {
            graph,
            inputs,
            outputs,
            run: ctx,
            runtime,
            descriptors,
        } = exec;
        let desc_category = descriptors
            .get(&node.type_)
            .map(|d| d.category)
            .unwrap_or(NodeCategory::Output);
        match desc_category {
            NodeCategory::Input => {
                if node.type_ == "input.text" {
                    let text = inputs
                        .get(&node.id)
                        .cloned()
                        .or_else(|| {
                            node.config
                                .get("text")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    Ok((
                        NodeOutput {
                            text: self.truncate(text),
                            meta: json!({ "source": "text" }),
                        },
                        None,
                    ))
                } else {
                    let provider = node.type_.strip_prefix("input.").unwrap_or(&node.type_);
                    let out = runtime.run_input(provider, node, ctx).await?;
                    Ok((
                        NodeOutput {
                            text: self.truncate(out.text),
                            meta: out.meta,
                        },
                        None,
                    ))
                }
            }
            NodeCategory::Llm => {
                let cfg = &node.config;
                let template = cfg.get("template").and_then(Value::as_str).unwrap_or("");
                let ports = collect_ports(graph, node, outputs);
                let user = render_template(template, &ports)
                    .map_err(|e| RuntimeError::Failed(e.to_string()))?;
                let req = LlmRequest {
                    model: cfg
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    system: cfg
                        .get("system")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    user,
                    temperature: cfg.get("temperature").and_then(Value::as_f64),
                    max_tokens: cfg
                        .get("max_tokens")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok()),
                };
                let out = runtime.run_llm(req, ctx).await?;
                Ok((
                    NodeOutput {
                        text: self.truncate(out.text),
                        meta: out.meta,
                    },
                    None,
                ))
            }
            NodeCategory::Tool => {
                // v2 (plan 1796658886857 §4.2 P1-2): render the `args`
                // JSON template against the upstream ports, ask the
                // runtime whether the call may run, then run it (the
                // runtime parks gated calls until approval).
                let agent = node
                    .type_
                    .strip_prefix("tool.")
                    .unwrap_or(&node.type_)
                    .to_string();
                let ports = collect_ports(graph, node, outputs);
                let args_tpl = node.config.get("args").cloned().unwrap_or(Value::Null);
                let args = crate::render::render_args(&args_tpl, &ports)
                    .map_err(|e| RuntimeError::Failed(e.to_string()))?;
                let call = crate::runtime::ToolCall {
                    agent: agent.clone(),
                    args,
                };
                let mut approval = None;
                if let Some(preview) = runtime.tool_preview(&call, ctx).await? {
                    approval = Some(RunEvent::NodeAwaitingApproval {
                        node_id: node.id.clone(),
                        agent,
                        preview,
                    });
                }
                let out = runtime.run_tool(call, ctx).await?;
                Ok((
                    NodeOutput {
                        text: self.truncate(out.text),
                        meta: out.meta,
                    },
                    approval,
                ))
            }
            NodeCategory::Output => {
                let incoming = graph.incoming(&node.id);
                let text = incoming
                    .get("in")
                    .and_then(|edges| edges.first())
                    .and_then(|e| outputs.get(&e.from))
                    .map(|o| o.text.clone())
                    .unwrap_or_default();
                Ok((
                    NodeOutput {
                        text,
                        meta: json!({ "format": cfg_format(&node.config) }),
                    },
                    None,
                ))
            }
        }
    }

    fn truncate(&self, text: String) -> String {
        let cap = self.limits.max_node_output_bytes;
        if text.len() <= cap {
            text
        } else {
            let mut t = text[..cap].to_string();
            t.push_str("\n[… truncated …]");
            t
        }
    }
}

/// Drive `futures` with at most `parallelism` in flight, preserving the
/// input order of the results. Kept as a free function so the wave loop
/// never has to name a generic closure type (which defeats the borrow
/// checker's lifetime generalisation).
async fn run_bounded<F, T>(futures: Vec<F>, parallelism: usize) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    futures_util::stream::iter(futures)
        .buffered(parallelism.max(1))
        .collect()
        .await
}

fn cfg_format(cfg: &Value) -> String {
    cfg.get("format")
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string()
}

/// Bundled per-node execution context (keeps `run_node` under the
/// clippy argument-count threshold).
struct NodeExec<'a> {
    graph: &'a Graph,
    inputs: &'a HashMap<String, String>,
    outputs: &'a BTreeMap<String, NodeOutput>,
    run: &'a RunCtx,
    runtime: &'a dyn Runtime,
    descriptors: &'a BTreeMap<String, crate::model::NodeDescriptor>,
}

/// Gather the incoming edges of `node` keyed by `to_port`. Outputs of
/// external fetches (`input.*` beyond `input.text`) and of `tool.*`
/// nodes are untrusted — agent/tool output can carry prompt-injection
/// payloads (PR diffs, file contents) — so they are fence-wrapped when
/// rendered into a downstream template. Engine-internal outputs (text
/// constants, previous LLM answers) are trusted.
fn collect_ports(
    graph: &Graph,
    node: &crate::model::Node,
    outputs: &BTreeMap<String, NodeOutput>,
) -> BTreeMap<String, PortValue> {
    let mut ports: BTreeMap<String, PortValue> = BTreeMap::new();
    for (port, edges) in graph.incoming(&node.id) {
        for e in edges {
            if let Some(src) = outputs.get(&e.from) {
                let trusted = !graph
                    .node(&e.from)
                    .map(|n| {
                        (n.type_.starts_with("input.") && n.type_ != "input.text")
                            || n.type_.starts_with("tool.")
                    })
                    .unwrap_or(false);
                // Phase 1 of the typed-ports plan: `value` mirrors the
                // text until phase 2 lets a source node expose typed
                // outputs; every edge carries its text as a JSON
                // string for now.
                let text = src.text.clone();
                ports.insert(
                    port.clone(),
                    PortValue {
                        value: Value::String(text.clone()),
                        text,
                        trusted,
                    },
                );
            }
        }
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, Node, NodeDescriptor, Position};
    use crate::runtime::RuntimeError;
    use async_trait::async_trait;
    use std::time::Duration;
    use uuid::Uuid;

    struct StubRuntime {
        fail_llm: bool,
    }

    /// Records the peak number of `run_llm` calls in flight so the
    /// tests can assert that independent nodes really overlap.
    struct ConcurrencyRuntime {
        live: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl Runtime for ConcurrencyRuntime {
        fn extra_node_descriptors(&self) -> Vec<NodeDescriptor> {
            vec![]
        }

        async fn run_input(
            &self,
            _provider: &str,
            _node: &Node,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: String::new(),
                meta: json!({}),
            })
        }

        async fn run_llm(
            &self,
            req: LlmRequest,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            use std::sync::atomic::Ordering;
            let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.live.fetch_sub(1, Ordering::SeqCst);
            Ok(NodeOutput {
                text: req.model,
                meta: json!({}),
            })
        }

        async fn tool_preview(
            &self,
            _call: &crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<Option<Value>, RuntimeError> {
            Ok(None)
        }

        async fn run_tool(
            &self,
            call: crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: call.agent,
                meta: json!({}),
            })
        }
    }

    #[async_trait]
    impl Runtime for StubRuntime {
        fn extra_node_descriptors(&self) -> Vec<NodeDescriptor> {
            vec![NodeDescriptor {
                type_id: "input.demo".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: "demo".into(),
                schema: None,
            }]
        }

        async fn run_input(
            &self,
            provider: &str,
            _node: &Node,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            assert_eq!(provider, "demo");
            Ok(NodeOutput {
                text: "EXTERNAL DATA".into(),
                meta: json!({}),
            })
        }

        async fn run_llm(
            &self,
            req: LlmRequest,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            if self.fail_llm {
                return Err(RuntimeError::Failed("boom".into()));
            }
            Ok(NodeOutput {
                text: format!("model={} user={}", req.model, req.user),
                meta: json!({ "usage": { "total_tokens": 42 } }),
            })
        }

        async fn tool_preview(
            &self,
            _call: &crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<Option<Value>, RuntimeError> {
            Ok(None)
        }

        async fn run_tool(
            &self,
            call: crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: format!("tool={} args={}", call.agent, call.args),
                meta: json!({ "agent": call.agent }),
            })
        }
    }

    fn ctx() -> RunCtx {
        RunCtx {
            user_id: Uuid::nil(),
            run_id: Uuid::new_v4(),
            deadline: std::time::Instant::now() + Duration::from_secs(60),
            max_node_output_bytes: 256 * 1024,
            sandbox_root: None,
            sandbox_write: true,
            sandbox_exec: true,
        }
    }

    fn node(id: &str, type_: &str, config: Value) -> Node {
        Node {
            id: id.into(),
            type_: type_.into(),
            name: id.into(),
            position: Position::default(),
            config,
        }
    }

    fn edge(id: &str, from: &str, to: &str, to_port: &str) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            from_port: "out".into(),
            to: to.into(),
            to_port: to_port.into(),
        }
    }

    fn simple_graph() -> Graph {
        Graph {
            version: 1,
            nodes: vec![
                node("src", "input.demo", json!({})),
                node(
                    "llm",
                    "llm.prompt",
                    json!({ "model": "internal/demo", "template": "Summarize: {{input}}" }),
                ),
                node("out", "output.text", json!({ "format": "markdown" })),
            ],
            edges: vec![
                edge("e1", "src", "llm", "input"),
                edge("e2", "llm", "out", "in"),
            ],
        }
    }

    #[tokio::test]
    async fn full_pipeline_runs_in_order() {
        let engine = Engine::new(EngineLimits::default());
        let mut events = Vec::new();
        let result = engine
            .run(
                &simple_graph(),
                &HashMap::new(),
                &ctx(),
                &StubRuntime { fail_llm: false },
                &mut |e| events.push(e),
            )
            .await
            .unwrap();
        assert!(result.outputs.contains_key("src"));
        assert!(result.outputs.contains_key("llm"));
        assert!(result.outputs.contains_key("out"));
        let llm_out = &result.outputs["llm"].text;
        assert!(llm_out.contains("model=internal/demo"));
        assert!(llm_out.contains("<untrusted_input>\nEXTERNAL DATA\n</untrusted_input>"));
        assert_eq!(result.outputs["out"].text, llm_out.clone());
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                RunEvent::RunStarted { .. } => "run_started",
                RunEvent::NodeStarted { .. } => "started",
                RunEvent::NodeOutput { .. } => "output",
                RunEvent::NodeSkipped { .. } => "skipped",
                RunEvent::NodeError { .. } => "error",
                RunEvent::NodeAwaitingApproval { .. } => "awaiting_approval",
                RunEvent::RunFinished { .. } => "finished",
                RunEvent::RunFailed { .. } => "failed",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "run_started",
                "started",
                "output",
                "started",
                "output",
                "started",
                "output",
                "finished"
            ]
        );
    }

    #[tokio::test]
    async fn input_text_override_wins() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "input.text", json!({ "text": "default" })),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let mut inputs = HashMap::new();
        inputs.insert("t".to_string(), "override".to_string());
        let result = engine
            .run(
                &g,
                &inputs,
                &ctx(),
                &StubRuntime { fail_llm: false },
                &mut |_| {},
            )
            .await
            .unwrap();
        assert_eq!(result.outputs["o"].text, "override");
    }

    #[tokio::test]
    async fn on_error_stop_aborts() {
        let engine = Engine::new(EngineLimits::default());
        let err = engine
            .run(
                &simple_graph(),
                &HashMap::new(),
                &ctx(),
                &StubRuntime { fail_llm: true },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::NodeFailed { .. }));
        assert!(err.to_string().contains("llm"));
    }

    #[tokio::test]
    async fn on_error_skip_continues_with_empty() {
        let mut g = simple_graph();
        g.nodes[1].config["on_error"] = json!("skip");
        let engine = Engine::new(EngineLimits::default());
        let mut events = Vec::new();
        let result = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &StubRuntime { fail_llm: true },
                &mut |e| events.push(e),
            )
            .await
            .unwrap();
        assert!(result.warnings.iter().any(|w| w.contains("llm")));
        assert_eq!(result.outputs["out"].text, "");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::NodeSkipped { .. }))
        );
    }

    #[tokio::test]
    async fn cycle_rejected() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node(
                    "a",
                    "llm.prompt",
                    json!({"model":"m","template":"{{input}}"}),
                ),
                node(
                    "b",
                    "llm.prompt",
                    json!({"model":"m","template":"{{input}}"}),
                ),
            ],
            edges: vec![edge("e1", "a", "b", "input"), edge("e2", "b", "a", "input")],
        };
        let engine = Engine::new(EngineLimits::default());
        let err = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &StubRuntime { fail_llm: false },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Validation(_)));
    }

    #[tokio::test]
    async fn truncation_applies() {
        let limits = EngineLimits {
            validation: ValidationLimits::default(),
            max_node_output_bytes: 10,
            max_parallel_nodes: 4,
        };
        let engine = Engine::new(limits);
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "input.text", json!({ "text": "a".repeat(100) })),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let result = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &StubRuntime { fail_llm: false },
                &mut |_| {},
            )
            .await
            .unwrap();
        assert!(result.outputs["t"].text.ends_with("[… truncated …]"));
        assert!(result.outputs["t"].text.len() < 100);
    }

    struct ToolStubRuntime {
        needs_approval: bool,
    }

    #[async_trait]
    impl Runtime for ToolStubRuntime {
        fn extra_node_descriptors(&self) -> Vec<NodeDescriptor> {
            vec![NodeDescriptor {
                type_id: "tool.demo_tool".into(),
                category: NodeCategory::Tool,
                input_ports: vec!["input".into()],
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: "demo tool".into(),
                schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "title": "Path" }
                    }
                })),
            }]
        }

        async fn run_input(
            &self,
            _provider: &str,
            _node: &Node,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: "FILE CONTENTS".into(),
                meta: json!({}),
            })
        }

        async fn run_llm(
            &self,
            req: LlmRequest,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: format!("llm saw: {}", req.user),
                meta: json!({}),
            })
        }

        async fn tool_preview(
            &self,
            call: &crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<Option<Value>, RuntimeError> {
            if self.needs_approval {
                Ok(Some(json!({ "reason": "gated", "args": call.args })))
            } else {
                Ok(None)
            }
        }

        async fn run_tool(
            &self,
            call: crate::runtime::ToolCall,
            _ctx: &RunCtx,
        ) -> Result<NodeOutput, RuntimeError> {
            Ok(NodeOutput {
                text: format!("ran {} with {}", call.agent, call.args),
                meta: json!({ "agent": call.agent, "approved": self.needs_approval }),
            })
        }
    }

    #[tokio::test]
    async fn tool_node_renders_args_and_runs() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("src", "input.text", json!({ "text": "main.rs" })),
                node(
                    "t",
                    "tool.demo_tool",
                    json!({ "args": { "path": "src/{{input}}", "argv": ["cargo", "test"] } }),
                ),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "src", "t", "input"), edge("e2", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let mut events = Vec::new();
        let result = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: false,
                },
                &mut |e| events.push(e),
            )
            .await
            .unwrap();
        assert_eq!(
            result.outputs["t"].text,
            r#"ran demo_tool with {"argv":["cargo","test"],"path":"src/main.rs"}"#
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RunEvent::NodeAwaitingApproval { .. }))
        );
        assert!(matches!(events.first(), Some(RunEvent::RunStarted { .. })));
    }

    #[tokio::test]
    async fn tool_node_emits_awaiting_approval_when_gated() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "tool.demo_tool", json!({ "args": { "path": "x" } })),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let mut events = Vec::new();
        let result = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: true,
                },
                &mut |e| events.push(e),
            )
            .await
            .unwrap();
        let awaiting = events
            .iter()
            .find_map(|e| match e {
                RunEvent::NodeAwaitingApproval {
                    node_id,
                    agent,
                    preview,
                } => Some((node_id.clone(), agent.clone(), preview.clone())),
                _ => None,
            })
            .expect("awaiting approval event emitted");
        assert_eq!(awaiting.0, "t");
        assert_eq!(awaiting.1, "demo_tool");
        assert_eq!(awaiting.2["reason"], "gated");
        assert_eq!(result.outputs["t"].meta["approved"], true);
    }

    #[tokio::test]
    async fn tool_output_is_fenced_in_llm_template() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "tool.demo_tool", json!({ "args": {} })),
                node(
                    "l",
                    "llm.prompt",
                    json!({ "model": "m", "template": "summarize: {{input}}" }),
                ),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "l", "input"), edge("e2", "l", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let result = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: false,
                },
                &mut |_| {},
            )
            .await
            .unwrap();
        let llm_out = &result.outputs["l"].text;
        assert!(llm_out.contains("<untrusted_input>\nran demo_tool"));
    }

    #[tokio::test]
    async fn unknown_tool_type_rejected() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "tool.not_registered", json!({ "args": {} })),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let err = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: false,
                },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("unknown node type `tool.not_registered`")
        );
    }

    #[tokio::test]
    async fn tool_args_placeholder_without_edge_rejected() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node(
                    "t",
                    "tool.demo_tool",
                    json!({ "args": { "path": "{{missing}}" } }),
                ),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let err = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: false,
                },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no incoming edges"));
    }

    #[tokio::test]
    async fn tool_args_must_be_object() {
        let g = Graph {
            version: 1,
            nodes: vec![
                node("t", "tool.demo_tool", json!({ "args": "not-an-object" })),
                node("o", "output.text", json!({})),
            ],
            edges: vec![edge("e1", "t", "o", "in")],
        };
        let engine = Engine::new(EngineLimits::default());
        let err = engine
            .run(
                &g,
                &HashMap::new(),
                &ctx(),
                &ToolStubRuntime {
                    needs_approval: false,
                },
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("`args` must be a JSON object"));
    }

    #[tokio::test]
    async fn independent_branches_run_concurrently() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let runtime = ConcurrencyRuntime {
            live: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        };
        // Two independent `llm.prompt` nodes off one input: both are in
        // the same wave, so they must overlap. The single-threaded test
        // runtime still interleaves them at the sleep point.
        let g = Graph {
            version: 1,
            nodes: vec![
                node("src", "input.text", json!({ "text": "hi" })),
                node(
                    "a",
                    "llm.prompt",
                    json!({ "model": "internal/a", "template": "{{input}}" }),
                ),
                node(
                    "b",
                    "llm.prompt",
                    json!({ "model": "internal/b", "template": "{{input}}" }),
                ),
            ],
            edges: vec![
                edge("e1", "src", "a", "input"),
                edge("e2", "src", "b", "input"),
            ],
        };
        let mut events = Vec::new();
        let engine = Engine::new(EngineLimits::default());
        let result = engine
            .run(&g, &HashMap::new(), &ctx(), &runtime, &mut |e| {
                events.push(e)
            })
            .await
            .unwrap();
        assert_eq!(result.outputs.len(), 3);
        assert_eq!(
            runtime.peak.load(Ordering::SeqCst),
            2,
            "the two branches should have been in flight together"
        );
    }

    #[tokio::test]
    async fn sequential_chain_never_overlaps() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let runtime = ConcurrencyRuntime {
            live: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        };
        let g = Graph {
            version: 1,
            nodes: vec![
                node("src", "input.text", json!({ "text": "hi" })),
                node(
                    "a",
                    "llm.prompt",
                    json!({ "model": "internal/a", "template": "{{input}}" }),
                ),
                node(
                    "b",
                    "llm.prompt",
                    json!({ "model": "internal/b", "template": "{{input}}" }),
                ),
            ],
            edges: vec![
                edge("e1", "src", "a", "input"),
                edge("e2", "a", "b", "input"),
            ],
        };
        let engine = Engine::new(EngineLimits::default());
        engine
            .run(&g, &HashMap::new(), &ctx(), &runtime, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(runtime.peak.load(Ordering::SeqCst), 1);
    }
}

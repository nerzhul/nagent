//! The DAG execution engine (plan 1796228370881 §3).
//!
//! [`Engine::run`] validates the graph, walks it in topological order,
//! and drives the [`crate::runtime::Runtime`] for the nodes that need
//! the outside world. Progress is reported through a callback as
//! [`RunEvent`]s so the server can stream them to the editor.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::model::{Graph, NodeCategory};
use crate::render::{PortValue, render_template};
use crate::runtime::{LlmRequest, NodeOutput, RunCtx, RunEvent, RunResult, Runtime, RuntimeError};
use crate::validate::{ValidationError, ValidationLimits, validate_graph};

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
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            validation: ValidationLimits::default(),
            max_node_output_bytes: 256 * 1024,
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
    pub async fn run(
        &self,
        graph: &Graph,
        inputs: &HashMap<String, String>,
        ctx: &RunCtx,
        runtime: &dyn Runtime,
        emit: &mut (dyn FnMut(RunEvent) + Send),
    ) -> Result<RunResult, EngineError> {
        let descriptors = crate::model::descriptors_with(runtime);
        let order = validate_graph(graph, &descriptors, &self.limits.validation)?;
        let mut outputs: BTreeMap<String, NodeOutput> = BTreeMap::new();
        let mut warnings: Vec<String> = Vec::new();

        for node_id in &order {
            let node = graph
                .node(node_id)
                .expect("topo order only yields real nodes");
            emit(RunEvent::NodeStarted {
                node_id: node.id.clone(),
                node_type: node.type_.clone(),
            });
            let result = self
                .run_node(graph, node, inputs, &outputs, ctx, runtime)
                .await;
            match result {
                Ok(out) => {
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

        let result = RunResult { outputs, warnings };
        emit(RunEvent::RunFinished {
            result: Box::new(result.clone()),
        });
        Ok(result)
    }

    async fn run_node(
        &self,
        graph: &Graph,
        node: &crate::model::Node,
        inputs: &HashMap<String, String>,
        outputs: &BTreeMap<String, NodeOutput>,
        ctx: &RunCtx,
        runtime: &dyn Runtime,
    ) -> Result<NodeOutput, RuntimeError> {
        let desc_category = if node.type_ == "llm.prompt" {
            NodeCategory::Llm
        } else if node.type_.starts_with("input.") {
            NodeCategory::Input
        } else {
            NodeCategory::Output
        };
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
                    Ok(NodeOutput {
                        text: self.truncate(text),
                        meta: json!({ "source": "text" }),
                    })
                } else {
                    let provider = node.type_.strip_prefix("input.").unwrap_or(&node.type_);
                    let out = runtime.run_input(provider, node, ctx).await?;
                    Ok(NodeOutput {
                        text: self.truncate(out.text),
                        meta: out.meta,
                    })
                }
            }
            NodeCategory::Llm => {
                let cfg = &node.config;
                let template = cfg.get("template").and_then(Value::as_str).unwrap_or("");
                // Gather incoming edges keyed by to_port. Input fetches
                // (external data) are untrusted; engine-internal outputs
                // (text constants, previous LLM answers) are trusted.
                let mut ports: BTreeMap<String, PortValue> = BTreeMap::new();
                for (port, edges) in graph.incoming(&node.id) {
                    for e in edges {
                        if let Some(src) = outputs.get(&e.from) {
                            let trusted = !graph
                                .node(&e.from)
                                .map(|n| n.type_.starts_with("input.") && n.type_ != "input.text")
                                .unwrap_or(false);
                            ports.insert(
                                port.clone(),
                                PortValue {
                                    text: src.text.clone(),
                                    trusted,
                                },
                            );
                        }
                    }
                }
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
                Ok(NodeOutput {
                    text: self.truncate(out.text),
                    meta: out.meta,
                })
            }
            NodeCategory::Output => {
                // output.text: passthrough of the single `in` port.
                let incoming = graph.incoming(&node.id);
                let text = incoming
                    .get("in")
                    .and_then(|edges| edges.first())
                    .and_then(|e| outputs.get(&e.from))
                    .map(|o| o.text.clone())
                    .unwrap_or_default();
                Ok(NodeOutput {
                    text,
                    meta: json!({ "format": cfg_format(&node.config) }),
                })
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

fn cfg_format(cfg: &Value) -> String {
    cfg.get("format")
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string()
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

    #[async_trait]
    impl Runtime for StubRuntime {
        fn extra_node_descriptors(&self) -> Vec<NodeDescriptor> {
            vec![NodeDescriptor {
                type_id: "input.demo".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                has_output: true,
                hint: "demo".into(),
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
    }

    fn ctx() -> RunCtx {
        RunCtx {
            user_id: Uuid::nil(),
            run_id: Uuid::new_v4(),
            deadline: std::time::Instant::now() + Duration::from_secs(60),
            max_node_output_bytes: 256 * 1024,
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
        // External input was fence-wrapped when injected.
        assert!(llm_out.contains("<untrusted_input>\nEXTERNAL DATA\n</untrusted_input>"));
        // output.text passed the llm output through.
        assert_eq!(result.outputs["out"].text, llm_out.clone());
        // Event order: started src, output src, started llm, …
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                RunEvent::NodeStarted { .. } => "started",
                RunEvent::NodeOutput { .. } => "output",
                RunEvent::NodeSkipped { .. } => "skipped",
                RunEvent::NodeError { .. } => "error",
                RunEvent::RunFinished { .. } => "finished",
                RunEvent::RunFailed { .. } => "failed",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "started", "output", "started", "output", "started", "output", "finished"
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
}

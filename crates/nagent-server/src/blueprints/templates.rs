//! Shipped blueprint templates (L2 daily proactive brief, plan
//! `1797365547598`, consolidated §3.5).
//!
//! Blueprints are per-user DB rows, so "shipped" means the binary
//! carries the reference graph and `POST
//! /api/blueprints/templates/{name}/install` materializes blueprint +
//! task rows for the caller. The digest node's `model` carries
//! [`MODEL_PLACEHOLDER`] until install time, when it is replaced with
//! the instance's `[llm].default_model` — a shipped template cannot
//! know the operator's model, and `llm.prompt` requires a non-empty
//! one. The installed row holds a concrete model like any user
//! blueprint: it is the node's LLM, selectable/editable in the
//! blueprint editor (which lists the instance models **and** the
//! caller's per-user provider models), and `resolve_upstream` honours
//! a full `provider/model` id at run time.
//!
//! Customization after install: task `params` (the `input.*` node
//! fields — e.g. the weather `location`), duplicate + edit the graph
//! (including the digest model), or the schedule's cron/report/
//! autonomy.

use serde_json::Value;

/// Placeholder the digest node's `model` carries until install time,
/// when it is replaced with the instance's `[llm].default_model`.
pub const MODEL_PLACEHOLDER: &str = "__instance_default__";

/// One shipped template as embedded (`{name, description, graph}`).
#[derive(Debug)]
pub struct ShippedTemplate {
    pub name: String,
    pub description: String,
    pub graph: Value,
}

const DAILY_BRIEF: &str = include_str!("templates/daily-brief.json");
const PR_REVIEW: &str = include_str!("templates/pr-review.json");

/// The shipped templates, in palette order. The embedded JSON is
/// parse-validated by the unit tests; a malformed template is a
/// build-time bug, surfaced there rather than panicking at request
/// time.
pub fn shipped_templates() -> Vec<ShippedTemplate> {
    let mut out = Vec::new();
    for embedded in [DAILY_BRIEF, PR_REVIEW] {
        let v: Value = serde_json::from_str(embedded).expect("shipped template is valid JSON");
        out.push(ShippedTemplate {
            name: v["name"].as_str().expect("template has a name").to_string(),
            description: v["description"].as_str().unwrap_or("").to_string(),
            graph: v["graph"].clone(),
        });
    }
    out
}

/// Replace every [`MODEL_PLACEHOLDER`] occurrence in `graph` with
/// `default_model` (deep, string-exact). A no-op clone when the model
/// is empty, so the caller decides how to surface a missing
/// `[llm].default_model`.
pub fn resolve_model_placeholders(graph: &Value, default_model: &str) -> Value {
    if default_model.is_empty() {
        return graph.clone();
    }
    resolve_inner(graph, default_model)
}

fn resolve_inner(value: &Value, default_model: &str) -> Value {
    match value {
        Value::String(s) if s == MODEL_PLACEHOLDER => Value::String(default_model.to_string()),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| resolve_inner(v, default_model))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), resolve_inner(v, default_model));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nagent_blueprints::model::{
        Graph, NodeCategory, NodeDescriptor, PortType, core_descriptors,
    };
    use std::collections::BTreeMap;

    fn template(name: &str) -> ShippedTemplate {
        shipped_templates()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("template {name} is not shipped"))
    }

    /// Mirrors the server's `tool.<agent>` descriptor derivation
    /// (`derive_input_ports`): the untyped `input` channel plus one
    /// typed port per schema property.
    fn tool_descriptors() -> BTreeMap<String, NodeDescriptor> {
        let mut map: BTreeMap<String, NodeDescriptor> = core_descriptors()
            .into_iter()
            .map(|d| (d.type_id.clone(), d))
            .collect();
        for (type_id, props) in [
            (
                "tool.github_review_pr",
                vec![
                    ("repo", "string"),
                    ("number", "integer"),
                    ("account", "string"),
                ],
            ),
            (
                "tool.github_add_pr_comment",
                vec![
                    ("repo", "string"),
                    ("number", "integer"),
                    ("body", "string"),
                    ("account", "string"),
                ],
            ),
        ] {
            let input_port_types: Vec<(String, PortType)> = props
                .iter()
                .map(|(name, ty)| {
                    (
                        (*name).to_string(),
                        if *ty == "integer" {
                            PortType::Number
                        } else {
                            PortType::Text
                        },
                    )
                })
                .collect();
            let mut input_ports = vec!["input".to_string()];
            input_ports.extend(input_port_types.iter().map(|(n, _)| n.clone()));
            map.insert(
                type_id.to_string(),
                NodeDescriptor {
                    type_id: type_id.to_string(),
                    category: NodeCategory::Tool,
                    input_ports,
                    input_port_types,
                    output_ports: vec![],
                    has_output: true,
                    hint: "test descriptor".into(),
                    schema: None,
                },
            );
        }
        map
    }

    #[test]
    fn daily_brief_is_embedded_and_parses() {
        let templates = shipped_templates();
        assert_eq!(templates.len(), 2);
        let t = template("daily-brief");
        assert!(!t.description.is_empty());
        assert!(
            t.description.len() <= 512,
            "description fits MAX_DESCRIPTION_BYTES"
        );
        let nodes = t.graph["nodes"].as_array().unwrap();
        let types: Vec<&str> = nodes.iter().map(|n| n["type"].as_str().unwrap()).collect();
        assert!(types.contains(&"input.email_inbox"));
        assert!(types.contains(&"input.caldav_today"));
        assert!(types.contains(&"input.github_notifications"));
        assert!(types.contains(&"input.reminders"));
        assert!(types.contains(&"input.weather"));
        assert!(types.contains(&"llm.prompt"));
        assert!(types.contains(&"output.text"));
    }

    /// HL12: the pr-review template graph — repo + PR-number inputs,
    /// the read-only review bundle agent, one LLM round, the
    /// human-gated comment agent, and the terminal output. The graph
    /// must validate against the descriptors the server derives for
    /// the two tool agents (typed `number` port included).
    #[test]
    fn pr_review_template_is_embedded_and_validates() {
        let t = template("pr-review");
        assert!(!t.description.is_empty());
        assert!(
            t.description.len() <= 512,
            "description fits MAX_DESCRIPTION_BYTES"
        );
        let nodes = t.graph["nodes"].as_array().unwrap();
        let types: Vec<&str> = nodes.iter().map(|n| n["type"].as_str().unwrap()).collect();
        assert!(types.contains(&"input.text"));
        assert!(types.contains(&"tool.github_review_pr"));
        assert!(types.contains(&"tool.github_add_pr_comment"));
        assert!(types.contains(&"llm.prompt"));
        assert!(types.contains(&"output.text"));
        let draft = nodes.iter().find(|n| n["id"] == "draft").unwrap();
        assert_eq!(
            draft["config"]["model"],
            Value::String(MODEL_PLACEHOLDER.into()),
            "the LLM round carries the model placeholder like every shipped template"
        );
        let graph: Graph = serde_json::from_value(t.graph.clone()).unwrap();
        let descriptors = tool_descriptors();
        nagent_blueprints::validate::validate_graph(
            &graph,
            &descriptors,
            &nagent_blueprints::validate::ValidationLimits::default(),
        )
        .expect("the pr-review template graph must validate");
    }

    #[test]
    fn digest_node_carries_the_model_placeholder() {
        let t = &shipped_templates()[0];
        let digest = t.graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "digest")
            .unwrap();
        assert_eq!(
            digest["config"]["model"],
            Value::String(MODEL_PLACEHOLDER.into())
        );
    }

    #[test]
    fn placeholder_resolution_is_deep_and_exact() {
        let graph = serde_json::json!({
            "nodes": [
                { "config": { "model": MODEL_PLACEHOLDER } },
                { "config": { "model": "real/model", "nested": [MODEL_PLACEHOLDER] } },
                { "config": { "model": "__instance_default__x" } },
            ]
        });
        let resolved = resolve_model_placeholders(&graph, "inst/model");
        let nodes = resolved["nodes"].as_array().unwrap();
        assert_eq!(nodes[0]["config"]["model"], "inst/model");
        assert_eq!(nodes[1]["config"]["model"], "real/model");
        assert_eq!(nodes[1]["config"]["nested"][0], "inst/model");
        // Exact-string match only: a near-miss is left untouched.
        assert_eq!(nodes[2]["config"]["model"], "__instance_default__x");
    }

    #[test]
    fn empty_default_model_is_a_no_op() {
        let graph = serde_json::json!({ "config": { "model": MODEL_PLACEHOLDER } });
        let resolved = resolve_model_placeholders(&graph, "");
        assert_eq!(resolved["config"]["model"], MODEL_PLACEHOLDER);
    }
}

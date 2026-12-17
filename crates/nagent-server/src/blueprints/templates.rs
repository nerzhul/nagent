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

/// The shipped templates, in palette order. The embedded JSON is
/// parse-validated by the unit tests; a malformed template is a
/// build-time bug, surfaced there rather than panicking at request
/// time.
pub fn shipped_templates() -> Vec<ShippedTemplate> {
    let v: Value = serde_json::from_str(DAILY_BRIEF).expect("shipped template is valid JSON");
    vec![ShippedTemplate {
        name: v["name"].as_str().expect("template has a name").to_string(),
        description: v["description"].as_str().unwrap_or("").to_string(),
        graph: v["graph"].clone(),
    }]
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

    #[test]
    fn daily_brief_is_embedded_and_parses() {
        let templates = shipped_templates();
        assert_eq!(templates.len(), 1);
        let t = &templates[0];
        assert_eq!(t.name, "daily-brief");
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

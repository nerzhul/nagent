//! `{{port}}` template rendering (plan 1796228370881 §3).
//!
//! The only templating feature is `{{port_name}}` substitution.
//! Deliberately no conditionals / loops / code — the template is pure
//! string interpolation, so it cannot execute anything.

use std::collections::BTreeMap;

/// Fence wrapped around upstream outputs that come from external
/// sources (the same posture as the LLM tool loop's untrusted-input
/// fence, `llm/tool_loop.rs` §3.5): PR / story content must not be
/// able to impersonate instructions.
pub const UNTRUSTED_OPEN: &str = "<untrusted_input>\n";
pub const UNTRUSTED_CLOSE: &str = "\n</untrusted_input>";

/// One resolved input port: the upstream output text plus whether it
/// is trusted (engine-internal values like a previous LLM answer are
/// trusted; `input.*` fetches of external data are not).
#[derive(Debug, Clone)]
pub struct PortValue {
    pub text: String,
    /// Typed payload carried by the edge (plan 1797432465368 phase
    /// 1). Phase 2 wires the engine to populate it from the source
    /// node's typed output; today every source produces its text as a
    /// JSON string, so `value` mirrors `text`.
    pub value: serde_json::Value,
    pub trusted: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("template references unknown port `{{{{{0}}}}}`")]
    UnknownPort(String),
    #[error("empty port name in template at byte {0}")]
    EmptyPortName(usize),
}

/// Extract the `{{port}}` placeholder names from a template, in order
/// of first appearance, deduplicated.
pub fn placeholders(template: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = template.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(close) = template[i + 2..].find("}}")
        {
            let name = template[i + 2..i + 2 + close].trim();
            if !name.is_empty() && !out.iter().any(|p| p == name) {
                out.push(name.to_string());
            }
            i += 2 + close + 2;
            continue;
        }
        i += 1;
    }
    out
}

/// Render `template` by replacing each `{{port}}` with the port's
/// text. Untrusted ports are fence-wrapped. Unknown ports are an
/// error (validation should have caught them; a skipped upstream
/// node resolves its ports to an empty *trusted* value by the engine
/// instead, so a skipped node never hard-fails the run).
pub fn render_template(
    template: &str,
    ports: &BTreeMap<String, PortValue>,
) -> Result<String, RenderError> {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            match template[i + 2..].find("}}") {
                Some(close) => {
                    let name = template[i + 2..i + 2 + close].trim();
                    if name.is_empty() {
                        return Err(RenderError::EmptyPortName(i));
                    }
                    let value = ports
                        .get(name)
                        .ok_or_else(|| RenderError::UnknownPort(name.to_string()))?;
                    if value.trusted {
                        out.push_str(&value.text);
                    } else {
                        out.push_str(UNTRUSTED_OPEN);
                        out.push_str(&value.text);
                        out.push_str(UNTRUSTED_CLOSE);
                    }
                    i += 2 + close + 2;
                    continue;
                }
                None => {
                    out.push_str(&template[i..]);
                    break;
                }
            }
        }
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&template[i..i + ch_len]);
        i += ch_len;
    }
    Ok(out)
}

/// Collect the `{{port}}` placeholder names used inside every string
/// leaf of a JSON value (v2 `tool.*` args templates), deduplicated, in
/// order of first appearance.
pub fn placeholders_in_value(v: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    collect_placeholders(v, &mut out);
    out
}

fn collect_placeholders(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => {
            for p in placeholders(s) {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_placeholders(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (_k, val) in map {
                collect_placeholders(val, out);
            }
        }
        _ => {}
    }
}

/// Render a v2 `tool.*` args template: every string leaf gets
/// `{{port}}` substitution (untrusted ports are fence-wrapped, exactly
/// like `llm.prompt` templates); non-string leaves pass through
/// unchanged so arrays/numbers/booleans stay structural.
pub fn render_args(
    template: &serde_json::Value,
    ports: &BTreeMap<String, PortValue>,
) -> Result<serde_json::Value, RenderError> {
    match template {
        serde_json::Value::String(s) => Ok(serde_json::Value::String(render_template(s, ports)?)),
        serde_json::Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(render_args(item, ports)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, val) in map {
                out.insert(k.clone(), render_args(val, ports)?);
            }
            Ok(serde_json::Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports(entries: &[(&str, &str, bool)]) -> BTreeMap<String, PortValue> {
        entries
            .iter()
            .map(|(k, v, t)| {
                let text = v.to_string();
                (
                    k.to_string(),
                    PortValue {
                        text: text.clone(),
                        value: serde_json::Value::String(text),
                        trusted: *t,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn placeholders_extracted_in_order() {
        assert_eq!(
            placeholders("hi {{input}} and {{ctx}} and {{input}}"),
            vec!["input".to_string(), "ctx".to_string()]
        );
    }

    #[test]
    fn render_trusted_and_untrusted() {
        let p = ports(&[("input", "PR body", false), ("note", "ok", true)]);
        let out = render_template("A: {{note}}\nB: {{input}}", &p).unwrap();
        assert_eq!(
            out,
            format!("A: ok\nB: {UNTRUSTED_OPEN}PR body{UNTRUSTED_CLOSE}")
        );
    }

    #[test]
    fn unknown_port_errors() {
        let p = ports(&[]);
        assert!(matches!(
            render_template("{{nope}}", &p),
            Err(RenderError::UnknownPort(_))
        ));
    }

    #[test]
    fn unicode_passthrough() {
        let p = ports(&[("input", "héllo wörld", true)]);
        assert_eq!(render_template("{{input}}!", &p).unwrap(), "héllo wörld!");
        assert_eq!(render_template("no ports {{ ", &p).unwrap(), "no ports {{ ");
    }

    #[test]
    fn args_rendering_substitutes_string_leaves_only() {
        let p = ports(&[("input", "PR body", false), ("name", "main.rs", true)]);
        let tpl = serde_json::json!({
            "path": "src/{{name}}",
            "body": "review: {{input}}",
            "argv": ["cargo", "test"],
            "limit": 10,
            "nested": { "note": "{{name}}" }
        });
        let out = render_args(&tpl, &p).unwrap();
        assert_eq!(out["path"], "src/main.rs");
        assert_eq!(
            out["body"],
            format!("review: {UNTRUSTED_OPEN}PR body{UNTRUSTED_CLOSE}")
        );
        assert_eq!(out["argv"], serde_json::json!(["cargo", "test"]));
        assert_eq!(out["limit"], 10);
        assert_eq!(out["nested"]["note"], "main.rs");
    }

    #[test]
    fn args_placeholders_collected_from_all_string_leaves() {
        let tpl = serde_json::json!({ "a": "{{x}}", "b": ["{{y}}", 1], "c": { "d": "{{x}}" } });
        assert_eq!(placeholders_in_value(&tpl), vec!["x", "y"]);
    }
}

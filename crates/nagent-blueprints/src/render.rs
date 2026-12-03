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
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(close) = template[i + 2..].find("}}") {
                let name = template[i + 2..i + 2 + close].trim();
                if !name.is_empty() && !out.iter().any(|p| p == name) {
                    out.push(name.to_string());
                }
                i += 2 + close + 2;
                continue;
            }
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
                (
                    k.to_string(),
                    PortValue {
                        text: v.to_string(),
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
}

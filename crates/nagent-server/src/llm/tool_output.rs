//! Tool-result content as seen by the model vs. by the UI.
//!
//! The full payload always streams to the browser over the `tool_result`
//! SSE event; only [`llm_visible_tool_content`] enters the next round's
//! prompt. Oversized results are replaced by a short structured summary
//! (size, error lines, tail) so a 50k-token log never lands in the
//! context window.

use crate::config::llm::LlmConfig;

const MAX_ERROR_LINES: usize = 10;
const TAIL_LINES: usize = 20;

pub(crate) fn llm_visible_tool_content(tool_name: &str, payload: &str, cfg: &LlmConfig) -> String {
    if !cfg.tool_prompt_summarize || payload.chars().count() <= cfg.tool_prompt_max_chars as usize {
        return payload.to_string();
    }
    summarize(tool_name, payload)
}

fn summarize(tool_name: &str, payload: &str) -> String {
    let total_chars = payload.chars().count();
    let lines: Vec<&str> = payload.lines().collect();
    let error_lines: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            let l = l.to_lowercase();
            l.contains("error") || l.contains("failed") || l.contains("panicked")
        })
        .take(MAX_ERROR_LINES)
        .map(|(i, l)| format!("L{}: {}", i + 1, l.chars().take(300).collect::<String>()))
        .collect();
    let tail: Vec<&str> = lines
        .iter()
        .rev()
        .take(TAIL_LINES)
        .copied()
        .collect::<Vec<_>>();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    let mut out = format!(
        "[tool output summarized: {tool_name} returned {total_chars} chars / {} lines; \
         the full payload was streamed to the UI]\n",
        lines.len()
    );
    if !error_lines.is_empty() {
        out.push_str("error lines:\n");
        for l in error_lines {
            out.push_str(&l);
            out.push('\n');
        }
    }
    out.push_str("tail (last lines):\n");
    for l in tail {
        out.push_str(l.chars().take(300).collect::<String>().as_str());
        out.push('\n');
    }
    out
}

/// Rewrite the `content` of client-sent `role: "tool"` history
/// messages that exceed `tool_prompt_max_chars`, so the next turn's
/// prompt does not re-carry raw tool output (the client re-sends the
/// full history every turn — see roadmap §1.2 pain point 1). In-loop
/// results are already summarized by the tool loop; this covers only
/// the history the client sends back. Non-string `content` (multimodal
/// arrays) is left untouched. Returns the number of rewritten
/// messages. The input is untrusted (AGENTS.md §6): same rules as
/// in-loop results.
pub(crate) fn summarize_client_tool_history(
    body: &mut serde_json::Value,
    cfg: &LlmConfig,
) -> usize {
    if !cfg.tool_prompt_summarize {
        return 0;
    }
    let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return 0;
    };
    let mut rewritten = 0;
    for m in messages.iter_mut() {
        if m.get("role").and_then(|r| r.as_str()) != Some("tool") {
            continue;
        }
        let Some(content) = m.get("content").and_then(|c| c.as_str()) else {
            continue;
        };
        if content.chars().count() <= cfg.tool_prompt_max_chars as usize {
            continue;
        }
        let name = m
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string();
        let summarized = llm_visible_tool_content(&name, content, cfg);
        m["content"] = serde_json::Value::String(summarized);
        rewritten += 1;
    }
    rewritten
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(summarize: bool, max_chars: u32) -> LlmConfig {
        LlmConfig {
            tool_prompt_summarize: summarize,
            tool_prompt_max_chars: max_chars,
            ..Default::default()
        }
    }

    #[test]
    fn small_payload_passes_through() {
        let c = cfg(true, 8000);
        assert_eq!(llm_visible_tool_content("t", "hello", &c), "hello");
    }

    #[test]
    fn kill_switch_returns_full_payload() {
        let c = cfg(false, 10);
        let big = "x".repeat(100);
        assert_eq!(llm_visible_tool_content("t", &big, &c), big);
    }

    #[test]
    fn oversized_payload_is_summarized_with_error_lines_and_tail() {
        let c = cfg(true, 100);
        let mut log = String::new();
        for i in 1..=50 {
            log.push_str(&format!("line {i}\n"));
        }
        log.push_str("error: build failed at step 7\n");
        log.push_str("panic in test_x\n");
        let out = llm_visible_tool_content("local_exec", &log, &c);
        assert!(out.contains("[tool output summarized: local_exec"));
        assert!(out.contains("error lines:"));
        assert!(out.contains("L51: error: build failed at step 7"));
        assert!(out.contains("panic in test_x"));
        assert!(out.contains("line 50"));
        assert!(!out.contains("line 1\n"));
        assert!(out.chars().count() < log.chars().count());
    }

    #[test]
    fn boundary_is_inclusive() {
        let c = cfg(true, 10);
        let exact = "a".repeat(10);
        assert_eq!(llm_visible_tool_content("t", &exact, &c), exact);
    }

    #[test]
    fn client_history_tool_messages_over_cap_are_summarized() {
        let c = cfg(true, 100);
        let big = "y".repeat(500);
        let mut body = serde_json::json!({
            "messages": [
                { "role": "user", "content": "run the tests" },
                { "role": "assistant", "content": null, "tool_calls": [{ "id": "t1" }] },
                { "role": "tool", "tool_call_id": "t1", "name": "local_exec", "content": big },
                { "role": "tool", "tool_call_id": "t2", "name": "local_read_file", "content": "small" },
                { "role": "tool", "tool_call_id": "t3", "content": [{ "type": "text" }] },
                { "role": "user", "content": "and now?" },
            ]
        });
        let n = summarize_client_tool_history(&mut body, &c);
        assert_eq!(n, 1);
        let msgs = body["messages"].as_array().unwrap();
        let summarized = msgs[2]["content"].as_str().unwrap();
        assert!(summarized.contains("[tool output summarized: local_exec"));
        assert!(!summarized.contains(&"y".repeat(500)));
        assert_eq!(msgs[3]["content"], "small");
        assert!(msgs[4]["content"].is_array());
    }

    #[test]
    fn client_history_kill_switch_leaves_everything() {
        let c = cfg(false, 10);
        let mut body = serde_json::json!({
            "messages": [
                { "role": "tool", "tool_call_id": "t1", "name": "local_exec", "content": "z".repeat(500) },
            ]
        });
        assert_eq!(summarize_client_tool_history(&mut body, &c), 0);
        assert_eq!(body["messages"][0]["content"].as_str().unwrap().len(), 500);
    }
}

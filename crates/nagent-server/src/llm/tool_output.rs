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
}

//! `llm::summarize` — the shared non-streaming summarizer.
//!
//! Extracted from [`crate::llm::tool_loop`] (plan 1797586592010 §5.1)
//! so the compaction funnels and the PM2 session-digest producers
//! (archive ensure-digest, the manual summarize route) share ONE
//! upstream call shape: the same provider adapter, the same
//! non-streaming response normalizer, the same timeout and token cap.
//!
//! Two prompts live here:
//!
//! - [`COMPACTION_SYSTEM_PROMPT`] — the compaction summary (behavior
//!   unchanged from the tool loop: verbatim paths / commands / errors,
//!   open questions, structured bullets).
//! - [`DIGEST_SYSTEM_PROMPT`] — the session digest (PM2): goals,
//!   decisions, project facts / gotchas, open questions, next steps —
//!   the handoff-oriented shape a future session (or a human reading
//!   the Settings → Memory browser) needs.

use std::time::Duration;

use serde_json::Value;
use tracing::warn;

use crate::config::LlmConfig;
use crate::llm::provider::adapt_request_body;

/// System prompt handed to the summarizer during a compaction. The
/// emphasis on verbatim paths/commands/errors is deliberate: a summary
/// that paraphrases `/src/app/main.rs` or a stack trace makes the
/// continued conversation useless.
const COMPACTION_SYSTEM_PROMPT: &str = "You compress an ongoing assistant conversation into a \
summary that lets the work continue without the original messages. Preserve VERBATIM every file \
path, shell command, identifier, error text, numeric value, decision and user preference. Keep \
open questions and the plan's current state. Use short structured bullets grouped by topic. Omit \
small talk, greetings and anything already resolved. Do not invent facts and do not add \
commentary about the summary itself.";

/// System prompt for the PM2 session digest (plan 1797586592010
/// §5.1). The digest is the cross-session handoff artifact: a future
/// session on the same project receives it (bounded, fenced) instead
/// of the raw history. It asks for the five sections the plan names —
/// goals, decisions, project facts / gotchas, open questions, next
/// steps — and forbids credentials (the writer scans anyway; the
/// prompt is the first line of defense).
const DIGEST_SYSTEM_PROMPT: &str = "You write a session digest for a developer assistant: a \
compact handoff other sessions on the SAME project can use to continue the work. Structure it as \
short Markdown sections: ## Goals, ## Decisions, ## Project facts & gotchas, ## Open questions, \
## Next steps. Preserve VERBATIM every file path, shell command, identifier and error text that \
matters. Omit small talk and anything already resolved. Do not invent facts. Never include \
secrets, API keys, tokens or passwords. Do not add commentary about the digest itself.";

/// Hard timeout on the summarizer round (same budget the compaction
/// funnel always used).
const SUMMARIZE_TIMEOUT: Duration = Duration::from_secs(120);

/// Ask the upstream to summarize `messages`, non-streaming, with the
/// compaction prompt. Returns `None` on any failure — the caller then
/// falls back to shrink-drop.
pub(crate) async fn summarize_history(
    http: &reqwest::Client,
    body: &Value,
    cfg: &LlmConfig,
    messages: &[Value],
) -> Option<String> {
    summarize_with_prompt(http, body, cfg, messages, COMPACTION_SYSTEM_PROMPT).await
}

/// Ask the upstream to write a SESSION DIGEST for `messages`
/// (non-streaming, digest prompt). Same failure contract as
/// [`summarize_history`]: `None` means "no digest this time".
pub(crate) async fn summarize_for_digest(
    http: &reqwest::Client,
    body: &Value,
    cfg: &LlmConfig,
    messages: &[Value],
) -> Option<String> {
    summarize_with_prompt(http, body, cfg, messages, DIGEST_SYSTEM_PROMPT).await
}

/// The shared summarizer body: system prompt + conversation, tools
/// stripped, provider adapter applied, compaction token budget
/// enforced, non-streaming. The only difference between the compaction
/// and digest callers is the system prompt.
async fn summarize_with_prompt(
    http: &reqwest::Client,
    body: &Value,
    cfg: &LlmConfig,
    messages: &[Value],
    system_prompt: &str,
) -> Option<String> {
    let mut wire_messages: Vec<Value> = Vec::with_capacity(messages.len() + 1);
    wire_messages.push(serde_json::json!({
        "role": "system",
        "content": system_prompt,
    }));
    wire_messages.extend(messages.iter().cloned());
    let mut request = serde_json::json!({
        "model": body.get("model").cloned().unwrap_or(Value::Null),
        "messages": wire_messages,
        "stream": false,
    });
    // The summarizer needs no tools, and offering them would let the
    // model answer with a tool call instead of a summary.
    if let Some(obj) = request.as_object_mut() {
        obj.remove("tools");
        obj.remove("tool_choice");
    }
    // Route through the single adapter so the summarizer call gets
    // the same provider rules as every other send (message
    // sanitizing, temperature lock, stream_options gating).
    adapt_request_body(&mut request, cfg);
    // Inserted after the adapter on purpose: it would overwrite
    // `max_tokens` with `[llm].max_tokens`, and the compaction
    // budget must win.
    if let Some(obj) = request.as_object_mut() {
        obj.insert(
            "max_tokens".into(),
            serde_json::json!(cfg.compact_summary_max_tokens),
        );
    }
    let resp = crate::llm::send::chat_request(http, cfg, &request)
        .timeout(SUMMARIZE_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let parsed: Value = resp.json().await.ok()?;
    let Some(text) = crate::llm::response::response_assistant_text(&parsed) else {
        warn!(
            shape = %crate::llm::response::describe_response_shape(&parsed),
            "summarizer: unrecognized upstream response shape"
        );
        return None;
    };
    let text = text.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_prompt_asks_for_the_handoff_sections() {
        // Guard the plan's digest shape: the five named sections and
        // the no-credentials rule must stay in the prompt — the
        // digest is the cross-session handoff artifact.
        for section in [
            "## Goals",
            "## Decisions",
            "## Project facts & gotchas",
            "## Open questions",
            "## Next steps",
        ] {
            assert!(
                DIGEST_SYSTEM_PROMPT.contains(section),
                "digest prompt must ask for {section:?}"
            );
        }
        assert!(DIGEST_SYSTEM_PROMPT.contains("Never include"));
        // The compaction prompt keeps its verbatim emphasis — the
        // extraction must not have changed it.
        assert!(COMPACTION_SYSTEM_PROMPT.contains("VERBATIM"));
    }
}

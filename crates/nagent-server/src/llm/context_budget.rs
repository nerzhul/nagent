//! History rewriting for context-window management: unit grouping,
//! shrink-drop and summary substitution.
//!
//! The conversation is a flat `messages` array, but it is not safe to
//! drop arbitrary entries: an `assistant` message carrying `tool_calls`
//! must stay grouped with the `role: "tool"` messages that answer those
//! calls, otherwise the upstream rejects the next request ("tool message
//! without a preceding tool_call"). Everything here therefore works on
//! *units*:
//!
//! - an `assistant` message with `tool_calls` absorbs the `role: "tool"`
//!   messages that follow it, up to the next non-tool message;
//! - every other message is a unit of its own.
//!
//! Leading `role: "system"` messages are never dropped and never
//! summarized: they carry the operator's prompt and the per-user
//! integration block.

use serde_json::{Value, json};

/// How much of the conversation the compaction keeps verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budget {
    /// Number of trailing units kept verbatim.
    pub keep_last: usize,
}

/// One indivisible chunk of the conversation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Unit {
    /// Indexes into the original `messages` array.
    pub indexes: Vec<usize>,
}

/// Split the non-system tail of `messages` into units.
///
/// Returns `(system_count, units)`: how many leading system messages were
/// kept aside, and the units built from the rest.
pub(crate) fn split_units(messages: &[Value]) -> (usize, Vec<Unit>) {
    let system_count = messages
        .iter()
        .position(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .unwrap_or(messages.len());
    let mut units = Vec::new();
    let mut i = system_count;
    while i < messages.len() {
        let mut indexes = vec![i];
        let has_tool_calls = messages[i]
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        i += 1;
        if has_tool_calls {
            while i < messages.len()
                && messages[i].get("role").and_then(Value::as_str) == Some("tool")
            {
                indexes.push(i);
                i += 1;
            }
        }
        units.push(Unit { indexes });
    }
    (system_count, units)
}

/// Drop the oldest non-system units until at most `budget.keep_last`
/// remain. System messages always survive. Returns `true` when the
/// history actually changed.
pub(crate) fn shrink_history(body: &mut Value, budget: Budget) -> bool {
    let Some(messages) = body.get("messages").and_then(Value::as_array).cloned() else {
        return false;
    };
    let (system_count, units) = split_units(&messages);
    if units.len() <= budget.keep_last {
        return false;
    }
    let drop_count = units.len() - budget.keep_last;
    let kept_indexes: Vec<usize> = units[drop_count..]
        .iter()
        .flat_map(|u| u.indexes.iter().copied())
        .collect();
    let rewritten = rebuild(&messages, system_count, None, &kept_indexes);
    body["messages"] = Value::Array(rewritten);
    true
}

/// Replace the older units with a single summary system message,
/// keeping the last `budget.keep_last` units verbatim. Returns `None`
/// when there is nothing worth compacting (the older set is empty or
/// consists only of the units we would have kept).
pub(crate) fn compacted_messages(
    messages: &[Value],
    budget: Budget,
    summary: &str,
) -> Option<Vec<Value>> {
    let (system_count, units) = split_units(messages);
    if units.len() <= budget.keep_last {
        return None;
    }
    let compact_count = units.len() - budget.keep_last;
    let kept_indexes: Vec<usize> = units[compact_count..]
        .iter()
        .flat_map(|u| u.indexes.iter().copied())
        .collect();
    let note = format!(
        "Auto-compacted summary of the earlier conversation ({} messages):\n{}",
        units[..compact_count]
            .iter()
            .map(|u| u.indexes.len())
            .sum::<usize>(),
        summary.trim()
    );
    Some(rebuild(messages, system_count, Some(&note), &kept_indexes))
}

/// Build the conversation to hand to the summarizer: the leading system
/// messages plus the older units, with the trailing ones dropped.
pub(crate) fn messages_to_summarize(messages: &[Value], budget: Budget) -> Option<Vec<Value>> {
    let (system_count, units) = split_units(messages);
    if units.len() <= budget.keep_last {
        return None;
    }
    let compact_count = units.len() - budget.keep_last;
    let older_indexes: Vec<usize> = units[..compact_count]
        .iter()
        .flat_map(|u| u.indexes.iter().copied())
        .collect();
    Some(rebuild(messages, system_count, None, &older_indexes))
}

fn rebuild(
    messages: &[Value],
    system_count: usize,
    summary: Option<&str>,
    kept_indexes: &[usize],
) -> Vec<Value> {
    let mut out: Vec<Value> = messages[..system_count].to_vec();
    if let Some(note) = summary {
        out.push(json!({"role": "system", "content": note}));
    }
    out.extend(kept_indexes.iter().map(|i| messages[*i].clone()));
    out
}

/// Rough prompt size of `messages`, in tokens (`chars / 4`). Only used
/// when the upstream reports no usage of its own; the result is always
/// flagged as an estimate so the UI can render it with a `~`.
pub(crate) fn estimate_prompt_tokens(messages: &Value) -> u64 {
    fn text_of(v: &Value) -> usize {
        match v {
            Value::String(s) => s.len(),
            Value::Array(a) => a.iter().map(text_of).sum(),
            Value::Object(o) => o.iter().map(|(k, v)| k.len() + text_of(v)).sum(),
            _ => 0,
        }
    }
    let chars = text_of(messages);
    (chars / 4) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: &str) -> Value {
        json!({"role": role, "content": content})
    }

    fn assistant_tool_call(id: &str) -> Value {
        json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{"id": id, "type": "function", "function": {"name": "t", "arguments": "{}"}}]
        })
    }

    fn tool_result(id: &str) -> Value {
        json!({"role": "tool", "tool_call_id": id, "content": "result"})
    }

    fn body_with(messages: Vec<Value>) -> Value {
        json!({"model": "m", "messages": messages})
    }

    #[test]
    fn groups_tool_calls_with_their_results() {
        let messages = vec![
            msg("system", "sys"),
            msg("user", "u1"),
            assistant_tool_call("c1"),
            tool_result("c1"),
            assistant_tool_call("c2"),
            tool_result("c2"),
            msg("user", "u2"),
        ];
        let (system_count, units) = split_units(&messages);
        assert_eq!(system_count, 1);
        assert_eq!(units.len(), 4, "u1 | a+t | a+t | u2");
        assert_eq!(units[1].indexes, vec![2, 3]);
        assert_eq!(units[2].indexes, vec![4, 5]);
    }

    #[test]
    fn system_messages_survive_shrink() {
        let mut body = body_with(vec![
            msg("system", "sys"),
            msg("user", "u1"),
            msg("user", "u2"),
            msg("user", "u3"),
            msg("user", "u4"),
        ]);
        assert!(shrink_history(&mut body, Budget { keep_last: 2 }));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages.len(), 3, "system + last 2 units");
        assert_eq!(messages[1]["content"], "u3");
        assert_eq!(messages[2]["content"], "u4");
    }

    #[test]
    fn shrink_never_splits_a_tool_exchange() {
        let mut body = body_with(vec![
            msg("system", "sys"),
            msg("user", "u1"),
            assistant_tool_call("c1"),
            tool_result("c1"),
            msg("user", "u2"),
        ]);
        assert!(shrink_history(&mut body, Budget { keep_last: 2 }));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[2]["role"], "tool");
        assert_eq!(messages[3]["content"], "u2");
    }

    #[test]
    fn shrink_is_a_noop_when_already_small() {
        let mut body = body_with(vec![msg("system", "sys"), msg("user", "u1")]);
        let before = body.clone();
        assert!(!shrink_history(&mut body, Budget { keep_last: 8 }));
        assert_eq!(body, before);
    }

    #[test]
    fn shrink_tolerates_a_body_without_messages() {
        let mut body = json!({"model": "m"});
        assert!(!shrink_history(&mut body, Budget { keep_last: 2 }));
        assert!(body.get("messages").is_none());
    }

    #[test]
    fn compaction_inserts_one_summary_and_keeps_the_tail_verbatim() {
        let messages = vec![
            msg("system", "sys"),
            msg("user", "u1"),
            msg("assistant", "a1"),
            msg("user", "u2"),
            msg("assistant", "a2"),
            msg("user", "u3"),
        ];
        let out = compacted_messages(&messages, Budget { keep_last: 2 }, "summary text")
            .expect("must compact");
        assert_eq!(out[0]["role"], "system");
        assert_eq!(out[0]["content"], "sys");
        assert_eq!(out[1]["role"], "system");
        assert!(out[1]["content"].as_str().unwrap().contains("summary text"));
        assert!(
            out[1]["content"]
                .as_str()
                .unwrap()
                .contains("Auto-compacted")
        );
        assert_eq!(out.len(), 4, "2 system + 2 kept units (a2, u3)");
        assert_eq!(out[2]["content"], "a2");
        assert_eq!(out[3]["content"], "u3");
    }

    #[test]
    fn compaction_is_a_noop_at_or_below_keep_last() {
        let messages = vec![msg("system", "sys"), msg("user", "u1"), msg("user", "u2")];
        assert!(compacted_messages(&messages, Budget { keep_last: 2 }, "s").is_none());
        assert!(compacted_messages(&messages, Budget { keep_last: 5 }, "s").is_none());
    }

    #[test]
    fn summarize_input_carries_system_and_older_units_only() {
        let messages = vec![
            msg("system", "sys"),
            msg("user", "old1"),
            msg("assistant", "old2"),
            msg("user", "recent"),
        ];
        let out = messages_to_summarize(&messages, Budget { keep_last: 1 }).expect("must select");
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["content"], "sys");
        assert_eq!(out[1]["content"], "old1");
        assert_eq!(out[2]["content"], "old2");
    }

    #[test]
    fn estimate_scales_with_content() {
        let small = json!([{"role": "user", "content": "abcd"}]);
        let big = json!([{"role": "user", "content": "abcd".repeat(100)}]);
        assert!(estimate_prompt_tokens(&big) > estimate_prompt_tokens(&small));
        // 19 chars of JSON (keys included) / 4.
        assert_eq!(estimate_prompt_tokens(&small), 4);
    }
}

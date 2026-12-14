//! `llm::privacy` — admin kill-switches for browser-injected blocks.
//!
//! The browser prepends two ephemeral system messages when the user
//! has opted in:
//!
//! - `User's approximate location: …` ([`USER_LOCATION_MARKER`])
//! - `The user's local timezone is …` ([`USER_TIMEZONE_MARKER`])
//!
//! The proxy itself prepends more per-user blocks when the user has
//! set a non-default reply language on the `user_preferences` row
//! or a non-`auto` `language` field on the `shortcut` integration:
//!
//! - `The user's preferred reply language is …`
//!   ([`USER_REPLY_LANGUAGE_MARKER`])
//! - `The user's Shortcut story-writing language is …`
//!   ([`USER_SHORTCUT_LANGUAGE_MARKER`])
//!
//! An operator can turn each one off independently via
//! `LLM_ALLOW_USER_LOCATION=false` / `LLM_ALLOW_USER_TIMEZONE=false`
//! / `LLM_ALLOW_USER_REPLY_LANGUAGE=false` /
//! `LLM_ALLOW_USER_SHORTCUT_LANGUAGE=false`. The helpers below are
//! defence-in-depth filters that run AFTER the admin system prompt
//! has been injected, so the admin block always survives.
//!
//! Re-exported from the parent module as
//! `strip_user_location_if_disabled` / `strip_user_timezone_if_disabled`
//! for backward-compat with the pre-split callers.

use serde_json::Value;

use crate::llm::prompt::{
    PROJECT_MEMORY_MARKER, USER_LOCATION_MARKER, USER_MEMORIES_MARKER, USER_REPLY_LANGUAGE_MARKER,
    USER_SHORTCUT_LANGUAGE_MARKER, USER_SKILLS_MARKER, USER_TIMEZONE_MARKER,
};

/// Drop the ephemeral `User's approximate location:` system message
/// the browser prepends when the admin has switched the feature off.
///
/// The browser only injects the block when the user has granted
/// consent, but the admin may still want to forbid the upstream model
/// from ever seeing it (compliance, sensitive deployment, …). The flag
/// defaults to `true` so the UI is the primary gate; this helper is a
/// defence-in-depth filter that runs after
/// [`crate::llm::prompt::inject_default_system_prompt`] so the admin's
/// prompt block always survives.
///
/// Matching is strict on the marker prefix to avoid clobbering an
/// unrelated system message the user happened to type. A no-op when
/// the flag is `true` or the body carries no location block.
pub fn strip_user_location_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        // `content` may be a string OR a list of `{type, text}` parts
        // per the OpenAI multimodal schema. We only support the string
        // form (the browser always emits it); anything else is left
        // alone so a future multimodal prompt isn't accidentally
        // dropped by the kill-switch.
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_LOCATION_MARKER),
            None => true,
        }
    });
}

pub fn strip_user_timezone_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_TIMEZONE_MARKER),
            None => true,
        }
    });
}

pub fn strip_user_reply_language_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_REPLY_LANGUAGE_MARKER),
            None => true,
        }
    });
}

/// Drop the per-user long-term memory system message
/// (`USER_MEMORIES_MARKER`) when the kill-switch is forced
/// (`LLM_ALLOW_USER_MEMORY=false`). Plan 1791267136806 §1.5.
///
/// Four kill-switches (`USER_LOCATION`, `USER_TIMEZONE`,
/// `USER_REPLY_LANGUAGE`, `USER_MEMORIES`) are independent —
/// each matches on its own prefix and never on a different one.
/// The strhime test (`strip_user_memories_does_not_drop_other_marker_blocks`)
/// pins this so a kill-switch flip on one cannot accidentally
/// clobber the others.
pub fn strip_user_memories_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_MEMORIES_MARKER),
            None => true,
        }
    });
}

/// Drop the per-project learned-memory system block
/// (`PROJECT_MEMORY_MARKER`) when the kill-switch is forced
/// (`LLM_ALLOW_USER_MEMORY=false`). Consolidated plan §2.2 PM1.
///
/// Defence-in-depth, same posture as [`strip_user_memories_if_disabled`]:
/// the proxy only injects the block when the source is wired (which the
/// same kill-switch gates), so this strip catches a client-supplied or
/// stale `<project_memory …>` block rather than a freshly-injected one.
/// It matches on its own marker and never on the per-user memory marker
/// (the two kill-switches share `LLM_ALLOW_USER_MEMORY` but the blocks
/// stay independent).
pub fn strip_project_memory_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(PROJECT_MEMORY_MARKER),
            None => true,
        }
    });
}

pub fn strip_user_shortcut_language_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_SHORTCUT_LANGUAGE_MARKER),
            None => true,
        }
    });
}

/// Drop the per-user skills system message (`USER_SKILLS_MARKER`)
/// when the kill-switch is forced (`LLM_ALLOW_USER_SKILLS=false`).
/// Plan 1796053196518 phase 2. Independent from the other
/// kill-switches — each matches on its own prefix only.
pub fn strip_user_skills_if_disabled(forward_body: &mut Value, allow: bool) {
    if allow {
        return;
    }
    let Some(messages) = forward_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())
    else {
        return;
    };
    messages.retain(|m| {
        let Some(role) = m.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if role != "system" {
            return true;
        }
        match m.get("content").and_then(|v| v.as_str()) {
            Some(text) => !text.starts_with(USER_SKILLS_MARKER),
            None => true,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body_with_loc_marker() -> Value {
        json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                {
                    "role": "system",
                    "content": format!("{USER_LOCATION_MARKER} lat=48.85, lon=2.35 (±65 m, captured 2026-09-26T14:05Z).")
                },
                { "role": "user", "content": "what's the weather?" },
            ]
        })
    }

    #[test]
    fn strip_user_location_keeps_block_when_allowed() {
        let mut body = body_with_loc_marker();
        let snapshot = body.clone();
        strip_user_location_if_disabled(&mut body, true);
        assert_eq!(body, snapshot, "allow=true must be a pure no-op");
    }

    #[test]
    fn strip_user_location_drops_only_the_marker_block_when_disabled() {
        let mut body = body_with_loc_marker();
        strip_user_location_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2, "location block must be removed");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "admin prompt");
        assert_eq!(messages[1]["role"], "user");
    }

    #[test]
    fn strip_user_location_is_a_noop_without_marker_block() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin" },
                { "role": "user", "content": "hi" },
            ]
        });
        let snapshot = body.clone();
        strip_user_location_if_disabled(&mut body, false);
        assert_eq!(body, snapshot);
    }

    #[test]
    fn strip_user_location_does_not_touch_non_system_or_multimodal_messages() {
        let mut body = json!({
            "messages": [
                {
                    "role": "system",
                    "content": [
                        { "type": "text", "text": format!("{USER_LOCATION_MARKER} multimodal") }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": format!("{USER_LOCATION_MARKER} user-side") }
                    ]
                }
            ]
        });
        let snapshot = body.clone();
        strip_user_location_if_disabled(&mut body, false);
        assert_eq!(
            body, snapshot,
            "non-string content must never be stripped by the kill-switch"
        );
    }

    fn body_with_tz_marker() -> Value {
        json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                {
                    "role": "system",
                    "content": format!(
                        "{USER_TIMEZONE_MARKER} \"Europe/Paris\" (GMT+2, current local \
                         time on the user's device: 2026-09-28 21:34:18). Always answer \
                         time-related questions in this timezone..."
                    )
                },
                { "role": "user", "content": "what time is it in Tokyo?" },
            ]
        })
    }

    #[test]
    fn strip_user_timezone_keeps_block_when_allowed() {
        let mut body = body_with_tz_marker();
        let snapshot = body.clone();
        strip_user_timezone_if_disabled(&mut body, true);
        assert_eq!(body, snapshot, "allow=true must be a pure no-op");
    }

    #[test]
    fn strip_user_timezone_drops_only_the_marker_block_when_disabled() {
        let mut body = body_with_tz_marker();
        strip_user_timezone_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2, "timezone block must be removed");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "admin prompt");
        assert_eq!(messages[1]["role"], "user");
    }

    #[test]
    fn strip_user_timezone_is_a_noop_without_marker_block() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin" },
                { "role": "user", "content": "hi" },
            ]
        });
        let snapshot = body.clone();
        strip_user_timezone_if_disabled(&mut body, false);
        assert_eq!(body, snapshot);
    }

    #[test]
    fn strip_user_timezone_does_not_touch_non_system_or_multimodal_messages() {
        let mut body = json!({
            "messages": [
                {
                    "role": "system",
                    "content": [
                        { "type": "text", "text": format!("{USER_TIMEZONE_MARKER} multimodal") }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": format!("{USER_TIMEZONE_MARKER} user-side") }
                    ]
                }
            ]
        });
        let snapshot = body.clone();
        strip_user_timezone_if_disabled(&mut body, false);
        assert_eq!(
            body, snapshot,
            "non-string content must never be stripped by the timezone kill-switch"
        );
    }

    #[test]
    fn strip_user_timezone_does_not_drop_location_marker_block() {
        // The two strip helpers are independent: a kill-switch on
        // timezone must NEVER delete the location block (different
        // marker prefix), and vice versa. This guards against a
        // future refactor that accidentally shares a prefix-match
        // constant between the two helpers.
        let mut body = json!({
            "messages": [
                { "role": "system", "content": format!("{USER_LOCATION_MARKER} lat=48.85, lon=2.35") },
                { "role": "system", "content": format!("{USER_TIMEZONE_MARKER} \"Europe/Paris\"") },
            ]
        });
        strip_user_timezone_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(
            messages.len(),
            1,
            "timezone strip must NOT touch the location marker block"
        );
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .starts_with(USER_LOCATION_MARKER)
        );
    }

    fn body_with_reply_language_marker() -> Value {
        json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                {
                    "role": "system",
                    "content": format!(
                        "{USER_REPLY_LANGUAGE_MARKER} fr. Always reply in this \
                         language unless the user explicitly asks for another \
                         language in the same turn."
                    )
                },
                { "role": "user", "content": "bonjour" },
            ]
        })
    }

    #[test]
    fn strip_user_reply_language_keeps_block_when_allowed() {
        let mut body = body_with_reply_language_marker();
        let snapshot = body.clone();
        strip_user_reply_language_if_disabled(&mut body, true);
        assert_eq!(body, snapshot, "allow=true must be a pure no-op");
    }

    #[test]
    fn strip_user_reply_language_drops_only_the_marker_block_when_disabled() {
        let mut body = body_with_reply_language_marker();
        strip_user_reply_language_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2, "reply-language block must be removed");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "admin prompt");
        assert_eq!(messages[1]["role"], "user");
    }

    #[test]
    fn strip_user_reply_language_is_a_noop_without_marker_block() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin" },
                { "role": "user", "content": "hi" },
            ]
        });
        let snapshot = body.clone();
        strip_user_reply_language_if_disabled(&mut body, false);
        assert_eq!(body, snapshot);
    }

    #[test]
    fn strip_user_reply_language_does_not_touch_non_system_or_multimodal_messages() {
        let mut body = json!({
            "messages": [
                {
                    "role": "system",
                    "content": [
                        { "type": "text", "text": format!("{USER_REPLY_LANGUAGE_MARKER} multimodal") }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": format!("{USER_REPLY_LANGUAGE_MARKER} user-side") }
                    ]
                }
            ]
        });
        let snapshot = body.clone();
        strip_user_reply_language_if_disabled(&mut body, false);
        assert_eq!(
            body, snapshot,
            "non-string content must never be stripped by the reply-language kill-switch"
        );
    }

    #[test]
    fn strip_user_reply_language_does_not_drop_other_marker_blocks() {
        // The three strip helpers are independent: a kill-switch on
        // the reply language must NEVER delete the location or
        // timezone blocks (different marker prefixes), and vice
        // versa. This guards against a future refactor that
        // accidentally shares a prefix-match constant between the
        // three helpers.
        let mut body = json!({
            "messages": [
                { "role": "system", "content": format!("{USER_LOCATION_MARKER} lat=48.85, lon=2.35") },
                { "role": "system", "content": format!("{USER_TIMEZONE_MARKER} \"Europe/Paris\"") },
                { "role": "system", "content": format!("{USER_REPLY_LANGUAGE_MARKER} fr") },
            ]
        });
        strip_user_reply_language_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(
            messages.len(),
            2,
            "reply-language strip must NOT touch the location or timezone marker blocks"
        );
        let contents: Vec<&str> = messages
            .iter()
            .map(|m| m["content"].as_str().expect("content is string"))
            .collect();
        assert!(contents.iter().any(|c| c.starts_with(USER_LOCATION_MARKER)));
        assert!(contents.iter().any(|c| c.starts_with(USER_TIMEZONE_MARKER)));
        assert!(
            !contents
                .iter()
                .any(|c| c.starts_with(USER_REPLY_LANGUAGE_MARKER))
        );
    }

    fn body_with_shortcut_language_marker() -> Value {
        json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                {
                    "role": "system",
                    "content": format!(
                        "{USER_SHORTCUT_LANGUAGE_MARKER} English (`en`). When you call \
                         `shortcut_create_story`, write the story `name` and `description` \
                         in this language."
                    )
                },
                { "role": "user", "content": "crée une story pour le login" },
            ]
        })
    }

    #[test]
    fn strip_user_shortcut_language_keeps_block_when_allowed() {
        let mut body = body_with_shortcut_language_marker();
        let snapshot = body.clone();
        strip_user_shortcut_language_if_disabled(&mut body, true);
        assert_eq!(body, snapshot, "allow=true must be a pure no-op");
    }

    #[test]
    fn strip_user_shortcut_language_drops_only_the_marker_block_when_disabled() {
        let mut body = body_with_shortcut_language_marker();
        strip_user_shortcut_language_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2, "story-language block must be removed");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "admin prompt");
        assert_eq!(messages[1]["role"], "user");
    }

    #[test]
    fn strip_user_shortcut_language_is_a_noop_without_marker_block() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin" },
                { "role": "user", "content": "hi" },
            ]
        });
        let snapshot = body.clone();
        strip_user_shortcut_language_if_disabled(&mut body, false);
        assert_eq!(body, snapshot);
    }

    #[test]
    fn strip_user_shortcut_language_does_not_touch_non_system_or_multimodal_messages() {
        let mut body = json!({
            "messages": [
                {
                    "role": "system",
                    "content": [
                        { "type": "text", "text": format!("{USER_SHORTCUT_LANGUAGE_MARKER} multimodal") }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": format!("{USER_SHORTCUT_LANGUAGE_MARKER} user-side") }
                    ]
                }
            ]
        });
        let snapshot = body.clone();
        strip_user_shortcut_language_if_disabled(&mut body, false);
        assert_eq!(
            body, snapshot,
            "non-string content must never be stripped by the story-language kill-switch"
        );
    }

    #[test]
    fn strip_user_shortcut_language_does_not_drop_other_marker_blocks() {
        // The kill-switches are independent: a kill-switch on the
        // story language must NEVER delete the reply-language,
        // memories, location or timezone blocks (different prefixes).
        let mut body = json!({
            "messages": [
                { "role": "system", "content": format!("{USER_REPLY_LANGUAGE_MARKER} fr") },
                { "role": "system", "content": USER_MEMORIES_MARKER.to_string() },
                { "role": "system", "content": format!("{USER_SHORTCUT_LANGUAGE_MARKER} English (`en`)") },
            ]
        });
        strip_user_shortcut_language_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(
            messages.len(),
            2,
            "only the story-language block is removed"
        );
        let contents: Vec<&str> = messages
            .iter()
            .map(|m| m["content"].as_str().expect("content is string"))
            .collect();
        assert!(
            contents
                .iter()
                .any(|c| c.starts_with(USER_REPLY_LANGUAGE_MARKER))
        );
        assert!(contents.iter().any(|c| c.starts_with(USER_MEMORIES_MARKER)));
        assert!(
            !contents
                .iter()
                .any(|c| c.starts_with(USER_SHORTCUT_LANGUAGE_MARKER))
        );
    }

    #[test]
    fn strip_user_skills_if_disabled_removes_only_skills_block() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                { "role": "system", "content": format!("{USER_SKILLS_MARKER} (name — description)" ) },
                { "role": "system", "content": USER_MEMORIES_MARKER.to_string() },
                { "role": "user", "content": format!("{USER_SKILLS_MARKER} user-side") },
            ]
        });
        strip_user_skills_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 3, "only the system skills block is removed");
        let system_contents: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(system_contents.contains(&"admin prompt"));
        assert!(
            system_contents
                .iter()
                .any(|c| c.starts_with(USER_MEMORIES_MARKER))
        );
        assert!(
            !system_contents
                .iter()
                .any(|c| c.starts_with(USER_SKILLS_MARKER))
        );
        assert!(messages.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.starts_with(USER_SKILLS_MARKER))
        }));

        let mut body2 = body.clone();
        strip_user_skills_if_disabled(&mut body2, true);
        assert_eq!(body2, body, "allow=true must be a pure no-op");
    }

    #[test]
    fn strip_project_memory_if_disabled_removes_only_project_block() {
        // The per-project memory block shares the
        // `LLM_ALLOW_USER_MEMORY` kill-switch but is a distinct marker:
        // stripping it must never touch the per-user memories block.
        let project_block = format!(
            "{PROJECT_MEMORY_MARKER} source=\"acme/widget\">\n- [fact] x\n</project_memory>"
        );
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "admin prompt" },
                { "role": "system", "content": project_block },
                { "role": "system", "content": USER_MEMORIES_MARKER.to_string() },
                { "role": "user", "content": project_block.clone() },
            ]
        });
        strip_project_memory_if_disabled(&mut body, false);
        let messages = body["messages"].as_array().expect("messages array");
        // Only the SYSTEM project block is removed; the user-role one
        // and the per-user memories block survive.
        assert_eq!(messages.len(), 3);
        let system_contents: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(system_contents.contains(&"admin prompt"));
        assert!(
            system_contents
                .iter()
                .any(|c| c.starts_with(USER_MEMORIES_MARKER))
        );
        assert!(
            !system_contents
                .iter()
                .any(|c| c.starts_with(PROJECT_MEMORY_MARKER))
        );
        assert!(messages.iter().any(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.starts_with(PROJECT_MEMORY_MARKER))
        }));

        let mut body2 = body.clone();
        strip_project_memory_if_disabled(&mut body2, true);
        assert_eq!(body2, body, "allow=true must be a pure no-op");
    }
}

//! `llm::permission` — chat-session permission store + decision parser.
//!
//! Bridges between the LLM tool loop's `Agent::requires_confirmation`
//! outcome and the chat UI's inline approval card. The flow is:
//!
//! 1. When a tool call needs user confirmation, the tool loop pushes a
//!    [`PendingApproval`] entry into [`PermissionStore`] keyed on the
//!    tool call id, and emits an enriched `tool_result` SSE frame with
//!    `needs_approval = true` so the client can render the approval
//!    card.
//! 2. The user clicks one of the buttons
//!    (Autoriser / Toujours pour cette session / Toujours autoriser /
//!    Refuser) or the « Retry » button on a completed tool card;
//!    `chat.js` sends a synthetic user message whose first token is a
//!    sentinel (`[APPROVE:tool_call_id]`, `[APPROVE_ALWAYS:tool_name]`,
//!    `[APPROVE_PERMANENT:tool_name]`, `[DENY:tool_call_id]`,
//!    `[DENY:tool_call_id|reason]` when the user picked a refusal
//!    reason in the deny popover, or `[RETRY:tool_call_id]`).
//! 3. [`parse_decision_prefix`] recognises the sentinel on the next
//!    chat-completion request, BEFORE the upstream round begins. The
//!    chat route handler drives the appropriate path (re-invoke the
//!    tool with `requires_confirmation` bypassed on APPROVE, re-dispatch
//!    a completed call on RETRY — gated tools park on the approval card
//!    again — persist a session-wide override, or emit a synthetic
//!    `tool_result` denial) and then lets the regular tool loop continue
//!    so the LLM can summarise the action.
//!
//! In-memory only — the store vanishes on server restart, matching the
//! LLM-mediated path's own lack of state. Session mint clears the
//! store for that session so a fresh chat never inherits a previous
//! user's overrides.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use uuid::Uuid;

use crate::config::LlmConfig;

/// Hard ceiling on how long an approval entry survives in the store
/// before being silently dropped. The UI stops waiting after a few
/// seconds in practice; the TTL is a safety net for a user who abandoned
/// the chat mid-approval and came back later. Older entries are
/// evicted lazily on every store access.
const PENDING_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub created_at: Instant,
}

#[derive(Debug, Default)]
pub(crate) struct SessionPermissionState {
    pub pending: HashMap<String, PendingApproval>,
    pub session_overrides: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecisionPrefix {
    Approve {
        tool_call_id: String,
    },
    ApproveAlways {
        tool_name: String,
    },
    /// Approve every future call of the named tool, persistently
    /// (per-user `tool_permissions` row). Only
    /// honoured when the tool exists in the registry, the operator
    /// kill-switch is on, and the agent has not opted out via
    /// `Agent::allow_permanent_override`; otherwise degrades to
    /// `ApproveAlways` (session-only).
    ApprovePermanent {
        tool_name: String,
    },
    /// Cancel a pending tool call; the LLM sees a denial tool_result.
    /// `reason` carries the optional free-text explanation the user
    /// picked in the deny popover, so the LLM can learn why the
    /// operation was refused.
    Deny {
        tool_call_id: String,
        reason: Option<String>,
    },
    /// Re-run a tool call that already completed. The tool loop
    /// re-dispatches the call with the same arguments; the result
    /// replaces the original tool_result in the conversation. The
    /// retry does NOT bypass `requires_confirmation` — a gated tool
    /// parks on the approval card again.
    Retry {
        tool_call_id: String,
    },
}

/// Recognise one of the decision prefixes at the start of a user
/// message. The sentinel must appear at the start of the message
/// (allowing optional leading whitespace) and the rest of the message
/// is returned so the caller can splice it back as natural-language
/// carry-over. `None` means "not a decision — send to the LLM".
///
/// Format:
/// - `[APPROVE:<tool_call_id>]`
/// - `[APPROVE_ALWAYS:<tool_name>]`
/// - `[APPROVE_PERMANENT:<tool_name>]`,
///   persistent per-user grant ("Toujours autoriser")
/// - `[DENY:<tool_call_id>]`
/// - `[DENY:<tool_call_id>|<reason>]` — optional refusal reason; the
///   reason is everything between the first `|` and the closing `]`
///   (so `]` itself can never appear inside it), stripped of control
///   characters, trimmed, and truncated to 500 chars.
/// - `[RETRY:<tool_call_id>]` — re-dispatch a completed tool call with
///   its original arguments (plan P2-1 X8).
///
/// `tool_call_id` is a server-issued UUID-shaped id (short ASCII
/// alphabet). `tool_name` is a snake_case agent name. Anything that
/// doesn't match the regex returns `None` — including mid-message
/// occurrences (e.g. a user typing "[APPROVE:abc]" inside a sentence)
/// — so an honest sentence never gets eaten by accident.
pub(crate) fn parse_decision_prefix(text: &str) -> Option<(DecisionPrefix, &str)> {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("[APPROVE:") {
        let close = rest.find(']')?;
        let id = &rest[..close];
        if !is_safe_id(id) {
            return None;
        }
        let remainder = &rest[close + 1..];
        return Some((
            DecisionPrefix::Approve {
                tool_call_id: id.to_string(),
            },
            remainder,
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("[APPROVE_ALWAYS:") {
        let close = rest.find(']')?;
        let name = &rest[..close];
        if !is_safe_tool_name(name) {
            return None;
        }
        let remainder = &rest[close + 1..];
        return Some((
            DecisionPrefix::ApproveAlways {
                tool_name: name.to_string(),
            },
            remainder,
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("[APPROVE_PERMANENT:") {
        let close = rest.find(']')?;
        let name = &rest[..close];
        if !is_safe_tool_name(name) {
            return None;
        }
        let remainder = &rest[close + 1..];
        return Some((
            DecisionPrefix::ApprovePermanent {
                tool_name: name.to_string(),
            },
            remainder,
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("[DENY:") {
        let close = rest.find(']')?;
        let inner = &rest[..close];
        let (id, reason_raw) = match inner.find('|') {
            Some(pipe) => (&inner[..pipe], Some(&inner[pipe + 1..])),
            None => (inner, None),
        };
        if !is_safe_id(id) {
            return None;
        }
        let reason = reason_raw.and_then(sanitize_reason);
        let remainder = &rest[close + 1..];
        return Some((
            DecisionPrefix::Deny {
                tool_call_id: id.to_string(),
                reason,
            },
            remainder,
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("[RETRY:") {
        let close = rest.find(']')?;
        let id = &rest[..close];
        if !is_safe_id(id) {
            return None;
        }
        let remainder = &rest[close + 1..];
        return Some((
            DecisionPrefix::Retry {
                tool_call_id: id.to_string(),
            },
            remainder,
        ));
    }
    None
}

/// Max length of a deny reason, in chars. The chat UI's free-text
/// input is capped at the same value so client and server agree.
const MAX_DENY_REASON_LEN: usize = 500;

fn sanitize_reason(raw: &str) -> Option<String> {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    let reason: String = trimmed.chars().take(MAX_DENY_REASON_LEN).collect();
    Some(reason)
}

fn deny_message(reason: &Option<String>) -> String {
    match reason {
        Some(r) => format!("Utilisateur a refusé l'opération. Raison : {r}"),
        None => "Utilisateur a refusé l'opération.".to_string(),
    }
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_safe_tool_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Build the human-readable prompt the chat UI renders in the
/// approval card. Falls back to a generic "Autoriser cet outil ?"
/// for any agent that isn't in the known list — keeps the wire
/// shape consistent without leaking internal agent logic.
pub(crate) fn approval_prompt(tool_name: &str, args: &serde_json::Value) -> ApprovalPrompt {
    match tool_name {
        "caldav_create_event" => {
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("(sans titre)");
            let start = args.get("start").and_then(|v| v.as_str()).unwrap_or("");
            let body = if start.is_empty() {
                format!("L'assistant veut créer « {summary} » dans votre calendrier.")
            } else {
                format!("L'assistant veut créer « {summary} » le {start} dans votre calendrier.")
            };
            ApprovalPrompt {
                title: "Créer un événement dans votre calendrier ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "caldav_list_events" => {
            let start = args.get("start").and_then(|v| v.as_str()).unwrap_or("");
            let end = args.get("end").and_then(|v| v.as_str()).unwrap_or("");
            let body = if start.is_empty() || end.is_empty() {
                "L'assistant veut lister les événements de votre calendrier.".to_string()
            } else {
                format!(
                    "L'assistant veut lister les événements de votre calendrier entre le {start} et le {end}."
                )
            };
            ApprovalPrompt {
                title: "Lire votre calendrier CalDAV ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "caldav_get_event" => {
            let uid = args.get("uid").and_then(|v| v.as_str()).unwrap_or("");
            let body = if uid.is_empty() {
                "L'assistant veut lire un événement spécifique de votre calendrier.".to_string()
            } else {
                format!("L'assistant veut lire l'événement « {uid} » de votre calendrier.")
            };
            ApprovalPrompt {
                title: "Lire un événement CalDAV ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "web_fetch" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            ApprovalPrompt {
                title: "Visiter un site externe ?".to_string(),
                body: if url.is_empty() {
                    "L'assistant veut consulter une URL externe.".to_string()
                } else {
                    format!("L'assistant veut consulter {url}.")
                },
                danger: Danger::Low,
            }
        }
        "email_list_inbox" => {
            let body = "The assistant wants to read your uploaded document. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Lire votre document ?".to_string(),
                body,
                danger: Danger::High,
            }
        }
        "email_get_message" => {
            let body = "The assistant wants to read your uploaded document. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Lire votre document ?".to_string(),
                body,
                danger: Danger::High,
            }
        }
        "email_search" => {
            let body = "The assistant wants to search your uploaded documents. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Rechercher vos documents ?".to_string(),
                body,
                danger: Danger::High,
            }
        }
        "email_send" => {
            let body = "The assistant wants to send a message on your behalf. Please confirm before it is sent.".to_string();
            ApprovalPrompt {
                title: "Envoyer un message ?".to_string(),
                body,
                danger: Danger::High,
            }
        }
        "x_timeline" => {
            let body = "The assistant wants to read your X (Twitter) account. Please confirm before it is accessed.".to_string();
            ApprovalPrompt {
                title: "Lire votre compte X ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "read_document" => {
            let body = "The assistant wants to read your uploaded document. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Lire le document ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "get_weather" => {
            let body = "The assistant wants to fetch the weather for your location. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Afficher la météo ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "calculate" => {
            let body = "The assistant wants to calculate a value for you. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Calculer ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "wikipedia" => {
            let body = "The assistant wants to read your Wikipedia page. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Afficher la page Wikipedia ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "unit_convert" => {
            let body = "The assistant wants to convert a value for you. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Convertir ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "datetime" => {
            let body = "The assistant wants to convert a date for you. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Convertir la date ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "dictionary" => {
            let body = "The assistant wants to read your dictionary entry. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Lire le dictionnaire ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "stock" => {
            let body = "The assistant wants to fetch your stock price. Please confirm before it is displayed.".to_string();
            ApprovalPrompt {
                title: "Afficher le cours du stock ?".to_string(),
                body,
                danger: Danger::Low,
            }
        }
        "memory_store" => {
            let body =
                "The assistant wants to store a durable fact. Please confirm before it is saved."
                    .to_string();
            ApprovalPrompt {
                title: "Stocker un souvenir ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "memory_recall" => {
            let body =
                "The assistant wants to recall memories. Please confirm before they are displayed."
                    .to_string();
            ApprovalPrompt {
                title: "Rappeler des souvenirs ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        "memory_list" => {
            let body = "The assistant wants to list stored facts. Please confirm before they are displayed.".to_string();
            ApprovalPrompt {
                title: "Lister les souvenirs ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        // `project_memory_forget` is the
        // only destructive project-memory tool, so it is the only one
        // that reaches this approval card (store / recall are `Allow`).
        "project_memory_forget" => {
            let body =
                "The assistant wants to permanently remove a note it learned about this project. \
                 Please confirm before it is deleted."
                    .to_string();
            ApprovalPrompt {
                title: "Oublier une note projet ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        name if name.starts_with("github_") => {
            let body = format!(
                "The assistant wants to read your GitHub account via `{name}` using your \
                 personal access token. Please confirm before it is accessed."
            );
            ApprovalPrompt {
                title: "Lire votre compte GitHub ?".to_string(),
                body,
                danger: Danger::Medium,
            }
        }
        // `save_skill` renders the full
        // body (capped) so the user reviews exactly what will be
        // persisted — the guard against injected content steering
        // the model into storing a malicious skill.
        "save_skill" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("(sans nom)");
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
            const CAP: usize = 4_000;
            let body_view = if body.len() > CAP {
                format!("{}…", &body[..CAP])
            } else {
                body.to_string()
            };
            let overwrite = args
                .get("overwrite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let action = if overwrite {
                format!("remplacer le skill « {name} »")
            } else {
                format!("créer le skill « {name} »")
            };
            ApprovalPrompt {
                title: "Enregistrer un skill ?".to_string(),
                body: format!(
                    "L'assistant veut {action}.\nDescription : {description}\n\nCorps (markdown) :\n{body_view}"
                ),
                danger: Danger::Medium,
            }
        }
        _ => ApprovalPrompt {
            title: "Autoriser cet outil ?".to_string(),
            body: format!("L'assistant veut appeler l'outil « {tool_name} »."),
            danger: Danger::Low,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // High reserved for a future high-risk agent.
pub(crate) enum Danger {
    Low,
    Medium,
    High,
}

impl Danger {
    pub fn as_str(self) -> &'static str {
        match self {
            Danger::Low => "low",
            Danger::Medium => "medium",
            Danger::High => "high",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ApprovalPrompt {
    pub title: String,
    pub body: String,
    pub danger: Danger,
}

/// `Arc<Mutex<HashMap<SessionId, …>>>` shared across all axum tasks.
/// Mutex (sync) is enough — every operation is a handful of
/// HashMap/HashSet insertions, microseconds; an async lock would just
/// add scheduling jitter.
#[derive(Clone, Default)]
pub struct PermissionStore {
    inner: Arc<Mutex<HashMap<Uuid, SessionPermissionState>>>,
}

impl std::fmt::Debug for PermissionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.inner.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("PermissionStore")
            .field("sessions", &n)
            .finish()
    }
}

impl PermissionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pending(
        &self,
        session_id: Uuid,
        tool_call_id: String,
        tool_name: String,
        args: serde_json::Value,
    ) {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        let state = guard.entry(session_id).or_default();
        evict_expired(state, Instant::now());
        state.pending.insert(
            tool_call_id,
            PendingApproval {
                tool_name,
                args,
                created_at: Instant::now(),
            },
        );
    }

    pub fn take_pending(&self, session_id: Uuid, tool_call_id: &str) -> Option<PendingApproval> {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        let state = guard.entry(session_id).or_default();
        evict_expired(state, Instant::now());
        state.pending.remove(tool_call_id)
    }

    pub fn add_override(&self, session_id: Uuid, tool_name: String) {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        let state = guard.entry(session_id).or_default();
        evict_expired(state, Instant::now());
        state.session_overrides.insert(tool_name);
    }

    pub fn has_override(&self, session_id: Uuid, tool_name: &str) -> bool {
        let guard = self.inner.lock().expect("permission store poisoned");
        guard
            .get(&session_id)
            .map(|s| s.session_overrides.contains(tool_name))
            .unwrap_or(false)
    }

    /// Drop every pending approval + session override for a session.
    /// Called by the chat-session delete cascade so a deleted
    /// session leaves no entry behind in the in-memory store.
    pub fn clear_session(&self, session_id: Uuid) {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        guard.remove(&session_id);
    }
}

fn evict_expired(state: &mut SessionPermissionState, now: Instant) {
    state
        .pending
        .retain(|_, p| now.duration_since(p.created_at) < PENDING_TTL);
}

/// Build the JSON payload describing an approval request, matching
/// the shape the chat UI expects in the `prompt` field of the
/// `tool_result` SSE event. `permanent_allowed`
/// tells the card whether the "Toujours autoriser" button should be
/// shown — pinned always-ask tools (`email_send`, destructive MCP
/// tools) pass `false` via `Agent::allow_permanent_override`.
/// `dropped` (N5 / P0-1) is the optional `[{id, name}]` list of sibling
/// tool_calls the round dropped when it parked on this gated call; the
/// card renders a warning from it so the user knows they did not run.
pub(crate) fn approval_prompt_json(
    p: &ApprovalPrompt,
    permanent_allowed: bool,
    dropped: Option<&serde_json::Value>,
) -> serde_json::Value {
    json!({
        "title": p.title,
        "body": p.body,
        "danger": p.danger.as_str(),
        "permanent_allowed": permanent_allowed,
        "dropped": dropped.cloned().unwrap_or_default(),
    })
}

/// Strict upstreams (Mistral) require the LAST message of a chat
/// request to be `user` or `tool` — an `assistant` tail is rejected
/// with 400 code 3230 "Expected last role User or Tool … but got
/// assistant". After the decision sentinel is stripped, the tail can
/// be an `assistant` (e.g. a forked session whose history ends on the
/// fork-point assistant, or a curl body with messages after the
/// sentinel). Append a minimal user nudge so round 0 is servable.
/// The user-visible content to persist for a request whose last user
/// message is `raw` (the chat history must never
/// carry server-synthesized text). A decision sentinel (`[APPROVE:…]`
/// / `[DENY:…]`) persists only its natural-language carry-over — the
/// user's actual words — and `None` when the sentinel is pure: an
/// approval decision is not a chat utterance, and the resumed turn
/// persists its own assistant message. Any other text persists
/// verbatim.
pub(crate) fn persistable_user_message(raw: &str) -> Option<String> {
    match parse_decision_prefix(raw) {
        Some((_decision, remainder)) => {
            let carry = remainder.trim();
            if carry.is_empty() {
                None
            } else {
                Some(carry.to_string())
            }
        }
        None => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
    }
}

fn ensure_servable_tail(new_messages: &mut Vec<serde_json::Value>) {
    let servable = new_messages
        .last()
        .and_then(|m| m.get("role").and_then(|r| r.as_str()))
        .is_some_and(|role| role == "user" || role == "tool");
    if !servable {
        new_messages.push(json!({
            "role": "user",
            "content": "Please continue.",
        }));
    }
}

/// Lightweight sync mirror of the decision-sentinel shaping done by
/// [`run_permission_intercept`]: parses the prefix, strips the
/// sentinel from the body, and splices a placeholder tool result.
/// Test-only — the production path is the async intercept, which
/// invokes the agent on APPROVE and splices through
/// [`splice_tool_result`] instead of appending placeholders.
#[cfg(test)]
pub(crate) fn shape_permission_body(
    body: &serde_json::Value,
    pending_lookup: impl Fn(&str) -> Option<PendingApproval>,
) -> Option<serde_json::Value> {
    let messages = body.get("messages")?.as_array()?;
    let last_user_idx = messages
        .iter()
        .rposition(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))?;
    let last_user = &messages[last_user_idx];
    let text = last_user.get("content").and_then(|v| v.as_str())?;
    let (decision, remainder) = parse_decision_prefix(text)?;

    let mut new_body = body.clone();
    let new_messages = new_body
        .as_object_mut()
        .and_then(|o| o.get_mut("messages"))
        .and_then(|m| m.as_array_mut())?;

    // Preserve any natural-language carry-over so the LLM still
    // sees the user's intent (e.g. "[APPROVE:abc] merci" → "merci").
    let trimmed_remainder = remainder.trim_start();
    if trimmed_remainder.is_empty() {
        new_messages.remove(last_user_idx);
    } else {
        new_messages[last_user_idx] = json!({
            "role": "user",
            "content": trimmed_remainder,
        });
    }

    match decision {
        DecisionPrefix::Approve { tool_call_id } => {
            if let Some(pending) = pending_lookup(&tool_call_id) {
                let args_str = serde_json::to_string(&pending.args).unwrap_or_else(|_| "{}".into());
                new_messages.push(json!({
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": tool_call_id,
                        "type": "function",
                        "function": {
                            "name": pending.tool_name,
                            "arguments": args_str,
                        }
                    }],
                }));
                // Tool result placeholder; the async caller
                // replaces it with the real result before
                // pushing the body to run_tool_loop.
                new_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": "",
                }));
            } else {
                new_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": "[error] approval expired or unknown; please ask the user again",
                }));
            }
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
        DecisionPrefix::ApproveAlways { tool_name: _ } => {
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
        DecisionPrefix::ApprovePermanent { tool_name: _ } => {
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
        DecisionPrefix::Deny {
            tool_call_id,
            reason,
        } => {
            new_messages.push(json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": deny_message(&reason),
            }));
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
        DecisionPrefix::Retry { tool_call_id } => {
            // Test-only mirror: the production path re-dispatches the
            // call and splices the real result; here a placeholder row
            // keeps the body shape (assistant tool_calls entry + tool
            // result) contract-checked.
            new_messages.push(json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": "",
            }));
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
    }
}

/// Splice a tool result for `tool_call_id` into the outgoing message
/// list. The browser's persisted history already carries the
/// original `assistant` tool_call entry and the `tool` wait message
/// emitted at pause time, so when they are present we only REPLACE
/// the wait message's content — appending a second `tool` row with
/// the same `tool_call_id` would produce a duplicate id that strict
/// upstreams reject. When the assistant entry is absent (a direct
/// API caller that sent a bare sentinel), the synthetic assistant
/// tool_call is appended first so the tool message is never orphaned
/// (and then dropped by `sanitize_messages`).
fn splice_tool_result(
    messages: &mut Vec<serde_json::Value>,
    tool_call_id: &str,
    assistant_entry: Option<serde_json::Value>,
    content: serde_json::Value,
) {
    let has_assistant = messages.iter().any(|m| {
        m.get("role").and_then(|r| r.as_str()) == Some("assistant")
            && m.get("tool_calls")
                .and_then(|t| t.as_array())
                .is_some_and(|a| {
                    a.iter()
                        .any(|tc| tc.get("id").and_then(|i| i.as_str()) == Some(tool_call_id))
                })
    });
    if !has_assistant && let Some(entry) = assistant_entry {
        messages.push(entry);
    }
    if let Some(t) = messages.iter_mut().find(|m| {
        m.get("role").and_then(|r| r.as_str()) == Some("tool")
            && m.get("tool_call_id").and_then(|i| i.as_str()) == Some(tool_call_id)
    }) {
        t["content"] = content;
    } else {
        messages.push(json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "content": content,
        }));
    }
}

/// Rewrite the pause-time refusal of `tool_name` in the history into
/// an explicit "approved — call it again now" instruction. Keyed on
/// the exact prefix `refusal_message_for_llm` writes so only refusal
/// rows are touched; other `tool` results are left verbatim.
/// Returns the `(tool_call_id, new_content)` pairs that were rewritten
/// so the caller can persist them (the store rebuild would otherwise
/// restore the stale refusal from the DB).
fn rewrite_refusal_after_approval(
    new_messages: &mut [serde_json::Value],
    tool_name: &str,
) -> Vec<(String, String)> {
    let prefix = format!("Tool \"{tool_name}\" did not run:");
    let mut rewritten = Vec::new();
    for msg in new_messages.iter_mut() {
        let Some(obj) = msg.as_object_mut() else {
            continue;
        };
        if obj.get("role").and_then(|r| r.as_str()) != Some("tool") {
            continue;
        }
        let Some(content) = obj.get("content").and_then(|c| c.as_str()) else {
            continue;
        };
        if !content.starts_with(&prefix) {
            continue;
        }
        let new_content = format!(
            "Tool \"{tool_name}\" did not run earlier because it was not approved. \
             The user has NOW approved it for this session — call it again now \
             with the same arguments and continue the original task."
        );
        obj.insert("content".into(), json!(new_content.clone()));
        let tool_call_id = obj
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        rewritten.push((tool_call_id, new_content));
    }
    rewritten
}

/// Find the `tool_calls` entry with the given id in a request body's
/// message list and return its tool name + raw arguments string. The
/// browser history forwards the assistant `tool_calls` entries, so
/// this is the authoritative source for the `[RETRY:…]` re-dispatch.
fn find_tool_call_entry(
    messages: &[serde_json::Value],
    tool_call_id: &str,
) -> Option<(String, String)> {
    for msg in messages {
        if msg.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            continue;
        }
        let Some(calls) = msg.get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };
        for tc in calls {
            if tc.get("id").and_then(|i| i.as_str()) == Some(tool_call_id) {
                let func = tc.get("function");
                let name = func
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_string();
                let args = func
                    .and_then(|f| f.get("arguments"))
                    .and_then(|a| a.as_str())
                    .unwrap_or("{}")
                    .to_string();
                return Some((name, args));
            }
        }
    }
    None
}

/// Best-effort persistence of a tool event from the permission
/// intercept. The intercept runs BEFORE the proxy's store rebuild
/// (`rebuild_conversation_in_body`), which replaces the conversation
/// tail with the DB version. Without a persisted row, the rebuild
/// would restore the stale pause-time refusal over the intercept's
/// spliced result — the LLM would see "did not run" and wait instead
/// of continuing. Same append-supersedes pattern as the Deny arm:
/// `replay_rows` keys a HashMap on `tool_call_id`, so the highest
/// ordinal wins. Failures are logged, never fail the turn.
async fn persist_intercept_tool_event(
    tool_perms: Option<&nagent_db::Db>,
    user_id: Uuid,
    session_id: Option<Uuid>,
    ev: nagent_db::chat_tool_events::NewToolEvent,
) {
    let (Some(db), Some(sid)) = (tool_perms, session_id) else {
        return;
    };
    let tool_call_id = ev.tool_call_id.clone();
    if let Err(e) = db
        .for_user(user_id)
        .chat_tool_events()
        .append(sid, ev)
        .await
    {
        tracing::warn!(
            error = %e,
            tool_call_id,
            "failed to persist intercept tool event"
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_permission_intercept(
    body: &serde_json::Value,
    agents: Option<&nagent_agents::AgentRegistry>,
    session_id: Option<uuid::Uuid>,
    user_id: uuid::Uuid,
    resolver: Option<std::sync::Arc<dyn nagent_agents::SecretSource>>,
    permission_store: PermissionStore,
    // per-user permanent tool grants. `None` on
    // the `auth.enabled = false` trust boundary; `permanent_enabled`
    // is the operator kill-switch (`LLM_ALLOW_PERMANENT_TOOL_
    // PERMISSIONS`). Both must be present to persist a grant.
    tool_perms: Option<nagent_db::Db>,
    permanent_enabled: bool,
    // active dev sandbox for the request, so a
    // parked `local_*` approval executes with the same confinement /
    // capability gates as the in-loop dispatch.
    sandbox: Option<crate::llm::tool_loop::SandboxAttachment>,
    // per-project learned-memory source +
    // resolved `project_key`, so a parked `project_memory_forget`
    // approval re-invokes the agent with the same wiring as the
    // in-loop dispatch (otherwise the approved forget fails closed with
    // "source not wired").
    project_memory_source: Option<std::sync::Arc<dyn nagent_agents::agents::ProjectMemorySource>>,
    project_key: Option<String>,
    // the subtask LLM runner, so
    // a parked `task_spawn` approval can run its nested loop against
    // the same resolved upstream as the in-loop dispatch.
    subtask_llm: Option<std::sync::Arc<dyn nagent_agents::agents::SubtaskLlmSource>>,
    // the per-spawn subtask model
    // resolver, so a parked `task_spawn` approval resolves its model
    // through the same ladder as the in-loop dispatch.
    subtask_resolver: Option<std::sync::Arc<dyn nagent_agents::agents::SubtaskLlmResolver>>,
    // LLM config for `llm_visible_tool_content` when persisting
    // approved tool results — the stored `content_llm` must match
    // what the tool loop would have stored for the same payload.
    llm_cfg: &LlmConfig,
) -> Option<(serde_json::Value, Vec<bytes::Bytes>)> {
    let messages = body.get("messages")?.as_array()?;
    let last_user_idx = messages
        .iter()
        .rposition(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))?;
    let last_user = &messages[last_user_idx];
    let text = last_user.get("content").and_then(|v| v.as_str())?;
    let (decision, remainder) = parse_decision_prefix(text)?;

    let mut frames: Vec<bytes::Bytes> = Vec::new();
    let mut new_body = body.clone();
    let new_messages = new_body
        .get_mut("messages")
        .and_then(|m| m.as_array_mut())?;

    let trimmed_remainder = remainder.trim_start();
    if trimmed_remainder.is_empty() {
        new_messages.remove(last_user_idx);
    } else {
        new_messages[last_user_idx] = json!({
            "role": "user",
            "content": trimmed_remainder,
        });
    }

    match decision {
        DecisionPrefix::Approve { tool_call_id } => {
            let pending = match session_id {
                Some(sid) => permission_store.take_pending(sid, &tool_call_id),
                None => None,
            };
            let pending = match pending {
                Some(p) => p,
                None => {
                    splice_tool_result(
                        new_messages,
                        &tool_call_id,
                        None,
                        json!("[error] approval expired or unknown; please ask the user again"),
                    );
                    ensure_servable_tail(new_messages);
                    return Some((new_body, frames));
                }
            };
            let agents = match agents {
                Some(a) => a,
                None => {
                    splice_tool_result(
                        new_messages,
                        &tool_call_id,
                        None,
                        json!(format!(
                            "[error] agents not registered; cannot run `{}`",
                            pending.tool_name
                        )),
                    );
                    ensure_servable_tail(new_messages);
                    return Some((new_body, frames));
                }
            };
            let agent = match agents.get(&pending.tool_name) {
                Some(a) => a,
                None => {
                    splice_tool_result(
                        new_messages,
                        &tool_call_id,
                        None,
                        json!(format!("[error] unknown agent: `{}`", pending.tool_name)),
                    );
                    ensure_servable_tail(new_messages);
                    return Some((new_body, frames));
                }
            };
            // Plan P1-7: revalidate the parked arguments immediately
            // before the approved invoke — a validation from park time
            // must not be trusted across the approval boundary (the
            // args may have been tampered with, or the agent's schema
            // may have drifted since the card was shown).
            if let Err(e) = nagent_agents::validate_agent_args(agent.as_ref(), &pending.args) {
                splice_tool_result(
                    new_messages,
                    &tool_call_id,
                    None,
                    json!(format!("[error] {e}")),
                );
                ensure_servable_tail(new_messages);
                return Some((new_body, frames));
            }
            let args_str = serde_json::to_string(&pending.args).unwrap_or_else(|_| "{}".into());
            let display_args =
                crate::llm::tool_loop::mask_sandbox_root_for_display(&args_str, sandbox.as_ref());
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_call_event(
                &tool_call_id,
                &pending.tool_name,
                &display_args,
                1, // synthetic round index; LLM never sees this
            )));
            // Build a per-call `UserContext` exactly like the
            // tool loop does, then invoke the agent directly —
            // no `requires_confirmation` check (this IS the
            // approval).
            let services = nagent_agents::ServiceRegistry::empty().into_arc();
            let mut ctx = match session_id {
                Some(sid) => nagent_agents::UserContext::for_chat_session(
                    user_id,
                    services,
                    resolver.clone(),
                    None,
                    sid,
                ),
                None => nagent_agents::UserContext::for_tests(user_id, services),
            };
            // parked approvals on `local_*` tools
            // run inside the active sandbox, same as in-loop calls.
            if let Some(sb) = &sandbox {
                ctx.set_sandbox(sb.root.clone(), sb.write, sb.exec_, sb.quota.clone());
            }
            // wire the per-project
            // learned-memory source + key so a parked
            // `project_memory_forget` approval can actually forget.
            ctx.set_project_memories(project_memory_source.clone(), project_key.clone());
            // wire the subtask LLM runner
            // so a parked `task_spawn` approval can run its nested
            // loop (otherwise the approved spawn fails closed).
            ctx.set_subtask_llm(subtask_llm.clone());
            ctx.set_subtask_resolver(subtask_resolver.clone());
            ctx.record_invocation(&pending.tool_name);
            let dispatch_started = std::time::Instant::now();
            let (ok, payload) = match agent.invoke(&ctx, pending.args.clone()).await {
                Ok(s) => (true, s),
                Err(e) => (false, format!("[error] {e}")),
            };
            let dispatch_ms = dispatch_started.elapsed().as_millis() as u64;
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_result_event(
                &tool_call_id,
                &pending.tool_name,
                ok,
                &payload,
                Some(dispatch_ms),
            )));
            splice_tool_result(
                new_messages,
                &tool_call_id,
                Some(json!({
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": tool_call_id,
                        "type": "function",
                        "function": {
                            "name": pending.tool_name,
                            "arguments": args_str,
                        }
                    }],
                })),
                json!(payload),
            );
            // Persist the approved result so the proxy's store
            // rebuild sees it instead of the stale pause-time refusal.
            let llm_content = crate::llm::tool_output::llm_visible_tool_content(
                &pending.tool_name,
                &payload,
                llm_cfg,
            );
            persist_intercept_tool_event(
                tool_perms.as_ref(),
                user_id,
                session_id,
                nagent_db::chat_tool_events::NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: tool_call_id.clone(),
                    name: pending.tool_name.clone(),
                    ok,
                    content_full: payload.clone(),
                    content_llm: llm_content,
                    duration_ms: Some(dispatch_ms as i64),
                    decision: None,
                },
            )
            .await;
            ensure_servable_tail(new_messages);
            Some((new_body, frames))
        }
        DecisionPrefix::ApproveAlways { tool_name } => {
            if let Some(sid) = session_id {
                permission_store.add_override(sid, tool_name.clone());
            }
            // The pause-time refusal ("Do NOT re-call this tool…",
            // `tool_loop.rs::refusal_message_for_llm`) is still in
            // the persisted history. Left as-is, the model keeps
            // waiting for the user after the override instead of
            // re-calling the tool on its own — the user had to nudge
            // it with a follow-up ("go"). Rewrite every refusal for
            // this tool into an explicit "approved — call it again
            // now" instruction, and persist each rewrite so the
            // proxy's store rebuild doesn't restore the stale refusal.
            let rewritten = rewrite_refusal_after_approval(new_messages, &tool_name);
            for (tc_id, new_content) in &rewritten {
                persist_intercept_tool_event(
                    tool_perms.as_ref(),
                    user_id,
                    session_id,
                    nagent_db::chat_tool_events::NewToolEvent {
                        id: Uuid::new_v4(),
                        tool_call_id: tc_id.clone(),
                        name: tool_name.clone(),
                        ok: false,
                        content_full: new_content.clone(),
                        content_llm: new_content.clone(),
                        duration_ms: None,
                        decision: Some("approve_always".to_string()),
                    },
                )
                .await;
            }
            // No synthetic tool round — the rewritten tool result
            // above plus the override is what the LLM acts on. When
            // the sentinel was the only user message after an
            // assistant tail (forked session), stripping it would
            // leave an `assistant` as the last message, which strict
            // upstreams reject.
            ensure_servable_tail(new_messages);
            Some((new_body, frames))
        }
        DecisionPrefix::ApprovePermanent { tool_name } => {
            // persist a per-user grant when the
            // tool is known to this build, the operator kill-switch
            // is on, a DB handle is wired, and the agent has not
            // opted out (`Agent::allow_permanent_override`). Any
            // other case degrades to the session-only override so a
            // forged or stale sentinel can never elevate a pinned
            // tool or an unknown name.
            let agent_allows = agents
                .and_then(|registry| registry.get(&tool_name))
                .map(|agent| agent.allow_permanent_override())
                .unwrap_or(false);
            if permanent_enabled
                && agent_allows
                && user_id != uuid::Uuid::nil()
                && let Some(db) = &tool_perms
            {
                match db
                    .for_user(user_id)
                    .tool_permissions()
                    .grant(&tool_name)
                    .await
                {
                    Ok(_inserted) => {
                        // Idempotent grant — audit row carries the
                        // tool name only (never a credential,
                        // AGENTS.md §6).
                        let mut ev = nagent_db::NewAuthEvent::auth(
                            Some(user_id),
                            "tool_permission_grant",
                            "tool_permissions",
                        );
                        ev.target_service = Some(tool_name.clone());
                        db.admin().events.record(ev);
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            tool = %tool_name,
                            "failed to persist permanent tool permission; keeping session-only override"
                        );
                    }
                }
            }
            if let Some(sid) = session_id {
                permission_store.add_override(sid, tool_name.clone());
            }
            let rewritten = rewrite_refusal_after_approval(new_messages, &tool_name);
            for (tc_id, new_content) in &rewritten {
                persist_intercept_tool_event(
                    tool_perms.as_ref(),
                    user_id,
                    session_id,
                    nagent_db::chat_tool_events::NewToolEvent {
                        id: Uuid::new_v4(),
                        tool_call_id: tc_id.clone(),
                        name: tool_name.clone(),
                        ok: false,
                        content_full: new_content.clone(),
                        content_llm: new_content.clone(),
                        duration_ms: None,
                        decision: Some("approve_permanent".to_string()),
                    },
                )
                .await;
            }
            ensure_servable_tail(new_messages);
            Some((new_body, frames))
        }
        DecisionPrefix::Deny {
            tool_call_id,
            reason,
        } => {
            // Drop the pending entry if present so a later
            // re-approval request must come from the LLM again; the
            // entry carries the tool name for the persisted event.
            let pending =
                session_id.and_then(|sid| permission_store.take_pending(sid, &tool_call_id));
            let deny_msg = deny_message(&reason);
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_result_event(
                &tool_call_id,
                "<denied>",
                false,
                &deny_msg,
                None,
            )));
            splice_tool_result(new_messages, &tool_call_id, None, json!(deny_msg));
            ensure_servable_tail(new_messages);
            // Persist the denial as a tool-event row.
            // The splice above only touches the wire body of the
            // resumed turn; without a persisted row the L7 store
            // rebuild leaves the denied `tool_call` dangling — no
            // result row — in every later turn and on reload, so the
            // denial (and the user's comment) would vanish from the
            // model's context and it could retry the call.
            let deny_name = pending
                .as_ref()
                .map(|p| p.tool_name.clone())
                .unwrap_or_default();
            persist_intercept_tool_event(
                tool_perms.as_ref(),
                user_id,
                session_id,
                nagent_db::chat_tool_events::NewToolEvent {
                    id: Uuid::new_v4(),
                    tool_call_id: tool_call_id.clone(),
                    name: deny_name,
                    ok: false,
                    content_full: "<denied>".to_string(),
                    content_llm: deny_msg.clone(),
                    duration_ms: None,
                    decision: Some("deny".to_string()),
                },
            )
            .await;
            Some((new_body, frames))
        }
        DecisionPrefix::Retry { tool_call_id } => {
            // The retried call is identified by its ORIGINAL
            // tool_call_id: the request body still carries the
            // assistant `tool_calls` entry (the browser history
            // forwards it), which is the authoritative source of the
            // tool name + the original arguments. A bare-sentinel API
            // caller whose history lacks the entry gets a clear error
            // instead of a silent no-op.
            let original = find_tool_call_entry(new_messages, &tool_call_id);
            let Some((tool_name, args_str)) = original else {
                splice_tool_result(
                    new_messages,
                    &tool_call_id,
                    None,
                    json!(format!(
                        "[error] cannot retry `{tool_call_id}`: no tool call with that id \
                         exists in this conversation's history"
                    )),
                );
                ensure_servable_tail(new_messages);
                return Some((new_body, frames));
            };
            let agents = match agents {
                Some(a) => a,
                None => {
                    splice_tool_result(
                        new_messages,
                        &tool_call_id,
                        None,
                        json!(format!(
                            "[error] agents not registered; cannot run `{tool_name}`"
                        )),
                    );
                    ensure_servable_tail(new_messages);
                    return Some((new_body, frames));
                }
            };
            let agent = match agents.get(&tool_name) {
                Some(a) => a,
                None => {
                    splice_tool_result(
                        new_messages,
                        &tool_call_id,
                        None,
                        json!(format!("[error] unknown agent: `{tool_name}`")),
                    );
                    ensure_servable_tail(new_messages);
                    return Some((new_body, frames));
                }
            };
            let args: serde_json::Value =
                serde_json::from_str(&args_str).unwrap_or_else(|_| json!({}));
            // P1-7: the original args are revalidated right before the
            // retry dispatch — a validation from the original call must
            // not be trusted across the retry boundary.
            if let Err(e) = nagent_agents::validate_agent_args(agent.as_ref(), &args) {
                splice_tool_result(
                    new_messages,
                    &tool_call_id,
                    None,
                    json!(format!("[error] {e}")),
                );
                ensure_servable_tail(new_messages);
                return Some((new_body, frames));
            }
            // Gate check mirroring the tool loop's classification: the
            // retry does NOT bypass `requires_confirmation` — a session
            // override or a permanent grant skips the card, anything
            // else parks on it again.
            let session_override = session_id
                .map(|sid| permission_store.has_override(sid, &tool_name))
                .unwrap_or(false);
            let permanent_override = if user_id != uuid::Uuid::nil() {
                match &tool_perms {
                    Some(db) => db
                        .for_user(user_id)
                        .tool_permissions()
                        .list()
                        .await
                        .map(|rows| rows.into_iter().any(|r| r.tool_name == tool_name))
                        .unwrap_or(false),
                    None => false,
                }
            } else {
                false
            };
            let force_allow = (session_override && agent.allow_session_override())
                || (permanent_override && agent.allow_permanent_override());
            // Per-call context wired exactly like the APPROVE arm, so a
            // retried `local_*` / `project_memory_*` / `task_spawn` call
            // runs with the same confinement and sources as the
            // in-loop dispatch.
            let services = nagent_agents::ServiceRegistry::empty().into_arc();
            let mut ctx = match session_id {
                Some(sid) => nagent_agents::UserContext::for_chat_session(
                    user_id,
                    services,
                    resolver.clone(),
                    None,
                    sid,
                ),
                None => nagent_agents::UserContext::for_tests(user_id, services),
            };
            if let Some(sb) = &sandbox {
                ctx.set_sandbox(sb.root.clone(), sb.write, sb.exec_, sb.quota.clone());
            }
            ctx.set_project_memories(project_memory_source.clone(), project_key.clone());
            ctx.set_subtask_llm(subtask_llm.clone());
            ctx.set_subtask_resolver(subtask_resolver.clone());
            let decision = if force_allow {
                nagent_agents::ConfirmationDecision::Allow
            } else {
                agent.requires_confirmation(&ctx, &args)
            };
            match decision {
                nagent_agents::ConfirmationDecision::Allow => {
                    let display_args = crate::llm::tool_loop::mask_sandbox_root_for_display(
                        &args_str,
                        sandbox.as_ref(),
                    );
                    frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_call_event(
                        &tool_call_id,
                        &tool_name,
                        &display_args,
                        1, // synthetic round index; LLM never sees this
                    )));
                    ctx.record_invocation(&tool_name);
                    let dispatch_started = std::time::Instant::now();
                    let (ok, payload) = match agent.invoke(&ctx, args.clone()).await {
                        Ok(s) => (true, s),
                        Err(e) => (false, format!("[error] {e}")),
                    };
                    let dispatch_ms = dispatch_started.elapsed().as_millis() as u64;
                    frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_result_event(
                        &tool_call_id,
                        &tool_name,
                        ok,
                        &payload,
                        Some(dispatch_ms),
                    )));
                    // The assistant tool_calls entry is already in the
                    // body (that is where the call was found), so
                    // `splice_tool_result` only replaces the original
                    // tool row's content — appending a second row with
                    // the same id would be rejected by strict upstreams.
                    splice_tool_result(new_messages, &tool_call_id, None, json!(payload));
                    let llm_content = crate::llm::tool_output::llm_visible_tool_content(
                        &tool_name, &payload, llm_cfg,
                    );
                    persist_intercept_tool_event(
                        tool_perms.as_ref(),
                        user_id,
                        session_id,
                        nagent_db::chat_tool_events::NewToolEvent {
                            id: Uuid::new_v4(),
                            tool_call_id: tool_call_id.clone(),
                            name: tool_name.clone(),
                            ok,
                            content_full: payload.clone(),
                            content_llm: llm_content,
                            duration_ms: Some(dispatch_ms as i64),
                            decision: None,
                        },
                    )
                    .await;
                    ensure_servable_tail(new_messages);
                }
                nagent_agents::ConfirmationDecision::NeedsConfirmation { reason } => {
                    // Park exactly like the tool loop's gate: pending
                    // entry + approval card + `round_paused`, and the
                    // LLM sees the pause-time refusal so it waits for
                    // the user's next message. The `[APPROVE:…]` that
                    // follows resolves the pending entry.
                    let prompt = approval_prompt(&tool_name, &args);
                    if let Some(sid) = session_id {
                        permission_store.set_pending(
                            sid,
                            tool_call_id.clone(),
                            tool_name.clone(),
                            args.clone(),
                        );
                    }
                    let wait_message =
                        crate::llm::tool_loop::refusal_message_for_llm(&tool_name, &reason);
                    let display_args = crate::llm::tool_loop::mask_sandbox_root_for_display(
                        &args_str,
                        sandbox.as_ref(),
                    );
                    frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_call_event(
                        &tool_call_id,
                        &tool_name,
                        &display_args,
                        1,
                    )));
                    frames.push(bytes::Bytes::from(
                        crate::llm::sse::sse_tool_result_needs_approval(
                            &tool_call_id,
                            &tool_name,
                            &wait_message,
                            approval_prompt_json(&prompt, agent.allow_permanent_override(), None),
                        ),
                    ));
                    frames.push(bytes::Bytes::from(crate::llm::sse::sse_round_paused(
                        &tool_call_id,
                        &tool_name,
                        &reason,
                    )));
                    splice_tool_result(new_messages, &tool_call_id, None, json!(wait_message));
                    ensure_servable_tail(new_messages);
                }
            }
            Some((new_body, frames))
        }
    }
}

#[cfg(test)]
mod tests;

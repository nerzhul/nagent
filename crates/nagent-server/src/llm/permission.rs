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
//!    Refuser); `chat.js`
//!    sends a synthetic user message whose first token is a sentinel
//!    (`[APPROVE:tool_call_id]`, `[APPROVE_ALWAYS:tool_name]`,
//!    `[APPROVE_PERMANENT:tool_name]` (plan 1796470390095),
//!    `[DENY:tool_call_id]`, or `[DENY:tool_call_id|reason]` when the
//!    user picked a refusal reason in the deny popover).
//! 3. [`parse_decision_prefix`] recognises the sentinel on the next
//!    chat-completion request, BEFORE the upstream round begins. The
//!    chat route handler drives the appropriate path (re-invoke the
//!    tool with `requires_confirmation` bypassed, persist a
//!    session-wide override, or emit a synthetic `tool_result` denial)
//!    and then lets the regular tool loop continue so the LLM can
//!    summarise the action.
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

/// Hard ceiling on how long an approval entry survives in the store
/// before being silently dropped. The UI stops waiting after a few
/// seconds in practice; the TTL is a safety net for a user who abandoned
/// the chat mid-approval and came back later. Older entries are
/// evicted lazily on every store access.
const PENDING_TTL: Duration = Duration::from_secs(300); // 5 min

/// One outstanding approval request surfaced to the chat UI.
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub created_at: Instant,
}

/// Per-session state: pending approvals + persistent overrides.
#[derive(Debug, Default)]
pub(crate) struct SessionPermissionState {
    pub pending: HashMap<String, PendingApproval>,
    pub session_overrides: HashSet<String>,
}

/// Decision parsed from the start of a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecisionPrefix {
    /// Approve a single pending tool call.
    Approve { tool_call_id: String },
    /// Approve every future call of the named tool within this session.
    ApproveAlways { tool_name: String },
    /// Approve every future call of the named tool, persistently
    /// (per-user `tool_permissions` row — plan 1796470390095). Only
    /// honoured when the tool exists in the registry, the operator
    /// kill-switch is on, and the agent has not opted out via
    /// `Agent::allow_permanent_override`; otherwise degrades to
    /// `ApproveAlways` (session-only).
    ApprovePermanent { tool_name: String },
    /// Cancel a pending tool call; the LLM sees a denial tool_result.
    /// `reason` carries the optional free-text explanation the user
    /// picked in the deny popover, so the LLM can learn why the
    /// operation was refused.
    Deny {
        tool_call_id: String,
        reason: Option<String>,
    },
}

/// Recognise one of the three decision prefixes at the start of a user
/// message. The sentinel must appear at the start of the message
/// (allowing optional leading whitespace) and the rest of the message
/// is returned so the caller can splice it back as natural-language
/// carry-over. `None` means "not a decision — send to the LLM".
///
/// Format:
/// - `[APPROVE:<tool_call_id>]`
/// - `[APPROVE_ALWAYS:<tool_name>]`
/// - `[APPROVE_PERMANENT:<tool_name>]` — plan 1796470390095,
///   persistent per-user grant ("Toujours autoriser")
/// - `[DENY:<tool_call_id>]`
/// - `[DENY:<tool_call_id>|<reason>]` — optional refusal reason; the
///   reason is everything between the first `|` and the closing `]`
///   (so `]` itself can never appear inside it), stripped of control
///   characters, trimmed, and truncated to 500 chars.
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
    None
}

/// Max length of a deny reason, in chars. The chat UI's free-text
/// input is capped at the same value so client and server agree.
const MAX_DENY_REASON_LEN: usize = 500;

/// Normalise a raw deny reason: strip control characters (a reason
/// must stay a single line), trim, and truncate to
/// [`MAX_DENY_REASON_LEN`] chars. Empty after trimming → `None`
/// (plain deny, backward compatible).
fn sanitize_reason(raw: &str) -> Option<String> {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    let reason: String = trimmed.chars().take(MAX_DENY_REASON_LEN).collect();
    Some(reason)
}

/// Compose the denial `tool_result` content the LLM sees. With a
/// reason the message carries it so the model can adapt; without one
/// it stays the historical one-liner.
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
        // Plan 1795597719368: every `github_*` tool is read-only
        // but still hits a third-party service with the user's
        // PAT — same Medium danger as `x_timeline`.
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
    /// Construct a fresh empty store. Cheap; call once at boot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert (or replace) a pending approval for the given session
    /// and tool call id. Lazy-evicts expired entries on every call.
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

    /// Pop a pending entry by tool call id. Returns `None` if the
    /// entry is missing or expired.
    pub fn take_pending(&self, session_id: Uuid, tool_call_id: &str) -> Option<PendingApproval> {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        let state = guard.entry(session_id).or_default();
        evict_expired(state, Instant::now());
        state.pending.remove(tool_call_id)
    }

    /// Peek at the args (without taking the entry) so the approval
    /// path can rebuild the prompt after a server restart that wiped
    /// the store. Currently only used in tests; the live path uses
    /// [`take_pending`] so the entry is consumed atomically with the
    /// decision.
    #[allow(dead_code)]
    pub fn peek_pending(&self, session_id: Uuid, tool_call_id: &str) -> Option<PendingApproval> {
        let guard = self.inner.lock().expect("permission store poisoned");
        guard
            .get(&session_id)
            .and_then(|s| s.pending.get(tool_call_id).cloned())
    }

    /// Record a session-wide override for the given tool name. Any
    /// future call to that tool in the same session will be allowed
    /// without an approval card (the tool loop's bypass path checks
    /// this set before consulting `Agent::requires_confirmation`).
    pub fn add_override(&self, session_id: Uuid, tool_name: String) {
        let mut guard = self.inner.lock().expect("permission store poisoned");
        let state = guard.entry(session_id).or_default();
        evict_expired(state, Instant::now());
        state.session_overrides.insert(tool_name);
    }

    /// `true` iff the session has a stored override for the given
    /// tool. Called from the tool loop's bypass path.
    pub fn has_override(&self, session_id: Uuid, tool_name: &str) -> bool {
        let guard = self.inner.lock().expect("permission store poisoned");
        guard
            .get(&session_id)
            .map(|s| s.session_overrides.contains(tool_name))
            .unwrap_or(false)
    }

    /// Wipe every entry (pending + overrides) for the session. Called
    /// on session mint and explicit reset.
    #[allow(dead_code)]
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
/// `tool_result` SSE event. `permanent_allowed` (plan 1796470390095)
/// tells the card whether the "Toujours autoriser" button should be
/// shown — pinned always-ask tools (`email_send`, destructive MCP
/// tools) pass `false` via `Agent::allow_permanent_override`.
pub(crate) fn approval_prompt_json(
    p: &ApprovalPrompt,
    permanent_allowed: bool,
) -> serde_json::Value {
    json!({
        "title": p.title,
        "body": p.body,
        "danger": p.danger.as_str(),
        "permanent_allowed": permanent_allowed,
    })
}

/// Strict upstreams (Mistral) require the LAST message of a chat
/// request to be `user` or `tool` — an `assistant` tail is rejected
/// with 400 code 3230 "Expected last role User or Tool … but got
/// assistant". After the decision sentinel is stripped, the tail can
/// be an `assistant` (e.g. a forked session whose history ends on the
/// fork-point assistant, or a curl body with messages after the
/// sentinel). Append a minimal user nudge so round 0 is servable.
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

/// Lightweight wrapper that drives a permission-decision prefix when
/// the latest user message carries one. Returns a fresh body with the
/// sentinel stripped (and a synthetic `tool` entry appended for the
/// APPROVE / DENY cases) when a prefix was matched; `None` when the
/// latest user message is a normal message.
///
/// Kept for unit-test coverage; the production path is
/// [`run_permission_intercept`] which is async (it invokes the
/// agent on APPROVE before returning).
#[allow(dead_code)]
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
            // The caller has already persisted the session
            // override. The LLM just acks the decision.
            ensure_servable_tail(new_messages);
            Some(new_body)
        }
        DecisionPrefix::ApprovePermanent { tool_name: _ } => {
            // The caller persisted the permanent grant (or degraded
            // to session-only); same wire shape as ApproveAlways.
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
fn rewrite_refusal_after_approval(new_messages: &mut [serde_json::Value], tool_name: &str) {
    let prefix = format!("Tool \"{tool_name}\" did not run:");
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
        obj.insert(
            "content".into(),
            json!(format!(
                "Tool \"{tool_name}\" did not run earlier because it was not approved. \
                 The user has NOW approved it for this session — call it again now \
                 with the same arguments and continue the original task."
            )),
        );
    }
}

/// Drive the permission intercept on the chat-completion body.
///
/// Inspects the last user message for a decision sentinel; on hit:
/// 1. Emits the matching `tool_call` (if APPROVE) and `tool_result`
///    SSE frames into the response channel.
/// 2. Mutates the body so the synthetic tool round reaches the LLM
///    on the next round.
///
/// Returns `Some((new_body, pre_frames))` when a sentinel was found,
/// or `None` when the last user message was a regular message.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_permission_intercept(
    body: &serde_json::Value,
    agents: Option<&nagent_agents::AgentRegistry>,
    session_id: Option<uuid::Uuid>,
    user_id: uuid::Uuid,
    resolver: Option<std::sync::Arc<dyn nagent_agents::SecretSource>>,
    permission_store: PermissionStore,
    // Plan 1796470390095: per-user permanent tool grants. `None` on
    // the `auth.enabled = false` trust boundary; `permanent_enabled`
    // is the operator kill-switch (`LLM_ALLOW_PERMANENT_TOOL_
    // PERMISSIONS`). Both must be present to persist a grant.
    tool_perms: Option<nagent_db::Db>,
    permanent_enabled: bool,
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
                    // Stale / unknown id: surface an error so the
                    // LLM can re-prompt the user.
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
            // Emit `tool_call` SSE so the chat UI updates the
            // footer pill to a "running" state for this entry.
            let args_str = serde_json::to_string(&pending.args).unwrap_or_else(|_| "{}".into());
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_call_event(
                &tool_call_id,
                &pending.tool_name,
                &args_str,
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
            ctx.record_invocation(&pending.tool_name);
            let (ok, payload) = match agent.invoke(&ctx, pending.args.clone()).await {
                Ok(s) => (true, s),
                Err(e) => (false, format!("[error] {e}")),
            };
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_result_event(
                &tool_call_id,
                &pending.tool_name,
                ok,
                &payload,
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
            // now" instruction.
            rewrite_refusal_after_approval(new_messages, &tool_name);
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
            // Plan 1796470390095: persist a per-user grant when the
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
            // The current session benefits immediately, whether or
            // not the grant persisted.
            if let Some(sid) = session_id {
                permission_store.add_override(sid, tool_name.clone());
            }
            rewrite_refusal_after_approval(new_messages, &tool_name);
            ensure_servable_tail(new_messages);
            Some((new_body, frames))
        }
        DecisionPrefix::Deny {
            tool_call_id,
            reason,
        } => {
            // Drop the pending entry if present so a later
            // re-approval request must come from the LLM again.
            if let Some(sid) = session_id {
                let _ = permission_store.take_pending(sid, &tool_call_id);
            }
            let deny_msg = deny_message(&reason);
            frames.push(bytes::Bytes::from(crate::llm::sse::sse_tool_result_event(
                &tool_call_id,
                "<denied>",
                false,
                &deny_msg,
            )));
            splice_tool_result(new_messages, &tool_call_id, None, json!(deny_msg));
            ensure_servable_tail(new_messages);
            Some((new_body, frames))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_refusal_after_approval_touches_only_matching_tool_rows() {
        let refusal = format!(
            "Tool \"github_list_prs\" did not run: {}",
            "the user has not approved it yet. (tail)"
        );
        let mut messages = vec![
            json!({"role": "user", "content": "liste les PR"}),
            json!({"role": "tool", "tool_call_id": "a", "content": refusal}),
            json!({"role": "tool", "tool_call_id": "b", "content": "real result"}),
        ];
        rewrite_refusal_after_approval(&mut messages, "github_list_prs");
        // The matching refusal row is rewritten into an explicit
        // resume instruction.
        assert!(
            messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("NOW approved it for this session")
        );
        assert!(
            !messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("did not run:")
        );
        // Unrelated tool result untouched.
        assert_eq!(messages[2]["content"], json!("real result"));
        // The user turn is preserved verbatim.
        assert_eq!(messages[0]["content"], json!("liste les PR"));
    }

    #[test]
    fn parse_approve() {
        let (d, rest) = parse_decision_prefix("[APPROVE:abc-123] merci").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Approve {
                tool_call_id: "abc-123".into()
            }
        );
        assert_eq!(rest, " merci");
    }

    #[test]
    fn parse_approve_no_rest() {
        let (d, rest) = parse_decision_prefix("[APPROVE:abc-123]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Approve {
                tool_call_id: "abc-123".into()
            }
        );
        assert_eq!(rest, "");
    }

    #[test]
    fn parse_approve_always() {
        let (d, rest) = parse_decision_prefix("[APPROVE_ALWAYS:caldav_create_event]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::ApproveAlways {
                tool_name: "caldav_create_event".into()
            }
        );
        assert_eq!(rest, "");
    }

    #[test]
    fn parse_approve_permanent() {
        let (d, rest) = parse_decision_prefix("[APPROVE_PERMANENT:web_fetch] go").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::ApprovePermanent {
                tool_name: "web_fetch".into()
            }
        );
        assert_eq!(rest, " go");
    }

    #[test]
    fn parse_approve_permanent_rejects_unsafe_names() {
        assert!(parse_decision_prefix("[APPROVE_PERMANENT:has space]").is_none());
        assert!(parse_decision_prefix("[APPROVE_PERMANENT:]").is_none());
        assert!(parse_decision_prefix("[APPROVE_PERMANENT:web_fetch").is_none());
        // Mid-message occurrence is plain text.
        assert!(parse_decision_prefix("ok [APPROVE_PERMANENT:web_fetch]").is_none());
    }

    #[test]
    fn shape_body_approve_permanent_behaves_like_always() {
        let body = json!({"messages": [
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"voici"},
            {"role":"user","content":"[APPROVE_PERMANENT:web_fetch]"}
        ]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        // Sentinel-only tail after an assistant message → user nudge
        // appended, same as ApproveAlways.
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].get("role").unwrap(), "user");
        assert_eq!(msgs[2].get("content").unwrap(), "Please continue.");
    }

    #[test]
    fn parse_deny() {
        let (d, _rest) = parse_decision_prefix("[DENY:abc]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: None,
            }
        );
    }

    #[test]
    fn parse_deny_with_reason() {
        let (d, rest) = parse_decision_prefix("[DENY:abc|données sensibles]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: Some("données sensibles".into()),
            }
        );
        assert_eq!(rest, "");
    }

    #[test]
    fn parse_deny_empty_reason_is_none() {
        let (d, _rest) = parse_decision_prefix("[DENY:abc|]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: None,
            }
        );
        let (d, _rest) = parse_decision_prefix("[DENY:abc|   ]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: None,
            }
        );
    }

    #[test]
    fn parse_deny_reason_stops_at_close_bracket() {
        let (d, rest) = parse_decision_prefix("[DENY:abc|stops here] trailing").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: Some("stops here".into()),
            }
        );
        assert_eq!(rest, " trailing");
    }

    #[test]
    fn parse_deny_reason_truncated_to_500_chars() {
        let long = "x".repeat(600);
        let input = format!("[DENY:abc|{long}]");
        let (d, _rest) = parse_decision_prefix(&input).unwrap();
        match d {
            DecisionPrefix::Deny { reason, .. } => {
                let r = reason.unwrap();
                assert_eq!(r.chars().count(), 500);
                assert!(r.chars().all(|c| c == 'x'));
            }
            _ => panic!("expected Deny"),
        }
    }

    #[test]
    fn parse_deny_reason_control_chars_stripped() {
        let (d, _rest) = parse_decision_prefix("[DENY:abc|pas\nmaintenant\tici]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Deny {
                tool_call_id: "abc".into(),
                reason: Some("pasmaintenantici".into()),
            }
        );
    }

    #[test]
    fn parse_deny_unsafe_id_with_pipe_rejected() {
        assert!(parse_decision_prefix("[DENY:abc def|x]").is_none());
        assert!(parse_decision_prefix("[DENY:|x]").is_none());
    }

    #[test]
    fn parse_leading_whitespace_ok() {
        let (d, _rest) = parse_decision_prefix("  [APPROVE:abc]").unwrap();
        assert_eq!(
            d,
            DecisionPrefix::Approve {
                tool_call_id: "abc".into()
            }
        );
    }

    #[test]
    fn parse_mid_message_returns_none() {
        // Sentinel embedded mid-message is treated as plain text.
        assert!(parse_decision_prefix("hello [APPROVE:abc] world").is_none());
    }

    #[test]
    fn parse_malformed_brackets() {
        assert!(parse_decision_prefix("[APPROVE:abc").is_none());
        assert!(parse_decision_prefix("APPROVE:abc]").is_none());
        assert!(parse_decision_prefix("[approve:abc]").is_none());
    }

    #[test]
    fn parse_unsafe_id_rejected() {
        assert!(parse_decision_prefix("[APPROVE:abc def]").is_none());
        assert!(parse_decision_prefix("[APPROVE:abc/def]").is_none());
        assert!(parse_decision_prefix("[APPROVE:]").is_none());
    }

    #[test]
    fn parse_unsafe_tool_name_rejected() {
        assert!(parse_decision_prefix("[APPROVE_ALWAYS:has space]").is_none());
        assert!(parse_decision_prefix("[APPROVE_ALWAYS:]").is_none());
    }

    #[test]
    fn store_set_and_take_pending() {
        let s = PermissionStore::new();
        let sid = Uuid::new_v4();
        s.set_pending(
            sid,
            "abc".into(),
            "caldav_create_event".into(),
            json!({"summary": "test"}),
        );
        let p = s.take_pending(sid, "abc").unwrap();
        assert_eq!(p.tool_name, "caldav_create_event");
        assert!(s.take_pending(sid, "abc").is_none());
    }

    #[test]
    fn store_overrides() {
        let s = PermissionStore::new();
        let sid = Uuid::new_v4();
        assert!(!s.has_override(sid, "caldav_create_event"));
        s.add_override(sid, "caldav_create_event".into());
        assert!(s.has_override(sid, "caldav_create_event"));
        assert!(!s.has_override(sid, "web_fetch"));
    }

    #[test]
    fn store_clear_session() {
        let s = PermissionStore::new();
        let sid = Uuid::new_v4();
        s.set_pending(sid, "abc".into(), "x".into(), json!({}));
        s.add_override(sid, "x".into());
        s.clear_session(sid);
        assert!(s.take_pending(sid, "abc").is_none());
        assert!(!s.has_override(sid, "x"));
    }

    #[test]
    fn approval_prompt_caldav_create_event() {
        let p = approval_prompt(
            "caldav_create_event",
            &json!({"summary": "Dentiste", "start": "2026-10-08T10:00:00"}),
        );
        assert!(p.title.contains("calendrier"));
        assert!(p.body.contains("Dentiste"));
        assert_eq!(p.danger, Danger::Medium);
    }

    #[test]
    fn approval_prompt_web_fetch() {
        let p = approval_prompt("web_fetch", &json!({"url": "https://example.com"}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("https://example.com"));
    }

    #[test]
    fn approval_prompt_fallback() {
        let p = approval_prompt("unknown_tool_xyz", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("unknown_tool_xyz"));
    }

    #[test]
    fn approval_prompt_caldav_list_events() {
        let p = approval_prompt(
            "caldav_list_events",
            &json!({"start": "2026-10-05T00:00:00Z", "end": "2026-10-19T00:00:00Z"}),
        );
        assert!(p.title.contains("calendrier"));
        assert!(p.body.contains("2026-10-05"));
        assert!(p.body.contains("2026-10-19"));
        // Calendar reads carry the medium-danger accent (the
        // border + ⚠ icon surface in the chat UI).
        assert_eq!(p.danger, Danger::Medium);
    }

    #[test]
    fn approval_prompt_caldav_list_events_missing_range_falls_back() {
        let p = approval_prompt("caldav_list_events", &json!({}));
        assert_eq!(p.danger, Danger::Medium);
        assert!(p.body.contains("lister"));
    }

    #[test]
    fn approval_prompt_caldav_get_event() {
        let p = approval_prompt("caldav_get_event", &json!({"uid": "evt-123@host"}));
        assert!(p.title.contains("événement"));
        assert!(p.body.contains("evt-123@host"));
        assert_eq!(p.danger, Danger::Medium);
    }

    #[test]
    fn approval_prompt_email_send() {
        let p = approval_prompt("email_send", &json!({}));
        assert_eq!(p.danger, Danger::High);
        assert!(p.title.contains("message"));
    }

    #[test]
    fn approval_prompt_email_get_message() {
        let p = approval_prompt("email_get_message", &json!({}));
        assert_eq!(p.danger, Danger::High);
    }

    #[test]
    fn approval_prompt_email_list_inbox() {
        let p = approval_prompt("email_list_inbox", &json!({}));
        assert_eq!(p.danger, Danger::High);
    }

    #[test]
    fn approval_prompt_memory_store() {
        let p = approval_prompt("memory_store", &json!({}));
        assert_eq!(p.danger, Danger::Medium);
        assert!(p.body.contains("durable fact"));
    }

    #[test]
    fn approval_prompt_memory_recall() {
        let p = approval_prompt("memory_recall", &json!({}));
        assert_eq!(p.danger, Danger::Medium);
        assert!(p.body.contains("recall"));
    }

    #[test]
    fn approval_prompt_memory_list() {
        let p = approval_prompt("memory_list", &json!({}));
        assert_eq!(p.danger, Danger::Medium);
        assert!(p.body.contains("list"));
    }

    #[test]
    fn approval_prompt_x_timeline() {
        let p = approval_prompt("x_timeline", &json!({}));
        assert_eq!(p.danger, Danger::Medium);
        assert!(p.body.contains("X (Twitter) account"));
    }

    #[test]
    fn approval_prompt_read_document() {
        let p = approval_prompt("read_document", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("uploaded document"));
    }

    #[test]
    fn approval_prompt_calculate() {
        let p = approval_prompt("calculate", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("calculate"));
    }

    #[test]
    fn approval_prompt_wikipedia() {
        let p = approval_prompt("wikipedia", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("Wikipedia page"));
    }

    #[test]
    fn approval_prompt_unit_convert() {
        let p = approval_prompt("unit_convert", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("convert a value"));
    }

    #[test]
    fn approval_prompt_datetime() {
        let p = approval_prompt("datetime", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("convert a date"));
    }

    #[test]
    fn approval_prompt_dictionary() {
        let p = approval_prompt("dictionary", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("dictionary entry"));
    }

    #[test]
    fn approval_prompt_stock() {
        let p = approval_prompt("stock", &json!({}));
        assert_eq!(p.danger, Danger::Low);
        assert!(p.body.contains("stock price"));
    }

    #[test]
    fn shape_body_no_prefix_returns_none() {
        let body = json!({"messages": [{"role":"user","content":"hello"}]});
        assert!(shape_permission_body(&body, |_| None).is_none());
    }

    #[test]
    fn shape_body_approve_known_id() {
        let body = json!({"messages": [{"role":"user","content":"[APPROVE:abc]"}]});
        let lookup = |id: &str| {
            assert_eq!(id, "abc");
            Some(PendingApproval {
                tool_name: "caldav_create_event".into(),
                args: json!({"summary": "Dentiste"}),
                created_at: std::time::Instant::now(),
            })
        };
        let out = shape_permission_body(&body, lookup).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        // The sentinel-only user message is dropped; only the
        // assistant + tool pair remains.
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].get("role").unwrap(), "assistant");
        assert_eq!(msgs[1].get("role").unwrap(), "tool");
        assert_eq!(msgs[1].get("content").unwrap(), "");
    }

    #[test]
    fn shape_body_deny() {
        let body = json!({"messages": [{"role":"user","content":"[DENY:abc]"}]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(
            msgs[0]
                .get("content")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("refusé")
        );
    }

    #[test]
    fn shape_body_deny_with_reason() {
        let body = json!({"messages": [{"role":"user","content":"[DENY:abc|pas maintenant]"}]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        let content = msgs[0].get("content").unwrap().as_str().unwrap();
        assert!(content.contains("refusé"));
        assert!(content.contains("pas maintenant"));
    }

    #[test]
    fn shape_body_approve_always_after_assistant_tail_appends_user_nudge() {
        // Regression for the fork bug: in a forked session the
        // history can end on the fork-point assistant, so stripping
        // the sentinel would leave an `assistant` as the LAST
        // message — Mistral rejects that with 400 code 3230
        // "Expected last role User or Tool … but got assistant".
        let body = json!({"messages": [
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"voici la réponse"},
            {"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}
        ]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].get("role").unwrap(), "user");
        assert_eq!(msgs[2].get("content").unwrap(), "Please continue.");
    }

    #[test]
    fn shape_body_approve_always_sentinel_only_appends_user_nudge() {
        // Degenerate curl body: the sentinel is the only message.
        // After removal the array would be empty — still not
        // servable — so a user nudge is appended.
        let body = json!({"messages": [{"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].get("role").unwrap(), "user");
    }

    #[test]
    fn shape_body_approve_always_keeps_tool_tail_untouched() {
        // Normal approval flow: the sentinel follows the `tool` wait
        // message, so the tail is already servable and no nudge is
        // appended.
        let body = json!({"messages": [
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"","tool_calls":[
                {"id":"call_1","type":"function","function":{"name":"web_fetch","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"call_1","content":"needs approval"},
            {"role":"user","content":"[APPROVE_ALWAYS:web_fetch]"}
        ]});
        let out = shape_permission_body(&body, |_| None).unwrap();
        let msgs = out.get("messages").unwrap().as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].get("role").unwrap(), "tool");
    }

    // ---- plan 1796470390095: [APPROVE_PERMANENT:…] intercept tests ----

    struct StubToolAgent {
        name: &'static str,
        permanent: bool,
    }

    #[async_trait::async_trait]
    impl nagent_agents::agents::Agent for StubToolAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "stub for the permanent-permission intercept tests"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {}})
        }
        async fn invoke(
            &self,
            _ctx: &nagent_agents::UserContext,
            _args: serde_json::Value,
        ) -> Result<String, nagent_agents::agents::AgentError> {
            Ok("{}".into())
        }
        fn allow_permanent_override(&self) -> bool {
            self.permanent
        }
    }

    async fn sqlite_db(tag: &str) -> nagent_db::Db {
        let opts = nagent_db::DbOptions {
            backend: nagent_db::DbEngine::Sqlite,
            url: format!(
                "sqlite://file:{tag}_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = nagent_db::Db::connect(&opts).await.expect("connect");
        db.migrate().await.expect("migrate");
        db
    }

    fn permanent_body(tool: &str) -> serde_json::Value {
        json!({"messages": [
            {"role":"user","content":"hi"},
            {"role":"assistant","content":"","tool_calls":[
                {"id":"c1","type":"function","function":{"name":tool,"arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"c1","content":format!("Tool \"{tool}\" did not run: not approved yet")},
            {"role":"user","content":format!("[APPROVE_PERMANENT:{tool}]")}
        ]})
    }

    #[tokio::test]
    async fn intercept_approve_permanent_persists_grant_and_session_override() {
        let db = sqlite_db("perm_ok").await;
        let user = db
            .admin()
            .users
            .create("tp-ok@example.com", "T", "local", Some(b"h"))
            .await
            .unwrap();
        let mut registry = nagent_agents::AgentRegistry::empty();
        registry.push_agent(StubToolAgent {
            name: "stub_tool",
            permanent: true,
        });
        let store = PermissionStore::new();
        let sid = Uuid::new_v4();
        let out = run_permission_intercept(
            &permanent_body("stub_tool"),
            Some(&registry),
            Some(sid),
            user,
            None,
            store.clone(),
            Some(db.clone()),
            true,
        )
        .await
        .expect("sentinel handled");
        let (new_body, _frames) = out;
        // Persisted per-user grant.
        assert!(
            db.for_user(user)
                .tool_permissions()
                .has("stub_tool")
                .await
                .unwrap()
        );
        // Session override set too (current session benefits at once).
        assert!(store.has_override(sid, "stub_tool"));
        // The pause-time refusal row was rewritten into a resume hint.
        let msgs = new_body["messages"].as_array().unwrap();
        let tool_msg = msgs
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("tool row kept");
        assert!(
            tool_msg["content"]
                .as_str()
                .unwrap()
                .contains("NOW approved")
        );
    }

    #[tokio::test]
    async fn intercept_approve_permanent_pinned_tool_degrades_to_session_only() {
        let db = sqlite_db("perm_pinned").await;
        let user = db
            .admin()
            .users
            .create("tp-pin@example.com", "T", "local", Some(b"h"))
            .await
            .unwrap();
        let mut registry = nagent_agents::AgentRegistry::empty();
        registry.push_agent(StubToolAgent {
            name: "stub_pinned",
            permanent: false,
        });
        let store = PermissionStore::new();
        let sid = Uuid::new_v4();
        run_permission_intercept(
            &permanent_body("stub_pinned"),
            Some(&registry),
            Some(sid),
            user,
            None,
            store.clone(),
            Some(db.clone()),
            true,
        )
        .await
        .expect("sentinel handled");
        // NOT persisted (agent opted out), but the session override
        // still applies so the current round can proceed.
        assert!(
            !db.for_user(user)
                .tool_permissions()
                .has("stub_pinned")
                .await
                .unwrap()
        );
        assert!(store.has_override(sid, "stub_pinned"));
    }

    #[tokio::test]
    async fn intercept_approve_permanent_kill_switch_off_not_persisted() {
        let db = sqlite_db("perm_ks").await;
        let user = db
            .admin()
            .users
            .create("tp-ks@example.com", "T", "local", Some(b"h"))
            .await
            .unwrap();
        let mut registry = nagent_agents::AgentRegistry::empty();
        registry.push_agent(StubToolAgent {
            name: "stub_tool",
            permanent: true,
        });
        let store = PermissionStore::new();
        let sid = Uuid::new_v4();
        run_permission_intercept(
            &permanent_body("stub_tool"),
            Some(&registry),
            Some(sid),
            user,
            None,
            store.clone(),
            Some(db.clone()),
            false, // operator kill-switch off
        )
        .await
        .expect("sentinel handled");
        assert!(
            !db.for_user(user)
                .tool_permissions()
                .has("stub_tool")
                .await
                .unwrap()
        );
        assert!(store.has_override(sid, "stub_tool"));
    }

    #[tokio::test]
    async fn intercept_approve_permanent_unknown_tool_not_persisted() {
        let db = sqlite_db("perm_ghost").await;
        let user = db
            .admin()
            .users
            .create("tp-ghost@example.com", "T", "local", Some(b"h"))
            .await
            .unwrap();
        let registry = nagent_agents::AgentRegistry::empty();
        let store = PermissionStore::new();
        let sid = Uuid::new_v4();
        run_permission_intercept(
            &permanent_body("ghost_tool"),
            Some(&registry),
            Some(sid),
            user,
            None,
            store.clone(),
            Some(db.clone()),
            true,
        )
        .await
        .expect("sentinel handled");
        // Unknown tool names are never persisted.
        assert!(
            !db.for_user(user)
                .tool_permissions()
                .has("ghost_tool")
                .await
                .unwrap()
        );
        assert!(store.has_override(sid, "ghost_tool"));
    }
}

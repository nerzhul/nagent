//! `todo_write` — the per-session task-progress tool (consolidated
//! plan P1-8, plan `.kilo/plans/1797333400000-todo-write-task-progress.md`).
//!
//! The working plan the LLM maintains across rounds of ONE chat
//! session: full-replacement semantics (every call replaces the whole
//! list), echoed in full on every call, re-injected after every
//! compaction funnel by the tool loop so the model never loses its
//! place. The phasing substrate for pillar A (dev-harness multi-step
//! runs) and pillar B (everyday multi-step requests).
//!
//! ## State
//!
//! The in-memory [`TodoStore`] (see [`crate::agents::todo_store`] —
//! ungated, the server builds one per process and shares it with the
//! tool loop for compaction re-injection) is injected here by
//! constructor, the `read_document` precedent. Keying is
//! `UserContext::chat_session_id`; `None` (headless / blueprint run
//! without a bound session) → `AgentError::AgentFailed("todo_write:
//! no chat session bound")` — fail-closed: a todo belongs to a
//! conversation, and a headless run has none.
//!
//! ## Validation
//!
//! Hard caps + enums, all fed back as corrective tool errors through
//! the existing `AgentError` recovery path (the loop shows the model
//! the message and it retries):
//!
//! - at most [`MAX_ITEMS`] items, each `content` at most
//!   [`MAX_CONTENT_CHARS`] characters (≈ 5.6 KB worst-case echo —
//!   bounded, no truncation surprises);
//! - `status` ∈ `pending | in_progress | completed`, `priority` ∈
//!   `high | medium | low`, all three fields required per item
//!   (forces explicit phasing);
//! - **more than one** `in_progress` is a hard error — the list must
//!   keep exactly one active item; zero is allowed (an all-pending
//!   start or an all-completed finish);
//! - an empty `items` array clears the list (allowed).
//!
//! ## Confirmation policy
//!
//! `requires_confirmation → Allow`: session state only — no world
//! mutation, no egress, no secrets, and the next call replaces the
//! list anyway. Same posture as `calculate` / `project_recall`. The
//! tool joins `PLAN_MODE_TOOLS` (it is a session-state write, and
//! phasing a plan is exactly what Plan mode is for).
//!
//! ## Registration
//!
//! NOT in the `AGENT_DESCRIPTORS` table (the agent needs the shared
//! store): the server pushes it via `AgentRegistry::push_agent_boxed`
//! in `agents::build_registry`, gated by the `todo-write-agent`
//! cargo feature. Round-1 discoverability rides the BM25 router
//! (built from the registry) via [`Agent::keywords`]; round-2+
//! persistence is free via the server-side `DiscoveredTools` set.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agents::todo_store::{
    MAX_CONTENT_CHARS, MAX_ITEMS, SessionTodos, TodoItem, TodoPriority, TodoStatus, TodoStore,
};
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// Parse + validate the `items` argument. Every failure is a
/// corrective message the tool loop feeds back to the model (the
/// existing `AgentError` recovery path).
fn parse_items(args: &Value) -> Result<Vec<TodoItem>, AgentError> {
    let items_value = args.get("items").and_then(Value::as_array).ok_or_else(|| {
        AgentError::InvalidArguments(
            "items must be an array (an empty array clears the list)".to_string(),
        )
    })?;
    if items_value.len() > MAX_ITEMS {
        return Err(AgentError::InvalidArguments(format!(
            "too many items ({} > max {MAX_ITEMS}) — merge or drop items; \
             every call replaces the whole list, so send the complete set",
            items_value.len()
        )));
    }
    let mut items: Vec<TodoItem> = Vec::with_capacity(items_value.len());
    let mut in_progress_count = 0usize;
    for (idx, raw) in items_value.iter().enumerate() {
        let content = raw
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments(format!(
                    "item {idx}: `content` must be a non-empty string"
                ))
            })?
            .to_string();
        if content.chars().count() > MAX_CONTENT_CHARS {
            return Err(AgentError::InvalidArguments(format!(
                "item {idx}: content too long ({} > max {MAX_CONTENT_CHARS} characters) — \
                 keep each item short and self-contained",
                content.chars().count()
            )));
        }
        let status_raw = raw.get("status").and_then(Value::as_str).ok_or_else(|| {
            AgentError::InvalidArguments(format!(
                "item {idx}: `status` is required (pending | in_progress | completed)"
            ))
        })?;
        let status = match status_raw {
            "pending" => TodoStatus::Pending,
            "in_progress" => TodoStatus::InProgress,
            "completed" => TodoStatus::Completed,
            other => {
                return Err(AgentError::InvalidArguments(format!(
                    "item {idx}: invalid status '{other}' — use pending | in_progress | completed"
                )));
            }
        };
        if status == TodoStatus::InProgress {
            in_progress_count += 1;
            if in_progress_count > 1 {
                return Err(AgentError::InvalidArguments(
                    "multiple items are in_progress — keep exactly one; \
                     mark the finished one completed first, then promote the next"
                        .to_string(),
                ));
            }
        }
        let priority_raw = raw.get("priority").and_then(Value::as_str).ok_or_else(|| {
            AgentError::InvalidArguments(format!(
                "item {idx}: `priority` is required (high | medium | low)"
            ))
        })?;
        let priority = match priority_raw {
            "high" => TodoPriority::High,
            "medium" => TodoPriority::Medium,
            "low" => TodoPriority::Low,
            other => {
                return Err(AgentError::InvalidArguments(format!(
                    "item {idx}: invalid priority '{other}' — use high | medium | low"
                )));
            }
        };
        items.push(TodoItem {
            content,
            status,
            priority,
        });
    }
    Ok(items)
}

fn item_json(item: &TodoItem) -> Value {
    json!({
        "content": item.content,
        "status": item.status.as_str(),
        "priority": item.priority.as_str(),
    })
}

fn progress_line(items: &[TodoItem]) -> String {
    let completed = items
        .iter()
        .filter(|i| i.status == TodoStatus::Completed)
        .count();
    format!("{completed}/{} completed", items.len())
}

#[derive(Clone)]
pub struct TodoWriteAgent {
    store: Arc<TodoStore>,
}

impl std::fmt::Debug for TodoWriteAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TodoWriteAgent")
            .field("store", &self.store)
            .finish()
    }
}

impl TodoWriteAgent {
    /// Build from the process-shared [`TodoStore`] (the server builds
    /// one in `app::build_app` and threads it here + into the tool
    /// loop's compaction re-injection).
    pub fn new(store: Arc<TodoStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Agent for TodoWriteAgent {
    fn name(&self) -> &str {
        "todo_write"
    }

    fn description(&self) -> &str {
        "Create and maintain the session task checklist — the working plan for \
         the current conversation.\n\
         \n\
         Use it proactively when: the request involves 3+ distinct steps or phases; \
         the work spans multiple tool rounds (research → change → verify); the user \
         asks to plan, break down, or track work.\n\
         \n\
         Do NOT use it for: single-step or trivial requests; purely informational answers.\n\
         \n\
         Rules:\n\
         - Every call REPLACES the whole list — always send the complete set of items, \
         never a partial update.\n\
         - Exactly one item may be \"in_progress\"; mark it \"completed\" immediately \
         after finishing it, then promote the next.\n\
         - Keep each item short and self-contained (one line); priority is \
         high | medium | low.\n\
         - An empty array clears the list.\n\
         - The full list is returned on every call — it is your memory of where the \
         work stands; re-read it before choosing the next step."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "maxItems": MAX_ITEMS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {
                                "type": "string",
                                "maxLength": MAX_CONTENT_CHARS
                            },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"]
                            },
                            "priority": {
                                "type": "string",
                                "enum": ["high", "medium", "low"]
                            }
                        },
                        "required": ["content", "status", "priority"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["items"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "todo",
            "task",
            "checklist",
            "plan",
            "phases",
            "steps",
            "progress",
        ]
    }

    fn untrusted_output(&self) -> bool {
        // Deterministic echo of the model's own list; no remote
        // content, same posture as `calculate` / `get_datetime`.
        false
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Session state only — no world mutation, no egress, no
        // secrets; the next call replaces the list (plan decision D5
        // also allows it in Plan mode).
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let items = parse_items(&args)?;
        let session: Uuid = ctx.chat_session_id().ok_or_else(|| {
            AgentError::AgentFailed("todo_write: no chat session bound".to_string())
        })?;
        // The store key is the authenticated `(user, session)` pair —
        // a replayed foreign session header cannot reach (or clobber)
        // another user's list (see the `todo_store` module docs).
        let entry: SessionTodos = self.store.write(ctx.user_id(), session, items.clone());
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "items": items.iter().map(item_json).collect::<Vec<_>>(),
                "progress": progress_line(&entry.items),
            },
            "source": "todo_write",
            "fetched_at": Utc::now().to_rfc3339(),
        }))
        .expect("json encode"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx_with_session(session: Uuid) -> UserContext {
        UserContext::for_chat_session(
            Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
            None,
            None,
            session,
        )
    }

    fn item(content: &str, status: &str, priority: &str) -> Value {
        json!({ "content": content, "status": status, "priority": priority })
    }

    #[tokio::test]
    async fn write_read_round_trip_and_full_echo() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let sid = Uuid::new_v4();
        let ctx = ctx_with_session(sid);

        let out = agent
            .invoke(
                &ctx,
                json!({
                    "items": [
                        item("clone the repo", "completed", "high"),
                        item("run the test suite", "in_progress", "high"),
                        item("fix the flaky fixture", "pending", "medium"),
                    ]
                }),
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["data"]["items"].as_array().unwrap().len(), 3);
        assert_eq!(value["data"]["progress"], "1/3 completed");

        let stored = store.read(ctx.user_id(), sid).expect("stored");
        assert_eq!(stored.items.len(), 3);
        assert_eq!(stored.items[1].status, TodoStatus::InProgress);
    }

    #[tokio::test]
    async fn full_replacement_semantics() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let sid = Uuid::new_v4();
        let ctx = ctx_with_session(sid);

        agent
            .invoke(&ctx, json!({ "items": [item("first", "pending", "low")] }))
            .await
            .unwrap();
        let out = agent
            .invoke(&ctx, json!({ "items": [item("second", "pending", "low")] }))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(value["data"]["items"][0]["content"], "second");
        assert_eq!(store.read(ctx.user_id(), sid).unwrap().items.len(), 1);
    }

    #[tokio::test]
    async fn empty_array_clears_the_list() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let sid = Uuid::new_v4();
        let ctx = ctx_with_session(sid);

        agent
            .invoke(&ctx, json!({ "items": [item("x", "pending", "low")] }))
            .await
            .unwrap();
        let out = agent.invoke(&ctx, json!({ "items": [] })).await.unwrap();
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["data"]["items"].as_array().unwrap().len(), 0);
        assert_eq!(value["data"]["progress"], "0/0 completed");
        assert!(store.read(ctx.user_id(), sid).unwrap().items.is_empty());
    }

    #[tokio::test]
    async fn validation_matrix() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let sid = Uuid::new_v4();
        let ctx = ctx_with_session(sid);

        // Over-cap item count.
        let many: Vec<Value> = (0..MAX_ITEMS + 1)
            .map(|i| item(&format!("item {i}"), "pending", "low"))
            .collect();
        let err = agent
            .invoke(&ctx, json!({ "items": many }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("too many items"));

        // Over-length content.
        let long = "x".repeat(MAX_CONTENT_CHARS + 1);
        let err = agent
            .invoke(&ctx, json!({ "items": [item(&long, "pending", "low")] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("content too long"));

        // Missing required fields.
        let err = agent
            .invoke(&ctx, json!({ "items": [{ "content": "x" }] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("`status` is required"));

        // Bad enums.
        let err = agent
            .invoke(&ctx, json!({ "items": [item("x", "doing", "low")] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid status"));
        let err = agent
            .invoke(&ctx, json!({ "items": [item("x", "pending", "urgent")] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid priority"));

        // Multiple in_progress — the corrective error.
        let err = agent
            .invoke(
                &ctx,
                json!({ "items": [
                    item("a", "in_progress", "high"),
                    item("b", "in_progress", "high"),
                ] }),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("multiple items are in_progress"));

        // Zero in_progress is fine (all-pending start / all-completed
        // finish) — on a separate session so the failure matrix below
        // can still assert the main session never stored anything.
        let ok_ctx = ctx_with_session(Uuid::new_v4());
        assert!(
            agent
                .invoke(
                    &ok_ctx,
                    json!({ "items": [
                    item("a", "pending", "high"),
                    item("b", "completed", "high"),
                ] }),
                )
                .await
                .is_ok()
        );

        // Empty content.
        let err = agent
            .invoke(&ctx, json!({ "items": [item("   ", "pending", "low")] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-empty"));

        // Nothing was stored for the main session by the failed
        // calls (the success case above used a separate session).
        assert!(store.read(ctx.user_id(), sid).is_none());
    }

    #[tokio::test]
    async fn no_bound_session_fails_closed() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let ctx = UserContext::for_tests(Uuid::new_v4(), Arc::new(crate::ServiceRegistry::empty()));
        let err = agent
            .invoke(&ctx, json!({ "items": [] }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no chat session bound"));
        assert!(store.is_empty());
    }

    #[tokio::test]
    async fn sessions_and_users_are_isolated() {
        let store = Arc::new(TodoStore::new());
        let agent = TodoWriteAgent::new(store.clone());
        let ctx_a = ctx_with_session(Uuid::new_v4());
        let sid_a = ctx_a.chat_session_id().unwrap();
        let sid_b = Uuid::new_v4();
        agent
            .invoke(
                &ctx_a,
                json!({ "items": [item("a list", "pending", "low")] }),
            )
            .await
            .unwrap();
        // A different session of the SAME user sees nothing.
        assert!(store.read(ctx_a.user_id(), sid_b).is_none());
        assert_eq!(
            store.read(ctx_a.user_id(), sid_a).unwrap().items[0].content,
            "a list"
        );
        // A different user replaying the same session header sees
        // nothing either (the key carries the authenticated user).
        let ctx_b = ctx_with_session(sid_a);
        assert!(store.read(ctx_b.user_id(), sid_a).is_none());
    }

    #[test]
    fn confirmation_policy_is_allow() {
        let ctx = UserContext::for_tests(Uuid::new_v4(), Arc::new(crate::ServiceRegistry::empty()));
        let agent = TodoWriteAgent::new(Arc::new(TodoStore::new()));
        assert!(agent.requires_confirmation(&ctx, &json!({})).is_allowed());
    }

    #[test]
    fn progress_line_counts_completed() {
        let items = vec![
            TodoItem {
                content: "a".into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::High,
            },
            TodoItem {
                content: "b".into(),
                status: TodoStatus::InProgress,
                priority: TodoPriority::High,
            },
            TodoItem {
                content: "c".into(),
                status: TodoStatus::Pending,
                priority: TodoPriority::Low,
            },
        ];
        assert_eq!(progress_line(&items), "1/3 completed");
        assert_eq!(progress_line(&[]), "0/0 completed");
    }
}

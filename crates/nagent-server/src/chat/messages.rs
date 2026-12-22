//! `chat_messages` HTTP handlers.
//!
//! Five routes, all `RequireAuth` + CSRF on state-changing methods:
//!
//! | Method | Path                                                | Action                                |
//! |-------:|-----------------------------------------------------|---------------------------------------|
//! | GET    | `/v1/chat/session/{sid}/messages`                   | List messages, oldest first           |
//! | POST   | `/v1/chat/session/{sid}/messages`                   | Append `{role, content, model?}`      |
//! | PATCH  | `/v1/chat/session/{sid}/messages/{mid}`             | Edit content, requires `version`      |
//! | DELETE | `/v1/chat/session/{sid}/messages/{mid}`             | Delete one message                    |
//! | GET    | `/v1/chat/session/{sid}/todos`                      | Session `todo_write` checklist (P1-8) |
//! | POST   | `/v1/chat/session/{sid}/regenerate`                 | Delete the last assistant message     |
//! | POST   | `/v1/chat/session/{sid}/fork`                       | Fork the session (plan C5) — mint +   |
//! |        |                                                     | bind a new id, copy the prefix        |
//!
//! The streaming path (`/v1/chat/completions`) is unchanged: the
//! browser keeps using it to stream the LLM reply, then persists
//! the finalised message via `POST /messages` once the stream
//! closes. The edit / regenerate flow re-uses the same
//! `streamReply` after a server-side `truncate_after` so the
//! LLM-side change is zero — only the persisted row count moves.
//!
//! ## Wire shape
//!
//! ```http
//! POST /v1/chat/session/0123…/messages
//! Cookie: nagent_session=<id>
//! x-csrf-token: <csrf>
//! X-Chat-Session-Id: 0123… (kept for backwards-compat with the
//!                       documents routes; the path id is the
//!                       authoritative one)
//! Content-Type: application/json
//!
//! {"role": "user", "content": "Hello"}
//!
//! 201 Created
//! { "id": "…", "session_id": "…", "role": "user", "content": "Hello",
//!   "model": null, "ts": "2026-…", "ordinal": 4, "version": 1 }
//! ```

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::session::AuthUser;

use nagent_db::chat_messages::ScopedChatMessages;
pub use nagent_db::chat_messages::{MessageError, MessageRecord, NewMessage};

use super::sessions::ChatSessions;

/// HTTP error wrapper around [`MessageError`]. The orphan rule
/// forbids `impl IntoResponse for MessageError` (the error type
/// lives in `nagent_db`), so the routes use this newtype as the
/// response error. The wire shape mirrors `chat::sessions::RouteError`
/// — same `status + plaintext body`, no JSON envelope.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error(transparent)]
    Message(#[from] MessageError),
    #[error(transparent)]
    ToolEvent(#[from] nagent_db::chat_tool_events::ToolEventError),
    #[error(transparent)]
    Block(#[from] nagent_db::chat_message_blocks::BlockError),
    #[error(transparent)]
    Chat(#[from] crate::chat::sessions::ChatSessionError),
    #[error("missing required field: {0}")]
    BadRequest(String),
    #[error("forbidden")]
    Forbidden,
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        let (status, msg) = match &self {
            // `NotBound` is the SEV 2 contract: missing row and
            // wrong-user row are indistinguishable from the
            // outside. We surface 403 to keep the chat_sessions
            // property intact.
            RouteError::Chat(crate::chat::sessions::ChatSessionError::NotFound) => (
                axum::http::StatusCode::NOT_FOUND,
                "chat session not found".to_string(),
            ),
            RouteError::Chat(crate::chat::sessions::ChatSessionError::NotBound(_, _)) => {
                (StatusCode::FORBIDDEN, "forbidden".to_string())
            }
            RouteError::Chat(crate::chat::sessions::ChatSessionError::Sqlx(_)) => {
                tracing::error!(error = %self, "chat_sessions DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat_sessions DB error".to_string(),
                )
            }
            RouteError::Message(MessageError::Chat(
                crate::chat::sessions::ChatSessionError::NotFound,
            )) => (StatusCode::NOT_FOUND, "chat session not found".to_string()),
            RouteError::Message(MessageError::NotFound(_, _)) => {
                (StatusCode::NOT_FOUND, "message not found".to_string())
            }
            RouteError::Message(MessageError::NotOwned(_, _)) => {
                // Same 403 shape as `NotBound` — a probing caller
                // cannot tell the two cases apart.
                (StatusCode::FORBIDDEN, "forbidden".to_string())
            }
            RouteError::Message(MessageError::VersionMismatch(_, _, _)) => (
                StatusCode::CONFLICT,
                "version mismatch — reload to see latest".to_string(),
            ),
            RouteError::Message(MessageError::BadRole(_)) => (
                StatusCode::BAD_REQUEST,
                "role must be one of: user, assistant, system".to_string(),
            ),
            RouteError::ToolEvent(_) => {
                tracing::error!(error = %self, "chat_tool_events DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat_tool_events DB error".to_string(),
                )
            }
            RouteError::Block(_) => {
                tracing::error!(error = %self, "chat_message_blocks DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat_message_blocks DB error".to_string(),
                )
            }
            RouteError::BadRequest(_) => (StatusCode::BAD_REQUEST, self.to_string()),
            RouteError::Forbidden => (StatusCode::FORBIDDEN, "forbidden".to_string()),
            RouteError::Message(MessageError::Chat(
                crate::chat::sessions::ChatSessionError::NotBound(_, _),
            )) => (StatusCode::FORBIDDEN, "forbidden".to_string()),
            RouteError::Message(MessageError::Chat(
                crate::chat::sessions::ChatSessionError::Sqlx(_),
            )) => {
                tracing::error!(error = %self, "chat_sessions DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat_sessions DB error".to_string(),
                )
            }
            RouteError::Message(MessageError::Sqlx(_)) => {
                tracing::error!(error = %self, "chat_messages DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat_messages DB error".to_string(),
                )
            }
        };
        (status, msg).into_response()
    }
}

/// Cheap to clone (the inner `Arc` wraps a `nagent_db::Db`).
#[derive(Clone)]
pub struct ChatMessages {
    inner: Arc<ChatMessagesInner>,
}

struct ChatMessagesInner {
    repo: nagent_db::chat_messages::ChatMessages,
    sessions: ChatSessions,
}

impl std::fmt::Debug for ChatMessages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatMessages")
            .field("repo", &"<nagent_db::chat_messages::ChatMessages>")
            .field("sessions", &"<ChatSessions>")
            .finish()
    }
}

impl ChatMessages {
    /// Build a `ChatMessages` from the typed repositories
    /// already owned by [`crate::AppState::chat_messages`].
    pub fn new(repo: nagent_db::chat_messages::ChatMessages, sessions: ChatSessions) -> Self {
        Self {
            inner: Arc::new(ChatMessagesInner { repo, sessions }),
        }
    }

    /// Scoped view bound to `user_id`. Handlers that already hold
    /// an `AuthUser` should prefer this so the `user_id` filter
    /// cannot be dropped.
    pub fn for_user(&self, user_id: Uuid) -> ScopedChatMessages {
        self.inner.repo.for_user(user_id)
    }

    /// Verify the `(user_id, session_id)` binding. The session
    /// mint route (see [`super::sessions`]) bound it earlier;
    /// this helper re-checks the binding AND refreshes
    /// `last_seen_at` on every per-row write. A probing caller
    /// gets a 403 either way.
    pub async fn verify_session(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<(), crate::chat::sessions::ChatSessionError> {
        self.inner
            .sessions
            .touch_and_verify(session_id, user_id)
            .await
    }

    /// Bind a freshly-minted `session_id` to `user_id`. Used by
    /// the fork route (plan C5) to register the new session before
    /// copying the parent's prefix into it.
    pub async fn bind_session(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<(), crate::chat::sessions::ChatSessionError> {
        self.inner.sessions.for_user(user_id).bind(session_id).await
    }
}

/// Response shape for `POST /v1/chat/session/{sid}/messages` /
/// `GET` (single message) / `PATCH`. Mirrors
/// [`MessageRecord`]; the explicit `Serialize` impl keeps the
/// wire shape stable even if the DB row type grows a new field.
#[derive(Debug, Clone, Serialize)]
pub struct MessageResponse {
    pub id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub ts: String,
    pub ordinal: i64,
    pub version: i32,
    /// Ordered block timeline (chat turn timeline UI, phase 4,
    ///): `reasoning` / `text` / `tool` blocks of an
    /// assistant turn, in render order. `None` (omitted) for legacy
    /// rows and non-assistant messages — the client synthesises the
    /// pre-blocks render for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<BlockResponse>>,
}

impl From<MessageRecord> for MessageResponse {
    fn from(r: MessageRecord) -> Self {
        Self {
            id: r.id,
            session_id: r.session_id,
            user_id: r.user_id,
            role: r.role,
            content: r.content,
            model: r.model,
            reasoning: r.reasoning,
            ts: r.ts.to_rfc3339(),
            ordinal: r.ordinal,
            version: r.version,
            blocks: None,
        }
    }
}

/// One block of a persisted assistant turn (phase 4). `payload` is
/// the block text for `reasoning` / `text`, the parsed
/// `{"tool_call_id": "…"}` object for `tool` (the join key into the
/// session's `tool_events` rows).
#[derive(Debug, Clone, Serialize)]
pub struct BlockResponse {
    pub ordinal: i64,
    pub kind: String,
    pub payload: serde_json::Value,
}

impl From<nagent_db::chat_message_blocks::BlockRecord> for BlockResponse {
    fn from(b: nagent_db::chat_message_blocks::BlockRecord) -> Self {
        let payload = if b.kind == "tool" {
            serde_json::from_str(&b.payload)
                .unwrap_or_else(|_| serde_json::Value::String(b.payload.clone()))
        } else {
            serde_json::Value::String(b.payload.clone())
        };
        Self {
            ordinal: b.ordinal,
            kind: b.kind,
            payload,
        }
    }
}

/// Request body for `POST /v1/chat/session/{sid}/messages`. The
/// `id` is server-minted (the client never gets to pick); the
/// `model` is optional and ignored for `role = "user"`. The
/// `reasoning` field carries the model's chain-of-thought trace
/// (from `delta.reasoning` in the upstream SSE stream) so the
/// chat UI can re-render the collapsible thinking pill after a
/// reload; ignored for `role = "user"`.
#[derive(Debug, Deserialize)]
pub struct AppendRequest {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    /// Client-minted message id: when
    /// present the append is an upsert on this id, so a retried
    /// request cannot duplicate the row.
    #[serde(default)]
    pub id: Option<Uuid>,
}

/// Request body for `PATCH /v1/chat/session/{sid}/messages/{mid}`.
/// The `version` is the optimistic-concurrency token the client
/// read from a prior `GET` or `POST` response.
#[derive(Debug, Deserialize)]
pub struct EditRequest {
    pub content: String,
    pub version: i32,
}

/// Query parameters of `GET /v1/chat/session/{sid}/messages` (X1).
#[derive(Debug, Deserialize)]
pub struct ListMessagesQuery {
    /// Case-insensitive content filter (`LIKE %q%`, `%` / `_` escaped
    /// at the repo layer). Empty / whitespace-only = full list. When
    /// present the result is the newest `min(limit, 50)` matches
    /// instead of the whole session.
    #[serde(default)]
    pub q: Option<String>,
}

/// List every message in the session, oldest first. With `?q=` the
/// session is searched instead (X1): newest matches first, capped at
/// 50 full [`MessageRecord`]s.
pub async fn list_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    AxPath(session_id): AxPath<Uuid>,
    axum::extract::Query(query): axum::extract::Query<ListMessagesQuery>,
) -> Result<Response, RouteError> {
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let scoped = state.messages.for_user(user.id);
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>());
    let messages = match q {
        Some(q) => scoped.search(session_id, &q, 50).await?,
        None => scoped.list(session_id).await?,
    };
    let mut out: Vec<MessageResponse> = messages.into_iter().map(MessageResponse::from).collect();
    // Chat turn timeline UI phase 4: attach the persisted block
    // timeline to its assistant message. Legacy rows keep `blocks`
    // `None` — the client renders today's shape for them.
    let blocks = state
        .blocks
        .for_user(user.id)
        .list_for_session(session_id)
        .await?;
    if !blocks.is_empty() {
        let mut grouped: std::collections::HashMap<Uuid, Vec<BlockResponse>> =
            std::collections::HashMap::new();
        for b in blocks {
            grouped.entry(b.message_id).or_default().push(b.into());
        }
        for m in &mut out {
            if let Some(bs) = grouped.remove(&m.id) {
                m.blocks = Some(bs);
            }
        }
    }
    Ok(Json(serde_json::json!({ "data": out })).into_response())
}

/// Query parameters of `GET /v1/chat/search/messages` (S4).
#[derive(Debug, Deserialize)]
pub struct SearchMessagesQuery {
    /// Case-insensitive content filter (`LIKE %q%`). Required;
    /// empty / whitespace-only → 400.
    pub q: String,
}

/// `GET /v1/chat/search/messages?q=...` — cross-session message
/// content search (S4). Searches `chat_messages.content` across ALL
/// the caller's sessions. Returns matches with the parent session's
/// title joined in, newest first, capped at 50. The `user_id` scope
/// on `chat_messages` is the only ownership gate — a foreign user's
/// messages are invisible (empty result, never an error).
pub async fn search_all_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    axum::extract::Query(query): axum::extract::Query<SearchMessagesQuery>,
) -> Result<Response, RouteError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Err(RouteError::BadRequest("q must not be empty".into()));
    }
    let q: String = q.chars().take(200).collect();
    let scoped = state.messages.for_user(user.id);
    let messages = scoped.search_all_sessions(&q, 50).await?;

    // Join session titles for display: one list call covers every
    // matched session. Untitled sessions degrade to "New chat"
    // rather than failing the whole search.
    let summaries = state
        .sessions
        .for_user(user.id)
        .list_filtered(500, None, true)
        .await?;
    let mut titles: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    for row in summaries {
        let title = if row.title.trim().is_empty() {
            "New chat".to_string()
        } else {
            row.title
        };
        titles.insert(row.id, title);
    }

    let data: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            let snippet: String = m.content.chars().take(200).collect();
            serde_json::json!({
                "id": m.id.to_string(),
                "session_id": m.session_id.to_string(),
                "session_title": titles.get(&m.session_id).cloned().unwrap_or_else(|| "New chat".into()),
                "role": m.role,
                "snippet": snippet,
                "ts": m.ts.to_rfc3339(),
            })
        })
        .collect();

    Ok(Json(serde_json::json!({ "data": data, "count": data.len() })).into_response())
}

/// `GET /v1/chat/session/{sid}/todos` — the session's current
/// `todo_write` checklist: the in-memory store snapshot that hydrates the chat todo
/// strip and the inline checklist cards. An empty store (server
/// restart, no list yet) yields empty `items` — never an error.
/// Same `(user, session)` binding check as `list_handler`.
pub async fn todos_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    AxPath(session_id): AxPath<Uuid>,
) -> Result<Response, RouteError> {
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let items = match state.todo_store.as_ref() {
        Some(store) => store
            .read(user.id, session_id)
            .map(|todos| todos.items)
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let completed = items
        .iter()
        .filter(|i| i.status == nagent_agents::agents::todo_store::TodoStatus::Completed)
        .count();
    let progress = format!("{completed}/{} completed", items.len());
    Ok(Json(serde_json::json!({
        "data": { "items": items, "progress": progress }
    }))
    .into_response())
}

/// `GET /v1/chat/session/{sid}/tool-events` — the persisted tool-call
/// trace for the session, oldest first. `content_full`
/// is the raw payload shown to the human; `content_llm` is what entered
/// the model's context. Same `(user, session)` binding check as
/// `list_handler`.
pub async fn tool_events_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    AxPath(session_id): AxPath<Uuid>,
) -> Result<Response, RouteError> {
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let events = state.tool_events.for_user(user.id).list(session_id).await?;
    let out: Vec<serde_json::Value> = events
        .into_iter()
        .map(|e| {
            serde_json::json!({
                "id": e.id,
                "ordinal": e.ordinal,
                "tool_call_id": e.tool_call_id,
                "name": e.name,
                "ok": e.ok,
                "content_full": e.content_full,
                "content_llm": e.content_llm,
                "duration_ms": e.duration_ms,
                "decision": e.decision,
                "ts": e.ts.to_rfc3339(),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "data": out })).into_response())
}

/// Append a new message. The server mints the id and the
/// `ordinal`; the client just provides `role`, `content`, and
/// the optional `model`.
pub async fn append_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    AxPath(session_id): AxPath<Uuid>,
    Json(req): Json<AppendRequest>,
) -> Result<Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let role = req.role.trim().to_string();
    if !matches!(role.as_str(), "user" | "assistant" | "system") {
        return Err(RouteError::BadRequest(format!("invalid role: {role}")));
    }
    if req.content.is_empty() {
        return Err(RouteError::BadRequest("content must not be empty".into()));
    }
    let scoped = state.messages.for_user(user.id);
    let record = match req.id {
        Some(id) => {
            scoped
                .append_or_get(
                    session_id,
                    NewMessage {
                        id,
                        role: role.clone(),
                        content: req.content,
                        model: req.model,
                        reasoning: req.reasoning,
                        tool_calls: None,
                    },
                )
                .await?
        }
        None => {
            scoped
                .append(
                    session_id,
                    NewMessage {
                        id: Uuid::new_v4(),
                        role: role.clone(),
                        content: req.content,
                        model: req.model,
                        reasoning: req.reasoning,
                        tool_calls: None,
                    },
                )
                .await?
        }
    };
    Ok((StatusCode::CREATED, Json(MessageResponse::from(record))).into_response())
}

/// Edit a single message in place. The `version` in the body is
/// the optimistic-concurrency token: a stale edit returns 409
/// and the row is left untouched.
pub async fn edit_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    AxPath((session_id, message_id)): AxPath<(Uuid, Uuid)>,
    Json(req): Json<EditRequest>,
) -> Result<Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let record = state
        .messages
        .for_user(user.id)
        .edit(session_id, message_id, &req.content, req.version)
        .await?;
    Ok(Json(MessageResponse::from(record)).into_response())
}

/// Delete a single message. Returns 204 on success, 404 if the
/// row is missing, 403 if it is owned by a different user.
pub async fn delete_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    AxPath((session_id, message_id)): AxPath<(Uuid, Uuid)>,
) -> Result<Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    state
        .messages
        .for_user(user.id)
        .delete(session_id, message_id)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Delete the last assistant message (if any). The browser then
/// re-streams the reply through the existing
/// `POST /v1/chat/completions` path with the same user turn the
/// previous reply was based on. Returns 204 on success and 404
/// when there is nothing to regenerate (no assistant row).
pub async fn regenerate_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    AxPath(session_id): AxPath<Uuid>,
) -> Result<Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    // The last row is the candidate to drop. The plan only
    // supports "regenerate the last assistant" so we additionally
    // gate on `role = 'assistant'` — if the most recent row is a
    // user turn (because the user sent another turn before
    // clicking 🔁) the route returns 404 and the UI falls back
    // to the edit flow.
    let last = state
        .messages
        .for_user(user.id)
        .last_ordinal(session_id)
        .await?;
    let Some((last_id, _ordinal, last_role)) = last else {
        return Err(RouteError::Message(MessageError::NotFound(
            Uuid::nil(),
            session_id,
        )));
    };
    if last_role != "assistant" {
        return Err(RouteError::Message(MessageError::NotFound(
            last_id, session_id,
        )));
    }
    state
        .messages
        .for_user(user.id)
        .delete(session_id, last_id)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Request body for `POST /v1/chat/session/{sid}/fork`. All
/// fields optional — an empty body `{}` forks the whole session.
#[derive(Debug, Deserialize)]
pub struct ForkRequest {
    /// When set, only messages up to and including this one are
    /// copied into the new session. Unknown id → 404.
    pub up_to_message_id: Option<Uuid>,
}

/// Response shape of `POST /v1/chat/session/{sid}/fork`.
#[derive(Debug, Clone, Serialize)]
pub struct ForkResponse {
    /// The freshly-minted + bound session id the caller should
    /// switch to.
    pub id: Uuid,
    pub source_session_id: Uuid,
    /// Number of message rows copied into the new session.
    pub copied: usize,
}

/// Create a new chat session whose history is the truncated
/// parent (conversation forking, plan C5). The server mints
/// AND binds the new session id (same SEV 2 contract as the
/// mint route), copies the prefix of `:sid` into it, and
/// returns the new id. The parent session is left untouched.
pub async fn fork_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    headers: HeaderMap,
    AxPath(session_id): AxPath<Uuid>,
    Json(req): Json<ForkRequest>,
) -> Result<Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    state
        .messages
        .verify_session(user.id, session_id)
        .await
        .map_err(RouteError::from)?;
    let new_id = Uuid::new_v4();
    state
        .messages
        .bind_session(user.id, new_id)
        .await
        .map_err(RouteError::from)?;
    let copied = state
        .messages
        .for_user(user.id)
        .fork_into(session_id, new_id, req.up_to_message_id)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ForkResponse {
            id: new_id,
            source_session_id: session_id,
            copied,
        }),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_owned_error_maps_to_403() {
        // Same security property as `chat::sessions::RouteError`:
        // a probing caller cannot tell `NotFound` from `NotOwned`
        // — both surface as a 403 in the `IntoResponse` impl.
        let e = MessageError::NotOwned(Uuid::new_v4(), Uuid::new_v4());
        let resp = RouteError::from(e).into_response();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn version_mismatch_maps_to_409() {
        let e = MessageError::VersionMismatch(Uuid::new_v4(), 1, 2);
        let resp = RouteError::from(e).into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn bad_role_maps_to_400() {
        let e = MessageError::BadRole("tool".into());
        let resp = RouteError::from(e).into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}

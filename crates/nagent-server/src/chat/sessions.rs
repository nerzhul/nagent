//! `chat_sessions` — server-bound chat session id binding.
//!
//! General-purpose module: lives at the crate root because the
//! concept is broader than the documents feature (a future plan
//! may scope agent conversations or chat-history entries to a
//! chat session too). The `documents` feature was the first
//! consumer; the SEV 2 audit flagged that
//! `X-Chat-Session-Id` was fully client-controlled and pushed
//! for a server-minted binding table.
//!
//! ## How the binding works
//!
//! 1. The UI session id IS the server session id (plan
//!    1796922474025 phase 2): the browser lists sessions via
//!    `GET /v1/chat/sessions`, mints new ones with
//!    `POST /v1/chat/session`, and uses the id on every
//!    subsequent `/v1/documents*` and `/v1/chat/completions`
//!    request via the `X-Chat-Session-Id` header. Nothing chat-
//!    related is stored in localStorage anymore.
//! 2. Every documents route / agent invocation validates
//!    `(current_user, X-Chat-Session-Id)` against `chat_sessions`
//!    and rejects mismatches with `403 Forbidden` — a user
//!    cannot reach docs uploaded in another user's session.
//!
//! ## Why not just store the id in the auth cookie?
//!
//! Because each browser tab is a different chat session (the UI
//! uses a per-tab UUID as the chat session key) and the auth
//! cookie is shared across tabs. A table that binds
//! `(user_id, chat_session_id)` lets multiple tabs coexist
//! without one tab's docs leaking to the others.
//!
//! the SQL and the binding primitives live in
//! `nagent_db::chat_sessions`; this module only owns the HTTP
//! handler + the `axum` state wrapper.

use std::sync::Arc;

use axum::response::IntoResponse;
pub use nagent_db::chat_sessions::ChatSessionError;
use nagent_db::chat_sessions::ScopedChatSessions;
use serde::Serialize;
use uuid::Uuid;

/// HTTP error wrapper around [`ChatSessionError`]. The orphan
/// rule forbids `impl IntoResponse for ChatSessionError` (the
/// error type lives in `nagent_db`), so the routes use this
/// newtype as the response error.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error(transparent)]
    Chat(#[from] ChatSessionError),
    #[error("forbidden")]
    Forbidden,
}

impl axum::response::IntoResponse for RouteError {
    fn into_response(self) -> axum::response::Response {
        use axum::http::StatusCode;
        let (status, msg) = match &self {
            RouteError::Forbidden => (StatusCode::FORBIDDEN, "forbidden".to_string()),
            RouteError::Chat(ChatSessionError::NotFound) => {
                (StatusCode::NOT_FOUND, "chat session not found".to_string())
            }
            RouteError::Chat(ChatSessionError::NotBound(_, _)) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "chat sessions unavailable".to_string(),
            ),
            RouteError::Chat(ChatSessionError::Sqlx(_)) => {
                tracing::error!(error = %self, "chat_sessions DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "chat sessions DB error".to_string(),
                )
            }
        };
        axum::response::IntoResponse::into_response((status, msg))
    }
}

/// Cheap to clone (the inner `Arc` wraps a `nagent_db::Db`).
#[derive(Clone)]
pub struct ChatSessions {
    inner: Arc<ChatSessionsInner>,
}

struct ChatSessionsInner {
    repo: nagent_db::chat_sessions::ChatSessions,
}

impl std::fmt::Debug for ChatSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatSessions")
            .field("repo", &"<nagent_db::chat_sessions::ChatSessions>")
            .finish()
    }
}

impl ChatSessions {
    pub fn new(repo: nagent_db::chat_sessions::ChatSessions) -> Self {
        Self {
            inner: Arc::new(ChatSessionsInner { repo }),
        }
    }

    pub async fn bind(&self, session_id: Uuid, user_id: Uuid) -> Result<(), ChatSessionError> {
        self.inner.repo.bind(session_id, user_id).await
    }

    /// Verify `session_id` is bound to `user_id` AND refresh its
    /// `last_seen_at`. Returns `Err(NotBound)` when the row is
    /// missing OR bound to a different user — the route layer
    /// maps both to `403 Forbidden` (same response shape so a
    /// probing caller cannot tell the difference).
    pub async fn touch_and_verify(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), ChatSessionError> {
        self.inner.repo.touch_and_verify(session_id, user_id).await
    }

    /// Return a scoped view of the repository bound to `user_id`.
    /// Route handlers that already hold an `AuthUser` should
    /// prefer this so the `user_id` filter cannot be dropped.
    pub fn for_user(&self, user_id: Uuid) -> ScopedChatSessions {
        self.inner.repo.for_user(user_id)
    }
}

/// Response shape of `POST /v1/chat/session`. The browser caches
/// the `id` in localStorage and reuses it across page reloads
/// until the server returns `403` (which then triggers a re-mint).
#[derive(Debug, Clone, Serialize)]
pub struct ChatSessionResponse {
    pub id: Uuid,
}

/// Response shape of `GET /v1/chat/sessions` — one entry per session
/// owned by the caller. The list
/// is `for_user`-scoped at the repo layer, so another user's session
/// can never appear here.
#[derive(Debug, Clone, Serialize)]
pub struct ChatSessionSummaryResponse {
    pub id: Uuid,
    pub created_at: String,
    pub last_seen_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<Uuid>,
    /// Migration 0028; empty string when not derived yet.
    #[serde(default)]
    pub title: String,
    /// Migration 0035: the chat-session
    /// worktree binding — `{"dest": …, "name": …}` when the session
    /// has a worktree, absent otherwise. The composer badge reads it
    /// to show the active worktree branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<serde_json::Value>,
    /// Migration 0040 (X1): archive flag — the sidebar groups
    /// archived sessions into a collapsible section.
    pub archived: bool,
}

/// Query parameters of `GET /v1/chat/sessions` (X1).
#[derive(Debug, serde::Deserialize)]
pub struct ListSessionsQuery {
    /// Case-insensitive title filter (`LIKE %q%`, `%` / `_` escaped
    /// at the repo layer). Empty / whitespace-only = no filter.
    #[serde(default)]
    pub q: Option<String>,
    /// When true the result includes archived sessions; when false
    /// (default) they are dropped. The sidebar fetches with `true`
    /// once and splits client-side.
    #[serde(default)]
    pub include_archived: Option<bool>,
}

/// HTTP handler for `GET /v1/chat/sessions`. Returns the caller's
/// sessions, most recently active first (capped). Optional `q`
/// filters by title (X1); `include_archived=true` keeps archived
/// sessions in the result (default: they are dropped).
pub async fn list_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    axum::extract::Query(query): axum::extract::Query<ListSessionsQuery>,
) -> Result<axum::Json<serde_json::Value>, RouteError> {
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(100).collect::<String>());
    let include_archived = query.include_archived.unwrap_or(false);
    let rows = state
        .sessions
        .for_user(user.id)
        .list_filtered(100, q.as_deref(), include_archived)
        .await?;
    let data: Vec<ChatSessionSummaryResponse> = rows
        .into_iter()
        .map(|r| ChatSessionSummaryResponse {
            id: r.id,
            created_at: r.created_at.to_rfc3339(),
            last_seen_at: r.last_seen_at.to_rfc3339(),
            llm_provider: r.llm_provider,
            sandbox_id: r.sandbox_id,
            title: r.title,
            worktree: r
                .worktree
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok()),
            archived: r.archived,
        })
        .collect();
    let count = data.len();
    Ok(axum::Json(
        serde_json::json!({ "data": data, "count": count }),
    ))
}

/// HTTP handler for `POST /v1/chat/session`. The browser calls
/// this on page load (and whenever the previous id was rejected
/// with 403) to get a server-minted UUID bound to the
/// authenticated user.
///
/// The route is gated by `RequireAuth` like every other
/// `/v1/documents*` route — `AuthUser.id` becomes the binding
/// key on `chat_sessions.user_id`. The handler is mounted on
/// the documents router so it shares the same auth envelope
/// without duplicating the middleware stack; the state type
/// is `DocumentHandlerState` (which embeds the full
/// `Arc<AppState>` under `.app`).
///
/// # Wire shape
///
/// ```http
/// POST /v1/chat/session
/// Cookie: nagent_session=<id>
/// x-csrf-token: <csrf>
///
/// {"id": "01234567-89ab-cdef-0123-456789abcdef"}
/// ```
pub async fn mint_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
) -> Result<axum::Json<ChatSessionResponse>, RouteError> {
    // SEV 2 fix: server-bound chat session id. We mint a fresh
    // UUID v4 server-side (the browser is not allowed to pick)
    // and bind it to the authenticated user. The browser adopts
    // the returned id as its UI session id and reuses it until
    // the server rejects it with 403 (e.g. logout from another
    // tab).
    let id = uuid::Uuid::new_v4();
    state.sessions.for_user(user.id).bind(id).await?;
    Ok(axum::Json(ChatSessionResponse { id }))
}

#[derive(Debug, serde::Deserialize)]
pub struct RenameSessionBody {
    pub title: String,
}

/// Body of `PATCH /v1/chat/session/{sid}/archive` (X1).
#[derive(Debug, serde::Deserialize)]
pub struct ArchiveSessionBody {
    /// `true` archives the session, `false` un-archives it.
    pub archived: bool,
}

#[derive(Debug, serde::Deserialize)]
pub struct SidPath {
    pub sid: String,
}

/// `PATCH /v1/chat/session/{sid}/title {title}` — rename a session
/// (the baseline migration; the title lives server-side now that the browser
/// no longer stores session metadata). CSRF on the mutation;
/// `(user, session)` binding verified through the scoped repo, so a
/// foreign session is an indistinguishable 404.
pub async fn rename_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<SidPath>,
    axum::Json(body): axum::Json<RenameSessionBody>,
) -> Result<axum::response::Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    let title = body.title.trim();
    if title.is_empty() || title.len() > 200 {
        return Ok((
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "error": "title must be 1..=200 chars" })),
        )
            .into_response());
    }
    let updated = state
        .sessions
        .for_user(user.id)
        .set_title(&path.sid, title)
        .await?;
    if updated == 0 {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "chat session not found" })),
        )
            .into_response());
    }
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// `PATCH /v1/chat/session/{sid}/archive {archived}` — archive or
/// un-archive a session (the baseline migration, X1). Archiving is a sidebar
/// grouping only: messages, worktree binding and the
/// `(user, session)` binding all stay intact, so an archived session
/// is still reachable via `touch_and_verify` and restorable with
/// `archived = false`. CSRF on the mutation; scoped repo makes a
/// foreign session an indistinguishable 404.
pub async fn archive_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<SidPath>,
    axum::Json(body): axum::Json<ArchiveSessionBody>,
) -> Result<axum::response::Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    let updated = state
        .sessions
        .for_user(user.id)
        .set_archived(&path.sid, body.archived)
        .await?;
    if updated == 0 {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "chat session not found" })),
        )
            .into_response());
    }
    // PM2 ensure-digest (plan 1797586592010 §3.1, §5.3): a successful
    // `archived = true` fills a MISSING digest best-effort. The flag
    // update is already committed — the digest generation runs
    // detached so the archive response never waits for an LLM call,
    // and any failure is logged content-free without rolling back the
    // archive. Unarchive does nothing; the manual
    // `POST …/digest` route remains available for retry.
    if body.archived
        && let (Some(svc), Ok(sid)) = (
            state.session_digests.clone(),
            uuid::Uuid::parse_str(&path.sid),
        )
    {
        let user_id = user.id;
        tokio::spawn(async move {
            match svc.ensure_digest(user_id, sid, false).await {
                crate::session_digests::DigestOutcome::Written(digest_id) => {
                    tracing::debug!(
                        session_id = %sid,
                        digest_id = %digest_id,
                        "archive: missing session digest filled"
                    );
                }
                other => {
                    tracing::debug!(
                        session_id = %sid,
                        outcome = ?other,
                        "archive: session digest not written"
                    );
                }
            }
        });
    }
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /v1/chat/session/{sid}` — delete a session and its
/// messages (cascade, the baseline migration). CSRF on the mutation; scoped
/// repo makes a foreign session an indistinguishable 404.
pub async fn delete_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<SidPath>,
) -> Result<axum::response::Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    let sid = uuid::Uuid::parse_str(&path.sid).ok();
    // deleting a session also
    // removes its chat worktree. The disk cleanup runs first (it
    // reads the `worktree` + `sandbox_id` rows, which the DELETE
    // below is about to drop) and is fully scoped by `user_id`, so a
    // foreign session id cleans nothing and deletes nothing.
    if let (Some(sid), Some(sb)) = (sid, state.sandboxes.as_ref()) {
        crate::sandboxes::chat_worktree::cleanup_session_worktree(
            &sb.store,
            Some(sb),
            user.id,
            sid,
        )
        .await;
    }
    let deleted = state.sessions.for_user(user.id).delete(&path.sid).await?;
    if deleted == 0 {
        return Ok((
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "chat session not found" })),
        )
            .into_response());
    }
    // In-memory cascade (P2-5): drop the session's pending approvals,
    // session overrides and discovered-tool set so the two in-memory
    // stores do not retain entries for deleted sessions. Only runs
    // after the scoped DELETE succeeded, so a foreign session id
    // clears nothing.
    if let Some(sid) = sid {
        state.permission_store.clear_session(sid);
        state.discovered_tools.clear_session(sid);
    }
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

/// `POST /v1/chat/session/{sid}/compact` — flag the session so its
/// next chat turn compacts the history once, regardless of
/// `auto_compact_threshold_pct`. This is the context pill's one-click
/// action when `context_usage` reports `suggest_compact`. CSRF on
/// the mutation; the `(user, session)` binding is verified through
/// `touch_and_verify`, so a foreign session is an indistinguishable
/// 404/503 like every other per-session route.
pub async fn compact_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<SidPath>,
    compact_requests: crate::state::CompactRequests,
) -> Result<axum::response::Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    let sid = uuid::Uuid::parse_str(&path.sid)
        .map_err(|_| RouteError::Chat(ChatSessionError::NotFound))?;
    state.sessions.touch_and_verify(sid, user.id).await?;
    if let Ok(mut set) = compact_requests.lock() {
        set.insert(sid);
    }
    Ok((
        axum::http::StatusCode::ACCEPTED,
        axum::Json(serde_json::json!({ "ok": true })),
    )
        .into_response())
}

/// `POST /v1/chat/session/{sid}/digest` — the PM2 manual session
/// digest (plan 1797586592010 §5.3). "On-demand always means explicit
/// refresh": the handler summarizes the owned session and upserts its
/// automatic digest, then returns the digest detail. CSRF +
/// `touch_and_verify`; a foreign / missing session is an
/// indistinguishable 404.
///
/// Status contract (plan §5.3):
/// - `409` — no project sandbox is attached (digests are
///   project-scoped), the session has no summarizable messages, or
///   the user's memory opt-in is off;
/// - `503` — the digest subsystem (writer / vault key / service) or
///   the LLM is unavailable;
/// - `502` — the upstream summarizer failed or produced nothing usable;
/// - `200` — the digest detail (credential-scanned like every browser
///   detail surface).
pub async fn digest_handler(
    axum::extract::State(state): axum::extract::State<crate::ChatSessionsState>,
    axum::Extension(user): axum::Extension<crate::auth::session::AuthUser>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<SidPath>,
) -> Result<axum::response::Response, RouteError> {
    crate::auth::middleware::check_csrf(&headers, &user).map_err(|_| RouteError::Forbidden)?;
    let sid = uuid::Uuid::parse_str(&path.sid)
        .map_err(|_| RouteError::Chat(ChatSessionError::NotFound))?;
    // `touch_and_verify` refreshes `last_seen_at` and refuses foreign
    // / missing / unbound sessions; the plan (§5.3) maps that whole
    // family to an indistinguishable 404 here (the compact route's
    // 503-for-NotBound quirk does not apply to this route).
    state
        .sessions
        .touch_and_verify(sid, user.id)
        .await
        .map_err(|e| match e {
            ChatSessionError::NotFound | ChatSessionError::NotBound(_, _) => {
                RouteError::Chat(ChatSessionError::NotFound)
            }
            other => RouteError::Chat(other),
        })?;
    let Some(svc) = state.session_digests.clone() else {
        return Ok((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "error": "session digest subsystem unavailable (LLM_ALLOW_USER_MEMORY or credentials key)"
            })),
        )
            .into_response());
    };
    let outcome = svc.ensure_digest(user.id, sid, true).await;
    use crate::session_digests::DigestOutcome;
    let digest_id = match outcome {
        DigestOutcome::Written(id) => id,
        DigestOutcome::NoProject => {
            return Ok((
                axum::http::StatusCode::CONFLICT,
                axum::Json(serde_json::json!({
                    "error": "no project attached to this session — digests are project-scoped; attach a sandbox first"
                })),
            )
                .into_response());
        }
        DigestOutcome::NoMessages => {
            return Ok((
                axum::http::StatusCode::CONFLICT,
                axum::Json(serde_json::json!({
                    "error": "session has no messages to summarize yet"
                })),
            )
                .into_response());
        }
        DigestOutcome::MemoryDisabled => {
            return Ok((
                axum::http::StatusCode::CONFLICT,
                axum::Json(serde_json::json!({
                    "error": "memory is disabled in user preferences — enable it in Settings → Privacy first"
                })),
            )
                .into_response());
        }
        DigestOutcome::Unavailable | DigestOutcome::Skipped => {
            return Ok((
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "error": "session digest subsystem unavailable"
                })),
            )
                .into_response());
        }
        DigestOutcome::SummarizeFailed => {
            return Ok((
                axum::http::StatusCode::BAD_GATEWAY,
                axum::Json(serde_json::json!({
                    "error": "the summarizer failed or produced nothing usable — retry"
                })),
            )
                .into_response());
        }
    };
    match svc.digest_detail(user.id, digest_id).await {
        Ok(Some(detail)) => Ok(axum::Json(detail).into_response()),
        Ok(None) => Ok((
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "digest not found" })),
        )
            .into_response()),
        Err(crate::session_digests::DigestDetailError::CredentialRefused(kind)) => {
            // The label never contains the matched value (AGENTS.md §6).
            tracing::warn!(
                session_id = %sid,
                detector = kind,
                "digest detail refused: content matches a credential marker"
            );
            Ok((
                axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                axum::Json(serde_json::json!({
                    "error": format!("digest content matches {kind} — it was not stored for safety; forget it and retry")
                })),
            )
                .into_response())
        }
        Err(crate::session_digests::DigestDetailError::Db(e)) => {
            tracing::error!(error = %e, "digest detail read failed");
            Ok((
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({ "error": "digest detail read failed" })),
            )
                .into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_bound_error_carries_ids_in_message() {
        let session = Uuid::nil();
        let user = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap();
        let e = ChatSessionError::NotBound(session, user);
        let s = e.to_string();
        assert!(s.contains("not bound"));
        assert!(s.contains(&user.to_string()));
    }
}

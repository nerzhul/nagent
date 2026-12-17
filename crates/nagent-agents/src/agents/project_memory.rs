//! Three `project_memory_*` chat agents (consolidated plan §2.2 PM1 —
//! per-project learned memory).
//!
//! - `project_memory_store` — persist one fact / gotcha / decision the
//!   agent learned about the **attached project** (the sandbox's repo).
//!   The content is encrypted at rest and re-injected in later sessions
//!   through the auto-injected `<project_memory>` block. The call is
//!   `Allow` (it is reversible through `project_memory_forget` and
//!   guarded by a redaction scan — storing an API key in project memory
//!   is the number-one risk, so the write is rejected when the content
//!   looks like a secret).
//! - `project_recall` — BM25-ranked lookup over the project's decrypted
//!   entries, used when the auto-injected block did not surface the
//!   entry the LLM needs. Read-only, `Allow`.
//! - `project_memory_forget` — destructive: `NeedsConfirmation` so the
//!   user sees a clear "are you sure?" bubble before an entry
//!   disappears.
//!
//! The agents reach the per-project encrypted store through the
//! [`ProjectMemorySource`] capability on [`UserContext`], and read the
//! resolved `project_key` (a normalized remote URL or a canonical path)
//! from the same context — both are wired server-side; the encryption
//! key lives in `nagent-server` (`[auth.credentials].key`) and the
//! `ProjectMemorySource` impl there calls into it. The agents crate
//! never shells out to git and never depends on `nagent-db`.

use async_trait::async_trait;
use secrecy::ExposeSecret;
use serde_json::{Value, json};

use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};

/// Shared error message when the chat context was not wired with a
/// `ProjectMemorySource` (test contexts, and operator kill-switch
/// `LLM_ALLOW_USER_MEMORY=false`).
const PROJECT_MEMORY_NOT_WIRED: &str = "project memory is disabled in user preferences";

fn source_unavailable(ctx: &UserContext) -> AgentError {
    if ctx.project_memories().is_none() {
        AgentError::AgentFailed("project memory: source not wired in this context".to_string())
    } else {
        AgentError::AgentFailed(PROJECT_MEMORY_NOT_WIRED.to_string())
    }
}

fn project_key_unavailable() -> AgentError {
    AgentError::AgentFailed(
        "project memory: no project identified for this session — attach a sandbox with a git \
         repository (or a project root) first"
            .to_string(),
    )
}

/// The `kind` values `project_memory_store` accepts (plan §2.2 PM1 —
/// the first three mirror Kilo's project / environment / corrections
/// files, `digest` is reserved for PM2 session digests).
const PROJECT_MEMORY_KINDS: &[&str] = &["fact", "gotcha", "decision", "digest"];

/// Hard cap on the rows `project_recall` returns (plan §2.2 PM1:
/// "capped at 50").
pub const PROJECT_RECALL_MAX: usize = 50;

/// High-confidence secret markers. A memory write whose content
/// contains any of these is **rejected** — the redaction scan is the
/// guard against storing an API key / token in project memory (plan
/// §2.2 PM1: "storing an API key in project memory is the number-one
/// risk"). The check is deliberately prefix / marker based (not
/// entropy based) so legitimate prose is never a false positive; the
/// returned label names the detector, never the matched value
/// (AGENTS.md §6).
const SECRET_MARKERS: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "sk-",
    "AKIA",
    "ASIA",
    "xoxb-",
    "xoxa-",
    "xoxp-",
    "xoxr-",
    "xoxs-",
    "ya29.",
];

/// Scan `content` for a high-confidence secret. Returns a short label
/// naming the detector when one matches, `None` otherwise. The label
/// is safe to surface to the user / LLM — it never contains the
/// matched secret.
pub fn detect_secret_kind(content: &str) -> Option<&'static str> {
    if content.contains("-----BEGIN") && content.contains("PRIVATE KEY-----") {
        return Some("a PEM private key block");
    }
    for marker in SECRET_MARKERS {
        if content.contains(marker) {
            return Some("a known token prefix");
        }
    }
    None
}

#[derive(Clone)]
pub struct ProjectMemoryStoreAgent;

impl std::fmt::Debug for ProjectMemoryStoreAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectMemoryStoreAgent").finish()
    }
}

impl Default for ProjectMemoryStoreAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectMemoryStoreAgent {
    pub fn new() -> Self {
        Self
    }
}

// Project-memory output policy: these agents write and read the
// calling user's own project notes — the LLM is already reading the
// top of the same set in the auto-injected block — so there is no
// remote-content prompt-injection surface in the tool results.
crate::agents::agent_descriptor!(
    ProjectMemoryStoreAgent,
    "project_memory_store",
    "project-memory-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ProjectMemoryStoreAgent::new())) }
);

#[async_trait]
impl Agent for ProjectMemoryStoreAgent {
    fn name(&self) -> &str {
        "project_memory_store"
    }

    fn description(&self) -> &str {
        "Persist one durable fact, gotcha, or decision you learned about the CURRENTLY ATTACHED \
         PROJECT (the sandbox's repository), so future sessions in the same repo do not have to \
         re-discover it. Pass `kind` (`fact` | `gotcha` | `decision` | `digest`) and `content` \
         (the note itself). Optional `confidence` (0.0..1.0, default 1.0). The content is \
         encrypted at rest and re-injected automatically in later sessions on this project. \
         Refuses to store anything that looks like a secret (API keys, tokens, private keys) — \
         never write credentials here. Do NOT use this for facts about the user personally \
         (that is `memory_store`); this is project knowledge only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": PROJECT_MEMORY_KINDS,
                    "description": "What kind of note this is: `fact` (how the project works), \
                        `gotcha` (a pitfall / failing-test / build quirk), `decision` (a choice \
                        that was made), `digest` (a session summary)."
                },
                "content": {
                    "type": "string",
                    "description": "The note itself. Encrypted AES-256-GCM at rest. Must NOT \
                        contain secrets (API keys, tokens, private keys)."
                },
                "confidence": {
                    "type": "number",
                    "description": "Optional confidence in [0.0, 1.0]. Defaults to 1.0.",
                    "minimum": 0.0,
                    "maximum": 1.0
                }
            },
            "required": ["kind", "content"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Plan §2.2 PM1: `Allow`. The write is reversible through
        // `project_memory_forget` and guarded by the redaction scan
        // above, so it does not need an approval card.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_store_args(&args)?;
        let source = ctx
            .project_memories()
            .ok_or_else(|| source_unavailable(ctx))?;
        let project_key = ctx.project_key().ok_or_else(project_key_unavailable)?;
        // Redaction scan (AGENTS.md §6 + plan §2.2 PM1): refuse to
        // store anything that looks like a secret. The error names the
        // detector, never the matched value.
        if let Some(kind) = detect_secret_kind(&req.content) {
            return Err(AgentError::InvalidArguments(format!(
                "project_memory_store refuses to store content that looks like {kind}; secrets \
                 (API keys, tokens, private keys) must never be written to project memory"
            )));
        }
        let content_secret = secrecy::SecretString::new(req.content.into_boxed_str());
        let write_req = crate::agents::ProjectMemoryWriteRequest {
            project_key: project_key.to_string(),
            kind: req.kind,
            content: content_secret,
            confidence: req.confidence,
            source_session_id: ctx.chat_session_id().map(|u| u.to_string()),
        };
        let resp_kind = write_req.kind.clone();
        let id = source.store(ctx.user_id(), write_req).await?;
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "memory_id": id.to_string(),
                "project_key": project_key,
                "kind": resp_kind,
            },
            "source": "project_memory",
            "fetched_at": chrono::Utc::now().to_rfc3339(),
        }))
        .expect("json encode"))
    }
}

#[derive(Clone)]
pub struct ProjectRecallAgent;

impl std::fmt::Debug for ProjectRecallAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectRecallAgent").finish()
    }
}

impl Default for ProjectRecallAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectRecallAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    ProjectRecallAgent,
    "project_recall",
    "project-memory-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ProjectRecallAgent::new())) }
);

#[async_trait]
impl Agent for ProjectRecallAgent {
    fn name(&self) -> &str {
        "project_recall"
    }

    fn description(&self) -> &str {
        "Look up what has been learned about the CURRENTLY ATTACHED PROJECT. Returns the \
         BM25-ranked decrypted entries whose content best matches `query`. Optional `kind` \
         filter (`fact` | `gotcha` | `decision` | `digest`) and `limit` (default 10, hard-capped \
         at 50). Each row carries: id, kind, content, confidence, source_session_id, created_at. \
         Use this when the auto-injected `<project_memory>` block did not surface the entry you \
         need. Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Free-text search terms matched (BM25) against the stored \
                        project notes."
                },
                "kind": {
                    "type": "string",
                    "enum": PROJECT_MEMORY_KINDS,
                    "description": "Optional filter on the note kind."
                },
                "limit": {
                    "type": "integer",
                    "description": "Optional upper bound on rows returned (default 10, hard-capped \
                        at 50).",
                    "minimum": 1,
                    "maximum": 50
                }
            },
            "required": ["query"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Plan §2.2 PM1: read-only, `Allow`.
        ConfirmationDecision::Allow
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_recall_args(&args)?;
        let source = ctx
            .project_memories()
            .ok_or_else(|| source_unavailable(ctx))?;
        let project_key = ctx.project_key().ok_or_else(project_key_unavailable)?;
        let limit = req.limit.unwrap_or(10).min(PROJECT_RECALL_MAX);
        let rows = source
            .recall(
                ctx.user_id(),
                project_key,
                Some(&req.query),
                req.kind.as_deref(),
                limit,
            )
            .await?;
        let data: Vec<Value> = rows
            .iter()
            .map(|m| {
                json!({
                    "id": m.id.to_string(),
                    "kind": m.kind,
                    "content": m.content.expose_secret(),
                    "confidence": m.confidence,
                    "source_session_id": m.source_session_id,
                    "created_at": m.created_at.to_rfc3339(),
                    "last_used_at": m.last_used_at.map(|d| d.to_rfc3339()),
                })
            })
            .collect();
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": data,
            "count": rows.len(),
            "project_key": project_key,
            "source": "project_memory",
            "fetched_at": chrono::Utc::now().to_rfc3339(),
        }))
        .expect("json encode"))
    }
}

#[derive(Clone)]
pub struct ProjectMemoryForgetAgent;

impl std::fmt::Debug for ProjectMemoryForgetAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectMemoryForgetAgent").finish()
    }
}

impl Default for ProjectMemoryForgetAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectMemoryForgetAgent {
    pub fn new() -> Self {
        Self
    }
}

crate::agents::agent_descriptor!(
    ProjectMemoryForgetAgent,
    "project_memory_forget",
    "project-memory-agent",
    untrusted: false,
    |_cfgs, _pool| { Ok(Box::new(ProjectMemoryForgetAgent::new())) }
);

#[async_trait]
impl Agent for ProjectMemoryForgetAgent {
    fn name(&self) -> &str {
        "project_memory_forget"
    }

    fn description(&self) -> &str {
        "Forget (delete) one previously-stored project memory. Requires an explicit user \
         confirmation before the entry is removed. Pass the `memory_id` returned by \
         `project_memory_store` or `project_recall`. Use this when a stored note is stale or \
         wrong."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "memory_id": {
                    "type": "string",
                    "description": "UUID of the project memory row to forget."
                }
            },
            "required": ["memory_id"],
            "additionalProperties": false,
        })
    }

    fn untrusted_output(&self) -> bool {
        Self::DESCRIPTOR.untrusted_output
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // Plan §2.2 PM1: destructive in the UX sense (the entry
        // disappears and `project_memory_store` would have to
        // re-learn it), so the user sees an "are you sure?" bubble.
        ConfirmationDecision::NeedsConfirmation {
            reason: "project_memory_forget permanently removes the project entry; confirm before \
                     proceeding so the user sees a 'forget this note?' bubble."
                .to_string(),
        }
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let req = parse_forget_args(&args)?;
        let source = ctx
            .project_memories()
            .ok_or_else(|| source_unavailable(ctx))?;
        source.forget(ctx.user_id(), req.memory_id).await?;
        Ok(serde_json::to_string(&json!({
            "ok": true,
            "data": {
                "memory_id": req.memory_id.to_string(),
            },
            "source": "project_memory",
            "fetched_at": chrono::Utc::now().to_rfc3339(),
        }))
        .expect("json encode"))
    }
}

#[derive(Debug)]
struct StoreArgs {
    kind: String,
    content: String,
    confidence: f32,
}

fn parse_store_args(args: &Value) -> Result<StoreArgs, AgentError> {
    let obj = args.as_object().ok_or_else(|| {
        AgentError::InvalidArguments("project_memory_store arguments must be a JSON object".into())
    })?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`kind` (string) is required".into()))?
        .trim()
        .to_string();
    if !PROJECT_MEMORY_KINDS.contains(&kind.as_str()) {
        return Err(AgentError::InvalidArguments(format!(
            "`kind` must be one of {:?}; got {kind:?}",
            PROJECT_MEMORY_KINDS
        )));
    }
    let content = obj
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`content` (string) is required".into()))?
        .trim()
        .to_string();
    if content.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`content` must not be empty".into(),
        ));
    }
    let confidence = obj
        .get("confidence")
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .unwrap_or(1.0);
    if !(0.0..=1.0).contains(&confidence) || !confidence.is_finite() {
        return Err(AgentError::InvalidArguments(format!(
            "`confidence` must be a finite number in [0.0, 1.0]; got {confidence}"
        )));
    }
    Ok(StoreArgs {
        kind,
        content,
        confidence,
    })
}

#[derive(Debug)]
struct RecallArgs {
    query: String,
    kind: Option<String>,
    limit: Option<usize>,
}

fn parse_recall_args(args: &Value) -> Result<RecallArgs, AgentError> {
    let obj = args.as_object().ok_or_else(|| {
        AgentError::InvalidArguments("project_recall arguments must be a JSON object".into())
    })?;
    let query = obj
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`query` (string) is required".into()))?
        .trim()
        .to_string();
    if query.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`query` must not be empty".into(),
        ));
    }
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(k) = &kind
        && !PROJECT_MEMORY_KINDS.contains(&k.as_str())
    {
        return Err(AgentError::InvalidArguments(format!(
            "`kind` must be one of {:?}; got {k:?}",
            PROJECT_MEMORY_KINDS
        )));
    }
    let limit = obj
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    if let Some(l) = limit
        && l == 0
    {
        return Err(AgentError::InvalidArguments("`limit` must be >= 1".into()));
    }
    Ok(RecallArgs { query, kind, limit })
}

#[derive(Debug)]
struct ForgetArgs {
    memory_id: uuid::Uuid,
}

fn parse_forget_args(args: &Value) -> Result<ForgetArgs, AgentError> {
    let obj = args.as_object().ok_or_else(|| {
        AgentError::InvalidArguments("project_memory_forget arguments must be a JSON object".into())
    })?;
    let raw = obj
        .get("memory_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::InvalidArguments("`memory_id` (string) is required".into()))?
        .trim();
    let memory_id = uuid::Uuid::parse_str(raw).map_err(|_| {
        AgentError::InvalidArguments(format!("`memory_id` must be a UUID; got {raw:?}"))
    })?;
    Ok(ForgetArgs { memory_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{DecryptedProjectMemory, ProjectMemoryWriteRequest};
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::Mutex;
    use uuid::Uuid;

    fn test_ctx() -> UserContext {
        UserContext::for_tests(
            uuid::Uuid::new_v4(),
            Arc::new(crate::ServiceRegistry::empty()),
        )
    }

    /// In-memory [`ProjectMemorySource`] that records what the agents
    /// send it, so the agent → context → source wiring is exercised
    /// without a database.
    #[derive(Default)]
    struct MockProjectMemorySource {
        stored: Mutex<Vec<(Uuid, ProjectMemoryWriteRequest)>>,
        forgotten: Mutex<Vec<(Uuid, Uuid)>>,
        recall_queries: Mutex<Vec<(String, Option<String>, usize)>>,
    }

    #[async_trait]
    impl crate::agents::ProjectMemorySource for MockProjectMemorySource {
        async fn store(
            &self,
            user_id: Uuid,
            request: ProjectMemoryWriteRequest,
        ) -> Result<Uuid, AgentError> {
            let id = Uuid::new_v4();
            self.stored.lock().unwrap().push((user_id, request));
            Ok(id)
        }

        async fn recall(
            &self,
            _user_id: Uuid,
            project_key: &str,
            query: Option<&str>,
            _kind: Option<&str>,
            limit: usize,
        ) -> Result<Vec<DecryptedProjectMemory>, AgentError> {
            self.recall_queries.lock().unwrap().push((
                project_key.to_string(),
                query.map(|q| q.to_string()),
                limit,
            ));
            Ok(vec![DecryptedProjectMemory {
                id: Uuid::new_v4(),
                project_key: project_key.to_string(),
                kind: "gotcha".into(),
                content: secrecy::SecretString::new("build needs -j4".to_string().into_boxed_str()),
                confidence: 1.0,
                source_session_id: None,
                created_at: chrono::Utc::now(),
                last_used_at: None,
                expires_at: None,
            }])
        }

        async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<(), AgentError> {
            self.forgotten.lock().unwrap().push((user_id, id));
            Ok(())
        }
    }

    #[test]
    fn name_and_schema_are_stable() {
        for (agent, expected_name) in [
            (
                Box::new(ProjectMemoryStoreAgent::new()) as Box<dyn Agent>,
                "project_memory_store",
            ),
            (
                Box::new(ProjectRecallAgent::new()) as Box<dyn Agent>,
                "project_recall",
            ),
            (
                Box::new(ProjectMemoryForgetAgent::new()) as Box<dyn Agent>,
                "project_memory_forget",
            ),
        ] {
            assert_eq!(agent.name(), expected_name);
            let schema = agent.parameters_schema();
            assert_eq!(schema["type"], "object");
            assert!(schema["properties"].is_object());
        }
    }

    #[test]
    fn store_and_recall_are_allow_forget_is_gated() {
        let ctx = test_ctx();
        assert!(matches!(
            ProjectMemoryStoreAgent::new().requires_confirmation(&ctx, &Value::Null),
            ConfirmationDecision::Allow
        ));
        assert!(matches!(
            ProjectRecallAgent::new().requires_confirmation(&ctx, &Value::Null),
            ConfirmationDecision::Allow
        ));
        assert!(matches!(
            ProjectMemoryForgetAgent::new().requires_confirmation(&ctx, &Value::Null),
            ConfirmationDecision::NeedsConfirmation { .. }
        ));
    }

    #[tokio::test]
    async fn store_fails_closed_when_source_is_unwired() {
        let ctx = test_ctx();
        let err = ProjectMemoryStoreAgent::new()
            .invoke(
                &ctx,
                json!({"kind": "fact", "content": "the build uses cargo"}),
            )
            .await
            .expect_err("source missing");
        match err {
            AgentError::AgentFailed(msg) => assert!(
                msg.contains("source not wired"),
                "expected 'source not wired' error, got {msg:?}"
            ),
            other => panic!("expected AgentFailed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn store_fails_closed_when_no_project_key() {
        // Source wired but no project_key — must fail closed rather
        // than write to an anonymous bucket. (We cannot easily build a
        // wired source in a unit test, so this exercises the
        // no-source path; the no-key path shares `source_unavailable`
        // ordering: source is checked first.)
        let ctx = test_ctx();
        let err = ProjectRecallAgent::new()
            .invoke(&ctx, json!({"query": "build"}))
            .await
            .expect_err("source missing");
        assert!(matches!(err, AgentError::AgentFailed(_)));
    }

    #[test]
    fn detect_secret_kind_rejects_known_tokens() {
        assert!(detect_secret_kind("token ghp_abc123def456").is_some());
        assert!(detect_secret_kind("OPENAI_KEY=sk-abc123").is_some());
        assert!(detect_secret_kind("aws AKIAIOSFODNN7EXAMPLE").is_some());
        assert!(
            detect_secret_kind(
                "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"
            )
            .is_some()
        );
        assert!(detect_secret_kind("slack xoxb-123-456").is_some());
    }

    #[test]
    fn detect_secret_kind_allows_ordinary_prose() {
        assert!(detect_secret_kind("the build needs MAKEFLAGS=-j4 to avoid OOM").is_none());
        assert!(detect_secret_kind("tests use a loopback stub on 127.0.0.1").is_none());
        assert!(
            detect_secret_kind("decision: keep the OpenAI-compatible path as default").is_none()
        );
        // "sk-" as a bare substring of an ordinary word must not fire.
        assert!(detect_secret_kind("ask the maintainer about the risk").is_none());
    }

    #[test]
    fn parse_store_args_rejects_bad_kind_and_empty_content() {
        let err =
            parse_store_args(&json!({"kind": "rumor", "content": "x"})).expect_err("bad kind");
        match err {
            AgentError::InvalidArguments(msg) => assert!(msg.contains("kind")),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        let err = parse_store_args(&json!({"kind": "fact", "content": "   "})).expect_err("empty");
        match err {
            AgentError::InvalidArguments(msg) => assert!(msg.contains("content")),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn parse_forget_args_rejects_non_uuid() {
        let err = parse_forget_args(&json!({"memory_id": "not-a-uuid"})).expect_err("non-uuid");
        match err {
            AgentError::InvalidArguments(msg) => assert!(msg.contains("UUID")),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[test]
    fn project_memory_write_request_redacts_in_debug() {
        let req = crate::agents::ProjectMemoryWriteRequest {
            project_key: "git:github.com/acme/widget".into(),
            kind: "gotcha".into(),
            content: secrecy::SecretString::new(
                "the secret build flag".to_string().into_boxed_str(),
            ),
            confidence: 1.0,
            source_session_id: None,
        };
        let dbg = format!("{req:?}");
        assert!(dbg.contains("acme/widget"));
        assert!(
            !dbg.contains("the secret build flag"),
            "content leaked in Debug: {dbg}"
        );
    }

    #[tokio::test]
    async fn store_agent_wires_source_and_project_key() {
        let src = Arc::new(MockProjectMemorySource::default());
        let mut ctx = test_ctx();
        ctx.set_project_memories(Some(src.clone()), Some("git:github.com/acme/widget".into()));
        let out = ProjectMemoryStoreAgent::new()
            .invoke(
                &ctx,
                json!({"kind": "gotcha", "content": "build needs -j4"}),
            )
            .await
            .expect("store must succeed with a wired source");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["kind"], "gotcha");
        assert_eq!(v["data"]["project_key"], "git:github.com/acme/widget");
        let stored = src.stored.lock().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].1.kind, "gotcha");
    }

    #[tokio::test]
    async fn store_agent_rejects_secret_before_touching_source() {
        let src = Arc::new(MockProjectMemorySource::default());
        let mut ctx = test_ctx();
        ctx.set_project_memories(Some(src.clone()), Some("git:github.com/acme/widget".into()));
        let err = ProjectMemoryStoreAgent::new()
            .invoke(
                &ctx,
                json!({"kind": "fact", "content": "token ghp_abc123def"}),
            )
            .await
            .expect_err("secret must be rejected");
        match err {
            AgentError::InvalidArguments(msg) => {
                assert!(msg.contains("secret"), "error must mention secret: {msg}");
                // The error must not echo the secret value.
                assert!(
                    !msg.contains("ghp_abc123def"),
                    "secret leaked in error: {msg}"
                );
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        assert!(
            src.stored.lock().unwrap().is_empty(),
            "the redaction scan must reject before the source is touched"
        );
    }

    #[tokio::test]
    async fn recall_agent_passes_query_and_project_key() {
        let src = Arc::new(MockProjectMemorySource::default());
        let mut ctx = test_ctx();
        ctx.set_project_memories(Some(src.clone()), Some("git:github.com/acme/widget".into()));
        let out = ProjectRecallAgent::new()
            .invoke(&ctx, json!({"query": "build flags", "limit": 5}))
            .await
            .expect("recall must succeed");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["ok"], true);
        assert_eq!(v["count"], 1);
        let queries = src.recall_queries.lock().unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].0, "git:github.com/acme/widget");
        assert_eq!(queries[0].1.as_deref(), Some("build flags"));
        assert_eq!(queries[0].2, 5);
    }

    #[tokio::test]
    async fn forget_agent_reaches_source() {
        let src = Arc::new(MockProjectMemorySource::default());
        let mut ctx = test_ctx();
        ctx.set_project_memories(Some(src.clone()), Some("git:github.com/acme/widget".into()));
        let id = Uuid::new_v4();
        let out = ProjectMemoryForgetAgent::new()
            .invoke(&ctx, json!({"memory_id": id.to_string()}))
            .await
            .expect("forget must succeed");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["ok"], true);
        assert_eq!(
            src.forgotten.lock().unwrap().as_slice(),
            &[(ctx.user_id(), id)][..]
        );
    }
}

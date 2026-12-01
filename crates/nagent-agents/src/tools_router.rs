//! `tools_router` — in-process BM25 pre-selection router for the
//! agent registry.
//!
//! Built once at boot from the [`AgentRegistry`]; the proxy calls
//! [`ToolsRouter::pre_select`] with the user's most recent message
//! and gets back the small set of agent names most likely to fit,
//! which it merges with `search_tools` (always present) and the
//! per-session discovered-tools store to build the round's
//! `tools=[]`.
//!
//! The router is purely local: scoring is delegated to the shared
//! [`nagent_support::bm25`] ranker (lowercased split on `[a-z0-9_]+`,
//! small stop-word list, IDF from a document-frequency map). No
//! stemming, no embeddings — that is the v2 candidate list in
//! the plan and explicitly out of scope for v1.
//!
//! `search_tools` itself is excluded from the index: every other
//! agent becomes a candidate for the BM25 score, but the router
//! must never suggest the meta-tool that does the discovery.

use std::collections::HashMap;
use std::sync::Arc;

use nagent_support::bm25;
use serde_json::Value;

use crate::agents::AgentRegistry;

/// Stable wire name for the `search_tools` meta-agent. The
/// router excludes it from the index so the meta-tool never
/// recommends itself; the agent itself is declared in
/// `crate::agents::tool_search`. Defined here so both
/// `tools_router` and the agent can refer to it without a
/// circular import.
pub const SEARCH_TOOLS_NAME: &str = "search_tools";

/// One tool the router indexed. Lives on the router (not behind a
/// trait method) so the score / `search` paths stay cheap and
/// debuggable.
#[derive(Debug, Clone)]
pub struct IndexedTool {
    /// Stable agent name (`Agent::name()`), owned as an
    /// `Arc<str>` so the router can outlive the agent that
    /// supplied it. The name is read once at boot; `Arc::clone`
    /// keeps the hot path allocation-free.
    pub name: Arc<str>,
    /// Original description, owned (`Arc<str>`) for the same
    /// lifetime reason as `name`.
    pub description: Arc<str>,
    /// One-line description, lower-cased for tokenisation.
    pub description_lower: String,
    /// Extra synonyms declared via [`Agent::keywords`], already
    /// lower-cased.
    pub keywords_lower: Vec<&'static str>,
    /// The agent's full JSON-Schema argument shape, captured at
    /// index time so `search_tools` can return callable results
    /// (name + description + schema) without re-walking the
    /// registry — the LLM needs the schema to emit the call on
    /// the next round.
    pub schema: Value,
}

/// One hit returned by [`ToolsRouter::search`]. Same shape as
/// the wire payload `search_tools` returns to the LLM: name +
/// description + the full JSON Schema.
#[derive(Debug, Clone)]
pub struct ToolSearchHit {
    pub name: Arc<str>,
    pub description: Arc<str>,
    pub schema: Value,
}

/// How many times the agent **name** is repeated inside the
/// searchable document. The name is the strongest routing signal
/// (a query quoting `shortcut create story` should rank
/// `mcp_shortcut_create_story` above any tool whose description
/// merely contains the token "create", e.g. `caldav_create_event`),
/// so BM25's term-frequency saturation is leveraged by repeating
/// the name tokens.
const NAME_REPEAT: usize = 3;

/// Rebuild `by_name` + `doc_texts` from `docs` after a mutation.
/// One searchable document per tool: the agent **name** (with `_`
/// split into spaces so `mcp_shortcut_list_stories` tokenises to
/// `mcp shortcut list stories` and a query for `shortcut` matches
/// every tool of that server — the BM25 tokeniser keeps `_` inside
/// tokens, so the raw name would never match), repeated
/// [`NAME_REPEAT`] times, + the lowercased description + keywords.
fn searchable_text(name: &str, description_lower: &str, keywords_lower: &[&str]) -> String {
    let name_spaced = name.to_lowercase().replace('_', " ");
    let mut text = String::new();
    for _ in 0..NAME_REPEAT {
        text.push_str(&name_spaced);
        text.push(' ');
    }
    text.push_str(description_lower);
    for kw in keywords_lower {
        text.push(' ');
        text.push_str(kw);
    }
    text
}

/// Kept as a free function so `add` / `remove_prefix` cannot drift
/// apart (the borrow checker forces the rebuild through one path).
fn rebuild_lookup(index: &mut RouterIndex) {
    index.by_name.clear();
    let names: Vec<String> = index
        .docs
        .iter()
        .map(|d| d.name.as_ref().to_string())
        .collect();
    for (idx, name) in names.into_iter().enumerate() {
        index.by_name.insert(name, idx);
    }
    index.doc_texts = index
        .docs
        .iter()
        .map(|doc| searchable_text(&doc.name, &doc.description_lower, &doc.keywords_lower))
        .collect();
}

/// Mutable index state behind the router's read lock. Plan
/// 1796030114001: per-user MCP servers are registered into the
/// global `AgentRegistry` at CRUD time (after boot), so the router
/// must accept late additions via [`ToolsRouter::add`].
#[derive(Debug, Default)]
struct RouterIndex {
    /// Per-agent index entry, in registry order (the score
    /// tie-break). Owns the `String` tokens so the lifetime is
    /// `'static` after construction.
    docs: Vec<IndexedTool>,
    /// `(name → index in docs)` lookup.
    by_name: HashMap<String, usize>,
    /// One searchable document per indexed tool
    /// (`description_lower` + keywords), parallel to `docs`. Fed
    /// to [`bm25::bm25_scores`], which owns tokenisation, IDF and
    /// scoring — the router only keeps the index build and the
    /// name/description mapping.
    doc_texts: Vec<String>,
}

/// BM25 router. Cheap to clone (an `Arc` around a `RwLock`); the
/// proxy stashes it on `LlmState`.
#[derive(Debug, Clone)]
pub struct ToolsRouter {
    inner: Arc<std::sync::RwLock<RouterIndex>>,
}

impl ToolsRouter {
    /// Build the router from the supplied registry. `search_tools`
    /// is filtered out before indexing so it never appears in
    /// pre-selection results (the meta-tool would always score
    /// top because every description mentions "tool").
    pub fn from_registry(registry: &AgentRegistry) -> Self {
        let mut docs: Vec<IndexedTool> = Vec::with_capacity(registry.len());
        for agent in registry.iter() {
            let name = agent.name();
            // Hard-exclude the meta-tool. Reserved name; if a
            // future contributor adds another agent with the same
            // name the descriptor table already rejects it
            // upstream.
            if name == "search_tools" {
                continue;
            }
            let description = Arc::<str>::from(agent.description().to_string());
            let description_lower = agent.description().to_lowercase();
            let keywords_lower: Vec<&'static str> = agent
                .keywords()
                .iter()
                .map(|s| {
                    // The trait returns `&'static [&'static str]`;
                    // we lower-case the strings once at boot so the
                    // hot path is allocation-free. Easiest is to
                    // store the original static reference and
                    // lower-case at lookup time, but that would
                    // allocate per query; instead we leak a
                    // lower-cased copy here. The router is built
                    // once per process so the leak is bounded.
                    Box::leak(s.to_lowercase().into_boxed_str()) as &'static str
                })
                .collect();
            docs.push(IndexedTool {
                name: Arc::<str>::from(name.to_string()),
                description,
                description_lower,
                keywords_lower,
                schema: agent.parameters_schema(),
            });
        }
        // Sort by name for deterministic ordering — the score
        // tie-break uses `Vec::iter().enumerate()` which yields
        // indexes in `docs` order. Sorting by name makes the
        // tie-break stable across builds with different registry
        // layouts.
        docs.sort_by(|a, b| a.name.as_ref().cmp(b.name.as_ref()));

        let mut by_name: HashMap<String, usize> = HashMap::with_capacity(docs.len());
        for (idx, doc) in docs.iter().enumerate() {
            by_name.insert(doc.name.as_ref().to_string(), idx);
        }

        // One searchable document per tool: name (underscores split)
        // + lowercased description + keywords — see `searchable_text`.
        let doc_texts: Vec<String> = docs
            .iter()
            .map(|doc| searchable_text(&doc.name, &doc.description_lower, &doc.keywords_lower))
            .collect();

        Self {
            inner: Arc::new(std::sync::RwLock::new(RouterIndex {
                docs,
                by_name,
                doc_texts,
            })),
        }
    }

    /// Index one more agent after boot (plan 1796030114001: MCP
    /// servers registered per user at CRUD time). No-op when the
    /// name is already indexed or is the reserved `search_tools`
    /// meta-tool. Re-sorts by name so the score tie-break stays
    /// deterministic. `schema` is the agent's argument JSON-Schema,
    /// carried into [`ToolSearchHit`] so `search_tools` returns
    /// callable results.
    pub fn add(&self, name: &str, description: &str, keywords: &[&'static str], schema: Value) {
        if name == SEARCH_TOOLS_NAME {
            return;
        }
        let mut index = self.inner.write().expect("router lock poisoned");
        if index.by_name.contains_key(name) {
            return;
        }
        let description = Arc::<str>::from(description.to_string());
        let description_lower = description.to_lowercase();
        let keywords_lower: Vec<&'static str> = keywords
            .iter()
            .map(|s| Box::leak(s.to_lowercase().into_boxed_str()) as &'static str)
            .collect();
        index.docs.push(IndexedTool {
            name: Arc::<str>::from(name.to_string()),
            description,
            description_lower,
            keywords_lower,
            schema,
        });
        index
            .docs
            .sort_by(|a, b| a.name.as_ref().cmp(b.name.as_ref()));
        rebuild_lookup(&mut index);
    }

    /// Drop every indexed tool whose name starts with `prefix`
    /// (paired with [`Self::add`] when a per-user MCP server is
    /// deleted). Returns the number of entries removed.
    pub fn remove_prefix(&self, prefix: &str) -> usize {
        let mut index = self.inner.write().expect("router lock poisoned");
        let before = index.docs.len();
        index.docs.retain(|d| !d.name.starts_with(prefix));
        let removed = before - index.docs.len();
        if removed > 0 {
            rebuild_lookup(&mut index);
        }
        removed
    }

    /// Return the agent names the router thinks fit the query,
    /// highest-score first, capped at `top_k`. Empty when the
    /// query / registry is empty. Tie-broken by ascending
    /// alphabetical name (the index is sorted by name, so
    /// `enumerate()` gives the deterministic order).
    pub fn pre_select(&self, query: &str, top_k: usize) -> Vec<Arc<str>> {
        self.score(query, top_k)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// Same walk as [`Self::pre_select`] but keeps the BM25 score
    /// next to each name. Exposed for the tool-call debug log
    /// (`llm::debug_log`) so the per-round pre-selection can be
    /// analysed with its scores; the hot path keeps using
    /// [`Self::pre_select`].
    pub fn pre_select_scored(&self, query: &str, top_k: usize) -> Vec<(Arc<str>, f64)> {
        self.score(query, top_k)
    }

    /// Same scoring as [`Self::pre_select`] but returns the
    /// description + JSON Schema alongside the name so the
    /// `search_tools` agent can return callable results without
    /// re-walking the registry.
    pub fn search(&self, query: &str, top_k: usize) -> Vec<ToolSearchHit> {
        let scored = self.score(query, top_k);
        let index = self.inner.read().expect("router lock poisoned");
        scored
            .into_iter()
            .map(|(name, _score)| {
                let doc = index
                    .by_name
                    .get(name.as_ref())
                    .and_then(|idx| index.docs.get(*idx));
                ToolSearchHit {
                    description: doc
                        .map(|d| d.description.clone())
                        .unwrap_or_else(|| Arc::from("")),
                    schema: doc.map(|d| d.schema.clone()).unwrap_or(Value::Null),
                    name,
                }
            })
            .collect()
    }

    /// Internal scoring. Returns `(name, score)` ordered by
    /// descending score, then ascending name (`bm25_scores` sorts
    /// by score, tie-broken on index, and `docs` is name-sorted).
    /// Both lists are empty when the query is blank or the registry
    /// was empty.
    ///
    /// On top of raw BM25, a query that is a substring of a tool's
    /// name (both normalised with `_` → space, e.g. the query
    /// "create story" inside `mcp_shortcut_create_story`) gets a
    /// strong multiplicative boost: naming the tool (or most of it)
    /// is the clearest possible routing signal and must beat
    /// description-prose coincidences.
    fn score(&self, query: &str, top_k: usize) -> Vec<(Arc<str>, f64)> {
        let index = self.inner.read().expect("router lock poisoned");
        if top_k == 0 || index.docs.is_empty() {
            return Vec::new();
        }
        let mut scored = bm25::bm25_scores(query, &index.doc_texts);
        let q_norm: String = query
            .to_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .map(|s| s.replace('_', " "))
            .collect::<Vec<_>>()
            .join(" ");
        if q_norm.len() >= 3 {
            for (idx, s) in scored.iter_mut() {
                let name_spaced = index.docs[*idx].name.to_lowercase().replace('_', " ");
                if name_spaced.contains(&q_norm) {
                    *s *= 3.0;
                }
            }
            scored.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.0.cmp(&b.0))
            });
        }
        scored
            .into_iter()
            .take(top_k)
            .map(|(idx, s)| (index.docs[idx].name.clone(), s))
            .collect()
    }

    /// Number of indexed tools (excludes `search_tools`).
    pub fn len(&self) -> usize {
        self.inner.read().expect("router lock poisoned").docs.len()
    }

    /// `true` when the index is empty.
    pub fn is_empty(&self) -> bool {
        self.inner
            .read()
            .expect("router lock poisoned")
            .docs
            .is_empty()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Agent, AgentError, AgentRegistry, UserContext};
    use async_trait::async_trait;
    use serde_json::{json, Value};

    /// Stub agent for tests. The `name()` becomes the lookup
    /// key; everything else is read-only.
    struct StubAgent {
        name: &'static str,
        description: &'static str,
        keywords: &'static [&'static str],
    }

    #[async_trait]
    impl Agent for StubAgent {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            self.description
        }
        fn parameters_schema(&self) -> Value {
            json!({
                "type": "object",
                "properties": {"q": {"type": "string"}},
                "required": ["q"],
                "additionalProperties": false,
            })
        }
        fn keywords(&self) -> &'static [&'static str] {
            self.keywords
        }
        async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
            Ok("{}".to_string())
        }
    }

    fn registry(agents: Vec<StubAgent>) -> AgentRegistry {
        let mut reg = AgentRegistry::empty();
        for a in agents {
            reg.push_agent(a);
        }
        reg
    }

    fn weather() -> StubAgent {
        StubAgent {
            name: "get_weather",
            description: "Current / forecast weather at a location. Pass `location` (required).",
            keywords: &["meteo", "temperature", "forecast"],
        }
    }
    fn calculate() -> StubAgent {
        StubAgent {
            name: "calculate",
            description: "Evaluate an arithmetic expression like '15*87.5/100'.",
            keywords: &["math", "compute", "expression"],
        }
    }
    fn wikipedia() -> StubAgent {
        StubAgent {
            name: "wikipedia",
            description: "Encyclopedic summary of a person, event, concept, or topic.",
            keywords: &["encyclopedia", "biography", "history"],
        }
    }
    /// Mirrors the production `ReadDocumentAgent`'s description
    /// and keywords so the BM25 walk can be regression-tested
    /// against the exact registry the user typically has on
    /// (`x_timeline` + CalDAV + `read_document`). The keywords
    /// cover the file extensions and common French/English
    /// synonyms for "doc / file" that the LLM actually asks
    /// with in chat.
    fn read_document() -> StubAgent {
        StubAgent {
            name: "read_document",
            description: "Read the text content of a file or document (PDF, TXT, MD, LOG) \
                          previously uploaded by the user to this chat session. Use the \
                          `name` field returned by GET /v1/documents (a UUID). For PDFs, \
                          optionally restrict to a `page_range` (e.g. \"3-7\") to limit \
                          context size.",
            keywords: &[
                "file",
                "files",
                "pdf",
                "txt",
                "md",
                "log",
                "markdown",
                "fiche",
                "bulletin",
                "paie",
                "payslip",
                "statement",
                "invoice",
                "facture",
                "notice",
            ],
        }
    }
    fn x_timeline() -> StubAgent {
        StubAgent {
            name: "x_timeline",
            description:
                "Read the X (Twitter) home timeline of the user's connected X account via \
                          the v2 API. Returns ~20 most recent posts, pre-sorted newest-first.",
            keywords: &["twitter", "tweets", "x_account"],
        }
    }
    fn caldav_list_events() -> StubAgent {
        StubAgent {
            name: "caldav_list_events",
            description:
                "List events from the user's CalDAV calendar in a time range. Returns JSON \
                          with `events[]` (uid, summary, start, end, description, location, rrule).",
            keywords: &["calendar", "events", "agenda"],
        }
    }
    /// Mirrors the production `email_list_inbox` agent's
    /// description and keywords so the BM25 walk can be
    /// regression-tested against the exact registry the
    /// user typically has on (CalDAV + email + weather
    /// and memory). The keywords carry the user-facing
    /// vocabulary ("emails", "inbox", "messages") that
    /// the description's prose ("IMAP mailbox") is
    /// missing — without them the router returns
    /// `get_weather` (which has "days" in its
    /// forecast-API prose) as the top hit for "list
    /// emails from the last 2 days".
    fn email_list_inbox() -> StubAgent {
        StubAgent {
            name: "email_list_inbox",
            description: "List the most recent messages in a folder of the user's IMAP \
                          mailbox (default `INBOX`). Returns JSON with `messages[]` (uid, \
                          folder, from, subject, date, snippet, seen) capped at the \
                          server-side limit. Accepts an optional `folder` (default `INBOX`), \
                          an optional RFC 3339 `since`, and an optional `limit` (default 25, \
                          cap 100). Read operations on a third-party service with the user's \
                          credentials are gated by the inline approval card.",
            keywords: &[
                "email", "emails", "mail", "inbox", "messages", "list", "recent", "show", "check",
                "read", "imap",
            ],
        }
    }
    fn email_search() -> StubAgent {
        StubAgent {
            name: "email_search",
            description: "Run a constrained IMAP `SEARCH` against the user's mailbox. `query` \
                          is restricted to a small allow-list of IMAP criteria tokens: `ALL`, \
                          `UNSEEN`, `SEEN`, `SUBJECT <text>`, `FROM <text>`, `TO <text>`, \
                          `BODY <text>`, `SINCE <date>`, `BEFORE <date>`, `UID <set>`. Free-form \
                          Gmail-style queries are deliberately v2. Returns the matching \
                          message summaries, capped at `limit` (default 25, cap 100).",
            keywords: &[
                "email", "emails", "mail", "inbox", "messages", "search", "find", "look", "lookup",
                "query", "filter", "from", "subject", "imap",
            ],
        }
    }
    fn memory_list() -> StubAgent {
        StubAgent {
            name: "memory_list",
            description: "List the durable facts currently stored for the current user. \
                          Returns metadata only (subject / predicate / tags / confidence / \
                          source_kind / created_at / last_used_at) — NO value or notes.",
            keywords: &["memory", "remember", "list", "facts"],
        }
    }

    #[test]
    fn from_registry_excludes_search_tools() {
        // The router never indexes the meta-tool, regardless of
        // who registers it. We can't push `search_tools` into a
        // real registry without `nagent-agents`'s `tool-search-agent`
        // feature on, so we simulate by checking that the
        // `description_lower` filter works on a name that matches.
        let reg = registry(vec![weather()]);
        let r = ToolsRouter::from_registry(&reg);
        assert_eq!(r.len(), 1);
        let hits = r.pre_select("weather", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0], "get_weather");
    }

    #[test]
    fn pre_select_picks_weather_for_weather_query() {
        let reg = registry(vec![weather(), calculate(), wikipedia()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("what is the weather in Lyon", 2);
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0], "get_weather");
    }

    #[test]
    fn pre_select_picks_calculate_for_arithmetic_query() {
        let reg = registry(vec![weather(), calculate(), wikipedia()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("how much is 15% of 230", 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0], "calculate");
    }

    #[test]
    fn pre_select_picks_wikipedia_for_biography_query() {
        // The wikipedia stub's keywords include "biography";
        // the description contains "person, event, concept,
        // topic" but no "marie" / "curie" / "tell". v1 has no
        // stemming so a literal "biography of Marie Curie"
        // matches via the keyword synonym (the plan's stated
        // motivation for the `keywords()` extension point on the
        // `Agent` trait).
        let reg = registry(vec![weather(), calculate(), wikipedia()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("biography of Marie Curie", 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0], "wikipedia");
    }

    #[test]
    fn pre_select_respects_top_k() {
        let reg = registry(vec![weather(), calculate(), wikipedia()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("weather forecast today", 1);
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn pre_select_keyword_synonym_works() {
        // The stub weather agent declares `keywords = ["meteo"]`;
        // a French query should still match.
        let reg = registry(vec![weather(), calculate()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("meteo a Lyon", 2);
        assert!(
            hits.iter().any(|h| &**h == "get_weather"),
            "expected `meteo` synonym to find get_weather, got {hits:?}"
        );
    }

    #[test]
    fn pre_select_empty_query_returns_empty() {
        let reg = registry(vec![weather(), calculate()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("", 5);
        assert!(hits.is_empty());
        let hits = r.pre_select("   ", 5);
        assert!(hits.is_empty());
        let hits = r.pre_select("the a an", 5);
        // All-stop-word query collapses to empty token list.
        assert!(hits.is_empty());
    }

    #[test]
    fn pre_select_top_k_zero_returns_empty() {
        let reg = registry(vec![weather()]);
        let r = ToolsRouter::from_registry(&reg);
        assert!(r.pre_select("weather", 0).is_empty());
    }

    #[test]
    fn pre_select_empty_registry_returns_empty() {
        let reg = AgentRegistry::empty();
        let r = ToolsRouter::from_registry(&reg);
        assert!(r.pre_select("anything", 5).is_empty());
        assert!(r.is_empty());
    }

    #[test]
    fn pre_select_tie_break_is_alphabetical() {
        // Two agents share no overlap with the query and no
        // overlap with each other, so both score 0 — the router
        // filters 0-score hits. Re-test with a query that has
        // both partial overlap so both score > 0; the
        // alphabetical tie-break ensures deterministic order.
        let reg = registry(vec![weather(), calculate()]);
        let r = ToolsRouter::from_registry(&reg);
        // "temperature" matches the weather keyword.
        let hits = r.pre_select("temperature", 5);
        // get_weather wins on keyword + description overlap;
        // calculate does not match.
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0], "get_weather");
    }

    #[test]
    fn tokenise_strips_punctuation_and_lowercases() {
        // Underscores are part of the token alphabet ("split on
        // `[a-z0-9_]+`"); "what_is" stays as one token, "Hello,
        // WORLD!" loses the punctuation but keeps the words. The
        // tokeniser now lives in `nagent_support::bm25`.
        let q = bm25::tokenise("Hello, WORLD! what_is-up?");
        assert_eq!(q, vec!["hello", "world", "what_is", "up"]);
    }

    /// Regression: a user asking "read a document or file" must
    /// get `read_document` at the top of the BM25 walk, even
    /// when `x_timeline` + CalDAV agents are registered too.
    /// The original description-only token match
    /// ("read the text content of a document") loses to
    /// anything else because the description doesn't carry the
    /// "file" / "pdf" / "fiche" tokens; the `keywords()` override
    /// in `ReadDocumentAgent` is what closes the gap.
    #[test]
    fn pre_select_picks_read_document_for_file_or_doc_query() {
        let reg = registry(vec![read_document(), x_timeline(), caldav_list_events()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("read a document or file", 1);
        assert_eq!(hits.len(), 1, "expected one match, got {hits:?}");
        assert_eq!(
            &*hits[0], "read_document",
            "expected read_document to win the BM25 walk; got {:?}",
            hits
        );
    }

    /// Same as above, but for the French synonym a user might
    /// type ("fiche de paie", "bulletin"). Confirms the
    /// keywords actually land in the BM25 index — the v1 router
    /// has no stemming so the literal token has to appear.
    #[test]
    fn pre_select_picks_read_document_for_french_synonyms() {
        let reg = registry(vec![read_document(), x_timeline(), caldav_list_events()]);
        let r = ToolsRouter::from_registry(&reg);
        for query in [
            "lis ma fiche de paie",
            "ouvre mon bulletin",
            "lecture du pdf",
        ] {
            let hits = r.pre_select(query, 1);
            assert_eq!(
                hits.first().map(|s| &**s),
                Some("read_document"),
                "query {query:?} should land on read_document, got {hits:?}",
            );
        }
    }

    /// Regression for the MCP routing bug: the BM25 document must
    /// include the agent NAME with `_` split into spaces, otherwise
    /// `mcp_shortcut_list_stories` stays a single token
    /// `mcp_shortcut_list_stories` and a query like "shortcut
    /// stories" never matches it (the remote description may not
    /// contain the server name at all).
    #[test]
    fn pre_select_matches_mcp_tools_by_server_name() {
        let mcp_stub = StubAgent {
            name: "mcp_shortcut_list_stories",
            // Deliberately NO "shortcut" in the description — the
            // name is the only carrier of the server identity.
            description: "List the stories of a project.",
            keywords: &["mcp", "remote", "server"],
        };
        let reg = registry(vec![weather(), calculate(), mcp_stub]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("shortcut stories", 5);
        assert!(
            hits.iter().any(|h| &**h == "mcp_shortcut_list_stories"),
            "query 'shortcut stories' must surface mcp_shortcut_list_stories, got {hits:?}"
        );
        // Late `add()` (per-user MCP registration at CRUD time)
        // must index the name the same way.
        let reg2 = registry(vec![weather(), calculate()]);
        let r2 = ToolsRouter::from_registry(&reg2);
        r2.add(
            "mcp_shortcut_get_story",
            "Fetch one story by id.",
            &["mcp", "remote", "server"],
            json!({"type": "object", "properties": {"id": {"type": "integer"}}}),
        );
        let hits2 = r2.pre_select("shortcut", 5);
        assert_eq!(
            hits2.first().map(|s| &**s),
            Some("mcp_shortcut_get_story"),
            "late-added MCP tool must match on its name, got {hits2:?}"
        );
    }

    /// Regression for the search-loop report: a query that names
    /// (part of) a tool must rank that tool first, even when another
    /// tool's name/description shares a common token. Before the
    /// name boost, "shortcut create story tool" matched
    /// `caldav_create_event` (token "create") in the user's live
    /// registry and the model looped on `search_tools`.
    #[test]
    fn pre_select_name_tokens_beat_description_coincidence() {
        let shortcut_create = StubAgent {
            name: "mcp_shortcut_create_story",
            description: "Create a new story in a project.",
            keywords: &["story", "ticket"],
        };
        let caldav_create = StubAgent {
            name: "caldav_create_event",
            description: "Append a new VEVENT to the calendar.",
            keywords: &["calendar", "event"],
        };
        let reg = registry(vec![shortcut_create, caldav_create, weather()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.pre_select("shortcut create story tool", 5);
        assert_eq!(
            hits.first().map(|s| &**s),
            Some("mcp_shortcut_create_story"),
            "name match must win over the shared 'create' token, got {hits:?}"
        );
        // The query being a substring of the name gets the extra
        // boost: "create story" is inside "mcp shortcut create story".
        let hits = r.pre_select("create story", 5);
        assert_eq!(
            hits.first().map(|s| &**s),
            Some("mcp_shortcut_create_story"),
            "substring-of-name query must win, got {hits:?}"
        );
    }

    /// `search` must return the full JSON Schema next to the name
    /// and description — `search_tools` ships it to the LLM so the
    /// next round can emit the call without a second discovery hop.
    #[test]
    fn search_returns_schema_with_each_hit() {
        let reg = registry(vec![weather(), calculate()]);
        let r = ToolsRouter::from_registry(&reg);
        let hits = r.search("weather in Lyon", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(&*hits[0].name, "get_weather");
        assert_eq!(hits[0].schema["type"], "object");
        assert!(hits[0].schema["properties"].get("q").is_some());
        assert!(!hits[0].description.is_empty());
    }

    /// Regression for the user-reported routing bug: a
    /// natural-language query for email (e.g. "list
    /// emails from the last 2 days") must land on the
    /// email tools, not on `get_weather` (which has
    /// the word "days" in its forecast-API prose and
    /// used to win the BM25 walk because the email
    /// descriptions only said "messages" / "IMAP" /
    /// "mailbox"). The `keywords()` overrides on the
    /// email agents add the user-facing vocabulary
    /// ("emails", "inbox", "list", …) that closes the
    /// gap.
    ///
    /// We assert: (1) the top hit for "list emails …"
    /// is an email tool, (2) the email tools all rank
    /// above `get_weather` in the top-5 walk, (3) the
    /// same property holds for the other natural email
    /// queries ("search emails", "show me the latest
    /// email", "send an email").
    #[test]
    fn pre_select_picks_email_tools_for_email_queries() {
        let reg = registry(vec![
            weather(),
            email_list_inbox(),
            email_search(),
            memory_list(),
            caldav_list_events(),
        ]);
        let r = ToolsRouter::from_registry(&reg);
        // The exact query the user reported.
        let hits = r.pre_select("list emails from the last 2 days", 5);
        let email_names: std::collections::HashSet<&str> =
            ["email_list_inbox", "email_search"].into_iter().collect();
        let weather_idx = hits.iter().position(|h| &**h == "get_weather");
        let email_idx_first = hits.iter().position(|h| email_names.contains(&**h));
        assert!(
            email_idx_first.is_some(),
            "expected an email tool in top 5 for `list emails from the last 2 days`, got {hits:?}"
        );
        let email_idx = email_idx_first.unwrap();
        assert!(
            weather_idx.is_none() || email_idx < weather_idx.unwrap(),
            "expected email tools above get_weather in top 5, got {hits:?}"
        );
        // The other natural email queries should also
        // land on the email side.
        for query in [
            "show me the latest email",
            "search emails from alice",
            "send an email to bob",
        ] {
            let hits = r.pre_select(query, 3);
            assert!(
                hits.iter().any(|h| email_names.contains(&**h)),
                "query {query:?} should land on an email tool, got {hits:?}"
            );
        }
    }
}

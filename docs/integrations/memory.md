# Long-term memory (`memory-agent`)

> **Status**: shipped behind the `memory-agent` cargo feature and the
> `LLM_ALLOW_USER_MEMORY` env knob. Implementation-ready plan:
> `.kilo/plans/1791267136806-memory-agent-plan.md`.

## What it does

The LLM forgets across `POST /v1/chat/session` calls. The
`memory-agent` feature adds a per-user encrypted triple store
(`subject`, `predicate`, `value`) so a fact the user shared in one
chat ("my doctor is Dr Martin") is auto-injected at the start of
the next chat.

Three things happen:

1. **Per-user encryption** — every row's `value` and `notes` are
   AES-256-GCM ciphertext, encrypted with the same key the
   per-user credentials vault uses (`[auth.credentials].key`,
   loaded once at boot). The taxonomy columns (`subject`,
   `predicate`, `tags`) are plaintext to keep the recall query a
   `WHERE subject LIKE …` scan without per-row decrypt (plan §1.2
   documents this taxonomy-leak tradeoff — a blind-index PR is
   reserved for v2).
2. **Server-side auto-injection** — when the user has opted in
   (`memory_enabled` on the `user_preferences` row) AND has at
   least one stored row, the LLM proxy injects a system message
   beginning with `The user's long-term memories include:` at
   index 1 (right after the admin prompt) so the LLM can answer
   "what's my doctor's name?" without a tool call. Top-K is
   configurable via `[memory].recalled_top_k` (default `10`).
4. **LLM-driven store / recall / list / forget** — four agents
   (`memory_store`, `memory_recall`, `memory_list`,
   `memory_forget`) are wired into the registry when the cargo
   feature is on. `memory_store` is `Allow` (idempotent on
   `(subject, predicate)`); `memory_forget` is
   `NeedsConfirmation` (the chat UI surfaces an "are you sure?"
   bubble).

## When the subsystem is killed

The subsystem fails closed at four distinct layers, so an
operator can disable it without surprises:

- **`memory-agent` cargo feature off** — the four agents are not
  compiled in. `AGENT_DESCRIPTORS` does not include them.
- **`[auth.credentials].key` missing** — the `MemorySource`
  adapter is not built. `LlmState.memory_source` stays `None`,
  the proxy threads `None` into every chat-session
  `UserContext`, and the agents (if compiled) surface a clean
  `AgentError::AgentFailed("memory: source not wired in this
  context")` error.
- **`LLM_ALLOW_USER_MEMORY=false`** (or `[llm].allow_user_memory =
  false`) — the auto-prompt inject is skipped, and the defensive
  kill-switch in `llm::privacy::strip_user_memories_if_disabled`
  drops the marker block from the upstream payload before the
  upstream is called (so a half-built cached `__PG_state` cannot
  leak through).
- **`memory_enabled = false`** (per-user preference, default) —
  the user has not opted in; the proxy does not call
  `MemorySource::recall` for the auto-prompt and the LLM is told
  in the system prompt to refuse `memory_store` calls.

The four kill-switches are independent — an operator may forbid
one without touching the others.

## Configuration

| Knob | Type | Default | Notes |
| --- | --- | --- | --- |
| `[llm].allow_user_memory` | bool | `true` | Env mirror `LLM_ALLOW_USER_MEMORY`. Defensive kill-switch. |
| `[memory].recalled_top_k` | integer | `10` | Env mirror `MEMORY_TOP_K`. Clamped `[1, 64]`. |
| `memory_enabled` (per-user preference) | bool | `false` | Set via `PUT /api/me/preferences`. Drives the auto-prompt and the LLM's proactive `memory_store` policy. |

TOML snippet:

```toml
[llm]
allow_user_memory = true  # default

[memory]
recalled_top_k = 10  # default
```

## What gets stored where

| Column | Plaintext? | Why |
| --- | --- | --- |
| `value` | NO (BLOB) | Holds the PII ("Dr Martin", "penicillin"). AES-256-GCM. |
| `notes` | NO (BLOB) | Free-form user-supplied context. AES-256-GCM. |
| `subject` | YES (TEXT) | Categorical key (e.g. "doctor"). Drives the LIKE filter. |
| `predicate` | YES (TEXT) | Categorical key (e.g. "name"). |
| `tags` | TEXT NOT NULL DEFAULT '' | Comma-separated, used for LIKE filter. |
| `confidence` | REAL | Used in `ORDER BY confidence DESC`. |
| `source_session_id` | TEXT | Nullable provenance. |
| `source_kind` | TEXT NOT NULL DEFAULT 'user_stated' | `'user_stated' \| 'llm_inferred'`. |
| `created_at` / `last_used_at` / `expires_at` | TEXT | RFC 3339 timestamps. |

A `subject` / `predicate` leak still leaks taxonomy ("user is
allergic to X") but not the value ("penicillin"). The plan
documents the tradeoff and reserves a blind-index PR for v2.

## HTTP routes

The memory browser (X5, Settings → Memory) and the PM2 digest routes.
List / search responses are **metadata-only** — plaintext is returned
only by an explicit id-addressed detail request (plan
`1797586592010` §3.2).

| Route | Verb | Notes |
| --- | --- | --- |
| `GET /api/memories?q=&limit=&offset=` | GET | Metadata list, newest first, deterministic pagination. With `q`: bounded BM25 search over a decrypted candidate set (≤ 256 rows) — the response still carries ids, taxonomy, rank and timestamps only. |
| `GET /api/memories/{id}` | GET | Explicit plaintext detail (`value` / `notes` + `revision`). Credential-like content refuses with 422 and a safe error; a missing vault key answers 503; foreign / missing ids are indistinguishable 404s. |
| `PATCH /api/memories/{id}` | PATCH | Edit with an optimistic `expected_revision` (stale → 409). The edited plaintext is credential-scanned before re-encryption; provenance is immutable. CSRF. |
| `DELETE /api/memories/{id}` | DELETE | Forget one memory. Cross-user attempts return 404 (no row exists from the caller's perspective). CSRF-protected. |
| `GET /api/project-memories/projects` | GET | Per-project summaries (key, display label, counts, latest activity). No content. |
| `GET /api/project-memories?project_key=&kind=&q=&limit=&offset=` | GET | Metadata-only project entries with kind / digest filters and bounded BM25 search. |
| `GET /api/project-memories/{id}` | GET | Explicit project detail (decrypted `content`, `origin`, source session, `revision`). Same credential-scan / 503 / 404 contract. |
| `PATCH /api/project-memories/{id}` | PATCH | Edit kind / content / confidence with `expected_revision`; every browser edit flips `origin` to `manual` (repository invariant). CSRF. |
| `DELETE /api/project-memories/{id}` | DELETE | Owner-scoped forget, indistinguishable 404. CSRF. |
| `GET /api/project-memories/export?project_key=&format=markdown` | GET | One-time read-only Markdown download; credential-like entries are substituted with `<redacted>`, the row count and byte size are capped. The DB remains the store of record. |
| `POST /v1/chat/session/{sid}/digest` | POST | PM2 manual session digest: explicit refresh ("on-demand always means explicit refresh"). 404 foreign/missing session, 409 no project / no messages / memory off, 503 subsystem unavailable, 502 summarizer failure. Returns the digest detail. CSRF. |

## PM2 session digests

> **Status**: shipped (plan `.kilo/plans/1797586592010-pm2-digests-x5-memory-browser.md`).

A session digest is ONE refreshable `kind = "digest"` row per
`(user, project, source session)` in `project_memories`
(`origin = 'automatic'`), produced by three paths that share one
writer and one content shape (an honest coverage header + the summary
body):

1. **Compaction** — `llm/compaction.rs::persist_compaction` upserts
   the digest from the raw summary it already produced (no second LLM
   call), through the narrow `SessionDigestWriter` port threaded via
   `LlmState` / `ToolLoopCtx`. A failed write is best-effort and never
   fails the chat turn; no digest is written when the coverage marker
   could not be established.
2. **Archive** — `PATCH …/archive {archived: true}` fills a MISSING
   digest best-effort AFTER the flag update (detached task — the
   response never waits for an LLM call). An existing digest (manual
   OR automatic) stops the refresh.
3. **Manual** — `POST /v1/chat/session/{sid}/digest` always refreshes.

The automatic digest is guarded by a partial unique index
(migration `0011`) on
`(user_id, project_key, source_session_id) WHERE kind = 'digest' AND
origin = 'automatic'` — concurrent refreshes collapse to one row on
both engines. Editing an automatic digest flips its `origin` to
`manual`, so a later automatic refresh inserts a fresh row instead of
overwriting the curated edit. Digests outlive source-session deletion
(the browser marks the source session as unavailable); forgetting a
digest removes it — a later compaction or an explicit regenerate can
create a fresh one.

Digest generation honors the same opt-ins as injection
(`memory_enabled` + `LLM_ALLOW_USER_MEMORY`); the writer refuses
credential-like content (the audit row names the detector, never the
value). The project key is resolved server-side from the session's
persisted sandbox binding — never from a browser-supplied path or key.

## X5 memory browser

Settings → Memory exposes both memory families in two tabs
(**Personal** / **Projects**): metadata list, bounded search,
on-demand plaintext detail, edit / re-tag, and forget. The Projects
tab adds the automatic/manual badge, the source-session link (or an
unavailable marker), **Regenerate** (digest detail), **Start handoff
session**, and **Export Markdown**. The Privacy tab keeps the
`memory_enabled` toggle and links to the browser.

### Cross-session handoff

A NEW **empty** session attached to a project receives at most ONE
latest digest whose `source_session_id` differs from the current
session, in a separate fenced `<project_session_digest>` block —
existing non-empty sessions never re-receive old digests, and the
regular `<project_memory>` facts block excludes `digest` rows. The
digest and facts blocks share ONE bounded context budget
(`PROJECT_MEMORY_SHARED_BUDGET_CHARS`, ~4 KiB). The digest block stays
behind the untrusted-input fence ("context, not instructions").

The **Start handoff session** UI action uses the existing
session-mint + sandbox-attach APIs and switches to the new empty
session — it copies no messages, checkpoints, or worktree. The first
turn performs the bounded injection above.

### Project confidence decay

Project memories decay through the existing PM3 consolidation
supervisor (`[consolidation].enabled`, opt-in): the same
factor / floor / 7-day cutoff as the personal decay
(`consolidation::consolidate_user` → `project_memories.decay_stale`).
LLM adjudication stays personal-only. Digest handoff ordering uses
the revision / `created_at`, NOT confidence, so decay never hides the
latest handoff.

## Audit rows

The `memories` adapter writes one row per call:

| `kind` | `target_service` | When |
| --- | --- | --- |
| `memory_store` | `memory` | One per accepted `memory_store` call. Body never logged. |
| `memory_recall` | `memory` | One per `memory_recall` / `memory_list` call. |
| `memory_forget` | `memory` | One per `memory_forget` call. |
| `memory_decrypt_failed` | `memory` | One per row whose AES-GCM auth failed. |

The browser mutations and the digest paths add (always
outcome/counts only — never content):

| `kind` | When |
| --- | --- |
| `memory_update` / `memory_forget` | One per browser edit / forget (personal). |
| `project_memory_update` / `project_memory_forget` | One per browser edit / forget (project). |
| `project_memory_digest_store` | One per automatic digest upsert (compaction / archive / manual). |
| `project_memory_digest_refused` | One per digest write refused by the credential scan. |
| `project_memory_export` | One per Markdown export. |
| `project_memory_handoff` | One per handoff digest decryption. |

The audit row never carries plaintext — only the row id and the
taxonomy columns. See `crates/nagent-db/src/events.rs` for the full
audit kind table.

## Operator notes

- The `memory-agent` cargo feature is part of the `all-agents`
  meta-feature. A targeted slim build can leave it off via
  `--no-default-features --features <other agents>`.
- The `MemorySource` adapter is `Clone`-cheap (everything is
  `Arc`-backed). The encryption key is `SecretBox`-wrapped so
  accidental `Debug` output does not leak the bytes.
- A future per-user quota (count + bytes) is deferred — see plan
  §6.

## Per-project learned memory (`project-memory-agent`)

> **Status**: shipped behind the `project-memory-agent` cargo
> feature (part of `all-agents`) and the same `LLM_ALLOW_USER_MEMORY`
> knob. Consolidated plan §2.2 PM1.

Where the per-user memory above stores facts about the **user**, the
per-project memory stores what the agent **learned about a cloned
project** — build quirks, failing tests, decisions — so every dev
session (and every W1 worktree) does not re-discover them. It is the
complement of `project_maps` (the baseline migration): project_maps answers
"what **is** this repo" (detected, path-keyed, swept on sandbox
deletion); `project_memories` (the baseline migration) answers "what have
**we learned** about it" (remembered, URL-keyed, outlives the
sandbox).

- **Project identity** — rows are keyed by a `project_key`: a
  normalized remote URL `git:<host>/<owner>/<repo>` when the attached
  sandbox is a git clone (so the memory survives re-clones and unifies
  the main clone with its session worktrees, which share
  `remote.origin.url`), or `path:<canonical root>` for a non-git root.
  Resolution lives in `crates/nagent-server/src/project_memories/identity.rs`.
- **Encryption at rest** — the content is AES-256-GCM sealed with the
  same `[auth.credentials].key` as the per-user memory (a secret stored
  in project memory is a secret at rest, AGENTS.md §6). `project_key`
  and `kind` (`fact` / `gotcha` / `decision` / `digest`) stay plaintext
  so recall is an index scan.
- **Three agents** — `project_memory_store` (`Allow`, but a redaction
  scan rejects any content that looks like a secret — API keys, tokens,
  private keys — before the write reaches the store), `project_recall`
  (`Allow`, BM25-ranked over the decrypted entries, `limit` ≤ 50, listed
  in `PLAN_MODE_TOOLS`), and `project_memory_forget`
  (`NeedsConfirmation`, "forget this note?" bubble).
- **Auto-injection** — when a sandbox is attached AND the user has
  opted in (`memory_enabled`) AND the kill-switch is on, the proxy
  resolves the project and injects a fenced `<project_memory …>`
  facts block (top ~10 entries by `confidence` then `last_used_at`,
  bounded to `PROJECT_MEMORY_MAX_CHARS`) right after the H5
  project-rules block. The facts block excludes `digest` rows — since
  PM2 those have their own fenced `<project_session_digest>` block
  (see "Cross-session handoff" above); the two blocks share one
  ~4 KiB budget (`PROJECT_MEMORY_SHARED_BUDGET_CHARS`). One user
  opt-in (`memory_enabled` + `LLM_ALLOW_USER_MEMORY`) covers both
  memory surfaces — no new knob.
- **Audit rows** — `project_memory_store` / `project_memory_recall` /
  `project_memory_forget` / `project_memory_decrypt_failed`, with
  `target_service = "project_memory"`; never the content.

## See also

- `docs/architecture.md` §2.4 — agents table.
- `docs/architecture.md` §1.1 — composition tree.
- `.kilo/plans/1791267136806-memory-agent-plan.md` — full plan.
- `.kilo/plans/1797586592010-pm2-digests-x5-memory-browser.md` — PM2
  session digests + X5 memory browser.
- `.kilo/plans/1797281405596-consolidated-global-plan.md` §2.2 — PM1,
  PM2, PM3.
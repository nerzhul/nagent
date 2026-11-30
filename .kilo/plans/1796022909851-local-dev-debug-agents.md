# nagent agents needed for local dev & debug of nagent itself

Status: written 2026-11-30 against HEAD `0020a75`; **gap G1 landed the
same day** (`local_exec` agent, cargo feature `local-exec-agent`,
default OFF — see §2). Clarification: "agents" here means **nagent's
own LLM-callable agents** — the `Agent` implementations registered in
`AGENT_DESCRIPTORS` (`crates/nagent-agents/src/agents.rs`), each behind
a cargo feature and exposed to the chat LLM as tools (e.g.
`local_read_file`, `github_search_code`). Not Vibe subagents. An
earlier version of this file described Vibe subagents and was deleted.

Purpose: define which of these agents are useful when developing and
debugging nagent locally, what each one requires from the operator
(credentials, TOML config), and which gaps remain. The user provides
the credentials / integrations later; this plan is the checklist.

## 1. Existing agents that cover dev/debug (verified in the tree)

| Agent (cargo feature) | Tools | Use for local dev/debug | What the user must provide |
|---|---|---|---|
| `local-fs` (`local-fs-agent`, default ON since `0020a75`) | `local_list_files`, `local_read_file` | Browse and read the local checkout: source, `Cargo.toml`, `docs/examples/*.toml`, log files, test fixtures. Read-only by design — no shell, no writes, canonicalised path-traversal guard, symlink refusal, size caps | `[agents.local_fs].allowed_roots` containing the repo path (empty list = agents not registered). Optional caps: `max_file_bytes` (256 KiB), `max_total_bytes` (2 MiB), `max_files` (500), `follow_symlinks` (false). Doc: `docs/integrations/local-fs.md` |
| `github` (`github-agent`, default ON) | 20 tools: `github_list_repos` / `list_org_repos` / `list_issues` / `list_prs` / `get_pr` (+ diff, files, comments, reviews, commits) / `get_issue` / `get_commit` / `get_repo` / `get_repo_tree` / `read_file` / `search_code` / `search_issues` / `list_notifications` / `me` / `list_accounts` + `github_test_etag` / `github_test_quota` debug helpers | Read nagent's own GitHub state while debugging: open issues/PRs, PR diffs, code search on the remote, CI-linked PR status. Multi-account via named PATs (`account` arg, `"all"` fan-out). Two-tier cache: L1 in-process + L2 `github_cache` table with ETag revalidation and per-account rate-limit tracking | One PAT per account in the credentials vault / `[agents.github]` (scopes: `repo` for private repos; add `actions:read` if CI logs are wanted — see gap G2). Optional `cache_ttl_secs` / `cache_persist_ttl_secs` |
| `web_fetch` | `web_fetch(url)` | Fetch external references while debugging: docs.rs, crates.io, rustdoc, GitHub raw files, CI log URLs, issue trackers. SSRF-protected egress (IP blocklist re-checked on every redirect hop) | Egress policy: `WEB_FETCH_ALLOW_PUBLIC=true`, or `WEB_FETCH_ALLOWLIST` with suffixes such as `docs.rs`, `crates.io`, `github.com`, `raw.githubusercontent.com`, `api.github.com` (allowlist wins over the public flag) |
| `link_preview` | `link_preview(url)` | Cheap metadata (title/description) for a URL pasted in chat — docs pages, CI links | Same egress policy as `web_fetch` |
| `read_document` | `read_document(document_id)` | Read uploaded PDFs: specs, RFCs, exported logs | A file uploaded through the Documents UI (encrypted store) |
| `memory` | `memory_store` / `memory_recall` / `memory_list` / `memory_forget` | Cross-session debugging memory ("we already tried X", "the bug is in Y") persisted in the `memories` table | Per-user memory enabled (`user_memory_enabled`, migration `0009`) |
| `tool_search` | BM25 search over the tool registry | Discover the right tool when the registry grows (it is at 20+ agents) | Nothing |

Utility agents with low dev/debug relevance: `calculate`, `datetime`,
`dictionary`, `unit_convert`, `wikipedia`, `weather`, `stock_agent`.
Not relevant unless the user works there: `caldav`, `email`,
`x_timeline`, `shortcut` (the `shortcut_*` read tools become relevant if
the user tracks nagent tasks in Shortcut).

## 2. Gaps — what does not exist yet and would complete the picture

- **G1 — `local-exec` agent — LANDED 2026-11-30.** `local_exec` is
  implemented exactly along the lines above: feature
  `local-exec-agent` (default OFF, not in `all-agents`, implies
  `local-fs-agent` for the shared `FsSandbox`), tool
  `local_exec(root, argv, cwd?)` in
  `crates/nagent-agents/src/agents/local_exec.rs`, allowlist
  (`cargo`, `make`, `git`, `rg`, `tail`) with `git` restricted to
  read-only verbs and dangerous flags refused, argv exec without a
  shell, cwd confined to `[agents.local_fs].allowed_roots`, scrubbed
  child environment, per-call confirmation card + session override,
  timeout + output caps, and `redact_argv` credential redaction
  (AGENTS.md §6). Config `[agents.local_exec]` +
  `LOCAL_EXEC_*` env vars; docs in `docs/integrations/local-exec.md`.
- **G2 — GitHub Actions / CI logs.** The `github_*` tools cover PRs,
  issues and code, but no workflow-run or job-log tool exists. Add
  `github_list_workflow_runs(repo, pr?)` and `github_get_job_log(...)`
  behind the existing client; requires the `actions:read` PAT scope.
- **G3 — server metrics.** Once architecture package A lands a
  `/metrics` endpoint, `web_fetch` against `http://localhost:8080/metrics`
  works if loopback is allowlisted; until then, reading the server log
  file through `local_read_file` covers it.
- **G4 — browser-side debug.** No nagent agent can drive the web UI
  (click, read the browser console). Out of scope for agents; note it
  so nobody expects it.

## 3. Checklist — what the user provides later

1. `[agents.local_fs] allowed_roots = ["/home/nerzhul/Devel/rust/nagent", "<log dir if any>"]`
   in `config.toml` (doc sync per AGENTS.md §5 if the example TOML
   changes).
2. GitHub PAT(s) through the integrations UI / vault, wired into
   `[agents.github]` (`repo` scope, plus `actions:read` if G2 lands).
3. A decision on `WEB_FETCH_ALLOW_PUBLIC` vs a `WEB_FETCH_ALLOWLIST`
   for `web_fetch` / `link_preview`.
4. Per-user memory toggle if cross-session debugging notes are wanted.
5. ~~A go / no-go on building `local-exec` (G1)~~ **DONE** — G1 landed;
   enable it with `--features local-exec-agent` and a non-empty
   `allowed_roots`.

## 4. Validation

Catalogue-only: no code change, so no `cargo build` / `test` / `clippy`
/ `fmt` run is required. Once the credentials and config land:

1. `GET /v1/agents` lists `local_list_files`, `local_read_file`, the
   `github_*` tools and `web_fetch`.
2. Smoke: `local_read_file` on a repo file returns content;
   `github_me` returns the account; `web_fetch` to an allowlisted host
   returns a page; an SSRF attempt to `169.254.169.254` is refused.

# Project analysis tools — GitHub (org + repos) and local, with a persistent GitHub cache

Goal: give the chat LLM enough **read-only tools** to actually analyse a
project — its structure, its code, its PRs — whether the project lives on
GitHub (the user's orgs / accounts) or on the local machine, and make
repeated analysis cheap with a **persistent, rate-limit-aware GitHub
cache** instead of today's 60-second in-process map.

## 0. Current state (verified against the tree)

- Eleven read-only `github_*` chat tools
  (`crates/nagent-agents/src/agents/github/`), all funnelled through
  `run()` in `mod.rs`: in-process cache lookup → authenticated GET →
  projection → cache store. Wire client `nagent-github::GithubClient`
  takes the token as a parameter; multi-account support (named PATs,
  `account` arg, `"all"` fan-out, repo→account resolution cache) landed
  in `cc9e138`.
- Cache today: `Arc<Mutex<HashMap<(user_id, account, tool, args_json)>>>`
  in `crates/nagent-github/src/client.rs`, TTL = `[agents.github].cache_ttl_secs`
  (default 60 s). Lost on restart; no ETag reuse; every cache miss is a
  full billed API call against the 5 000 req/h PAT quota.
- Pure-API PR dashboard (`crates/nagent-server/src/credentials/github_api.rs`
  + `static/github-prs.js`) shares the same client.
- **Missing for real code analysis** (this plan adds them):
  - PR changed files: `GET /repos/{o}/{r}/pulls/{n}/files` (paginated)
  - PR diff: `GET /repos/{o}/{r}/pulls/{n}` with `Accept: application/vnd.github.v3.diff`
  - PR commits: `GET /repos/{o}/{r}/pulls/{n}/commits`
  - Reviews + review comments: `GET /repos/{o}/{r}/pulls/{n}/reviews`,
    `GET /repos/{o}/{r}/pulls/{n}/comments`, `GET /repos/{o}/{r}/issues/{n}/comments`
  - Repo tree: `GET /git/trees/{ref}?recursive=1`
  - Code search: `GET /search/code?q=…` (needs `repo:` scoping to stay cheap)
  - Org repos: `GET /orgs/{org}/repos`
  - Commit detail: `GET /repos/{o}/{r}/commits/{sha}`
- **Missing for local projects**: there is no local-filesystem agent at
  all. Only `read_document` (uploaded, encrypted PDF store). Analysing a
  local repo today means manually uploading files as documents.

## 1. New GitHub read tools (all follow the existing `run()` pattern)

Add one module per tool under `crates/nagent-agents/src/agents/github/`,
registered in the descriptor table in `mod.rs`, with capped projections
in `crates/nagent-github/src/project.rs`:

| Tool | Endpoint | Caps |
| --- | --- | --- |
| `github_get_pr_files` | `GET /pulls/{n}/files` | `per_page` + max pages from config; per-file `patch` capped at `max_patch_bytes` |
| `github_get_pr_diff` | `GET /pulls/{n}` + diff Accept | whole diff capped at `max_diff_bytes` |
| `github_list_pr_commits` | `GET /pulls/{n}/commits` | `per_page` cap, message first line only |
| `github_list_pr_reviews` | `GET /pulls/{n}/reviews` | body capped |
| `github_list_pr_comments` | `/pulls/{n}/comments` + `/issues/{n}/comments` | merged, sorted, body capped |
| `github_get_repo_tree` | `GET /git/trees/{ref}?recursive=1` | entry count cap, truncate flag |
| `github_search_code` | `GET /search/code` | requires `repo:` in query, `per_page` cap |
| `github_list_org_repos` | `GET /orgs/{org}/repos` | `per_page` cap |
| `github_get_commit` | `GET /commits/{sha}` | files + patch capped like PR files |

All take the optional `account` arg like the existing tools. All are
read-only → same confirmation posture (per-call approval card, session
override allowed, account named never token — AGENTS.md §6).

New config keys under `[agents.github]`: `max_patch_bytes` (default
8 KiB/file), `max_diff_bytes` (default 256 KiB), `max_tree_entries`
(default 2 000), `max_files_pages` (default 3). Each is documented in
`docs/integrations/github.md` + `docs/architecture.md` in the same
commit (AGENTS.md §5).

## 2. Persistent, rate-limit-aware GitHub cache

Replace the in-process-only cache with a two-tier cache:

1. **L1**: keep the current in-process map (unchanged, TTL 60 s).
2. **L2**: new `github_cache` table in `nagent-db`
   (`user_id, account, tool, args_hash, payload, etag, fetched_at, expires_at`,
   PK `(user_id, account, tool, args_hash)`), behind a `GithubCacheStore`
   trait in `nagent-github` with the server providing the impl (same
   pattern as `DocumentSource` / `MemorySource`: `nagent-agents` stays
   pure, no `sqlx`). TTL from a new `cache_persist_ttl_secs` (default
   1 h; `0` disables L2). Payloads are response **projections** (already
   LLM-shaped), so no credential can leak into the table (AGENTS.md §6).
3. **Conditional requests**: store the response `ETag`; on L1 miss with a
   live L2 entry, revalidate with `If-None-Match` — a `304` refreshes
   `fetched_at` for free (no quota consumed). Track
   `X-RateLimit-Remaining` per account and short-circuit with a clear
   `RateLimited` hint when it hits 0 instead of burning calls.

Migration: one `nagent-db` migration; the in-process map stays the
source of truth for hot entries, so existing tests keep passing.

## 3. Local project analysis (missing tool — flagged)

No local-FS agent exists. Add a feature-gated `local-fs` agent
(`local-fs-agent` cargo feature, default ON like other agents):

- `local_list_files(root, glob?)` and `local_read_file(root, path)` —
  **read-only**, no shell, no writes.
- Config `[agents.local_fs]`: `allowed_roots` (list of absolute paths,
  empty = feature disabled), `max_file_bytes` (default 256 KiB),
  `max_total_bytes` per call (default 2 MiB), `max_files` per listing
  (default 500), `follow_symlinks = false`.
- Security: canonicalise both root and target, reject any path outside
  `allowed_roots` (path-traversal guard), refuse symlinked escapes,
  binary-extension skip list. Confirmation card per call (it reads the
  user's disk); session override allowed. Never return file contents
  in error strings.
- Alternative considered: forcing users to upload local files through
  the existing Documents flow. Rejected as the primary path — too
  tedious for "analyse my local checkout of X"; keep Documents as the
  fallback for files outside `allowed_roots`.

## 4. Phasing

- **P0**: persistent L2 cache + ETag revalidation + rate-limit
  short-circuit (§2). No new tools; existing 11 tools get the cheaper
  cache. Tests: cache hit/miss/expiry/304 paths, per-account isolation.
- **P1**: the nine new GitHub tools (§1) with projections, caps, tests
  and doc sync.
- **P2**: `local-fs` agent (§3) with its security tests (traversal,
  symlink, cap) and docs.

## 5. Validation for every phase

`cargo fmt`, `cargo build --all-targets` zero warnings, `cargo clippy`,
`cargo test` (unit + `github_e2e.rs`-style loopback fixtures),
`cargo audit`. Doc sync: `docs/architecture.md` tool table + §2.6/§2.7,
`docs/integrations/github.md`, plus a `local-fs` doc page if P2 lands.

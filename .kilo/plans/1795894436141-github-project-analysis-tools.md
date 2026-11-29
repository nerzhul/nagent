# GitHub project analysis — residual work: persistent cache + local-fs

Status: residual plan. The nine project-analysis read tools of the
original `1795894436141` plan landed in `0e77e98` ("feat(github): add
nine project-analysis read tools") — tool modules under
`crates/nagent-agents/src/agents/github/`, descriptor entries in
`crates/nagent-agents/src/agents.rs`, caps under `[agents.github]` —
and are removed from this document. What remains is the persistent
GitHub cache (§1) and the local-fs agent (§2).

## 0. Current state (verified against the tree)

- The original eleven read-only `github_*` chat tools plus the nine
  project-analysis tools, all under
  `crates/nagent-agents/src/agents/github/` and funnelled through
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
- **Still missing**: a persistent, rate-limit-aware cache (§1), and any
  local-filesystem agent (§2) — only `read_document` (uploaded,
  encrypted PDF store) exists, so analysing a local repo today means
  manually uploading files as documents.

## 1. Persistent, rate-limit-aware GitHub cache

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

## 2. Local project analysis (missing tool — flagged)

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

## 3. Phasing

- **P0**: persistent L2 cache + ETag revalidation + rate-limit
  short-circuit (§1). No new tools; the existing tools get the cheaper
  cache. Tests: cache hit/miss/expiry/304 paths, per-account isolation.
- **P1**: `local-fs` agent (§2) with its security tests (traversal,
  symlink, cap) and docs.

## 4. Validation for every phase

`cargo fmt`, `cargo build --all-targets` zero warnings, `cargo clippy`,
`cargo test` (unit + `github_e2e.rs`-style loopback fixtures),
`cargo audit`. Doc sync: `docs/architecture.md` tool table + §2.6/§2.7,
`docs/integrations/github.md`, plus a `local-fs` doc page if §2 lands.

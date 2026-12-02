# Plan — server-side Shortcut defaults for the PR "Stories" button

Status: **landed in the working tree, uncommitted** — endpoint
`credentials/shortcut_api.rs::defaults`, resolver
`nagent-shortcut/src/defaults.rs`, e2e tests
`nagent-server/tests/shortcut_e2e.rs`, UI block in `github-prs.js`.
**Rev 2 — scope reduced to the PRs
dashboard "Stories" button only** (user decision): no `McpToolAgent`
change, no proxy injection, no chat-facing settings tool.

## 1. Goal

The PRs dashboard "Stories" button builds a chat prompt
(`storiesPromptFor` in
`crates/nagent-server/src/static/github-prs.js`) that asks the LLM to
call `mcp_shortcut_create_story` (or the native `shortcut_create_story`
when the opt-in feature is on). On the MCP path the caller's saved
Shortcut defaults are never applied — the story lands **unassigned**
and ignores the saved default team / workflow state.

Fix: resolve the user's Shortcut defaults **server-side** and hand
them to the UI, which embeds them verbatim in the prompt. The LLM
becomes a copyist; the defaults are applied because the server
resolved them, not because the MCP proxy is smart.

## 2. Design decision — endpoint returns configs, UI composes the prompt

The new endpoint returns **only the resolved settings** (id + human
name), never the full prompt text:

- The PR context (title, branch, labels, CI, linked stories) is
  already in the row client-side; a server-generated prompt would
  needlessly re-fetch the PR through the GitHub API.
- Which create-story tool is live (`mcp_shortcut_create_story` vs
  native) is resolved client-side (`shortcutToolName`,
  `github-prs.js`), so shaping the args to the target tool's schema
  belongs in the UI anyway.
- A neutral "defaults" payload is unit-testable in Rust and reusable
  by future UI flows.

Response shape (success):

```json
{
  "data": {
    "configured": true,
    "group": { "id": "<team-uuid>", "name": "Engineering" },
    "workflow_state": { "id": 500000002, "name": "Ready for Dev", "category": "unstarted" },
    "owner": { "id": "<member-uuid>", "mention_name": "jane" },
    "language": "fr",
    "templates": [ … ]
  }
}
```

`group_id` **and** `group_name` are both sent (user request): the API
needs the UUID, the LLM/user reads the name. Same for workflow state
and owner. `configured: false` (with empty fields) when the `shortcut`
vault service has no usable token. **Tokens never leave the server**
(AGENTS.md §6) — only the fields above are returned.

## 3. Endpoint

`GET /api/integrations/shortcut/defaults` under the `shortcut-api`
feature (pure-API surface, no LLM involved — same family as the
Stories dashboard `/api/integrations/shortcut/stories*`).

Implementation, in `crates/nagent-server/src/credentials/shortcut_api.rs`
(next to the existing Stories endpoints):

1. Read the caller's Shortcut auth from the vault
   (`access_token` OAuth preferred, else `api_token`) — same pattern
   as `shortcut_vault_auth` in `credentials/github_api.rs:262`.
2. Resolve each default:
   - `group` ← vault `default_team` (`{"id","name"}` JSON);
   - `workflow_state` ← vault `default_workflow_state`, else first
     `unstarted` state (by position) of vault `default_workflow`
     (`GET /workflows` via the shared `ShortcutClient`, cached);
   - `owner` ← vault `username` matched against `GET /members`
     (cached) → member UUID + mention name;
   - `language` ← vault `language`; `templates` ← vault
     `story_templates`.
3. The vault loaders currently private to
   `crates/nagent-agents/src/agents/shortcut/create_story.rs`
   (`load_default_team`, `load_default_workflow_state`,
   `load_default_workflow`, `derive_state_from_workflow`,
   `resolve_owner_id`/`find_member`) are factored into
   `crates/nagent-agents/src/agents/shortcut/mod.rs` so the server
   endpoint and the native agent share one implementation.
4. Audit row `shortcut_api_defaults_<outcome>` following the existing
   `write_api_audit` pattern; no credential in any log/error string.

## 4. UI changes — `crates/nagent-server/src/static/github-prs.js`

`storiesPromptFor(pr)`:

1. Fetches `GET /api/integrations/shortcut/defaults` (once, cached in
   a module promise like `agentNamesPromise`).
2. Embeds the resolved payload in the prompt instead of the current
   "do NOT set team / workflow_state_id (saved defaults apply
   silently)" rule — which is false on the MCP path today:
   - `args` for `<createTool>` = `{ name, story_type, description,
     labels?, preview: true }` **plus** the resolved defaults mapped
     to the live tool's arg names (`group_id`/`owner_ids`/
     `workflow_state_id` for the MCP tool — exact names verified
     against a live `tools/list` of `mcp.shortcut.com`; `team`/
     `workflow_state_id` for the native tool).
   - The prompt shows the human-readable names (`group.name`,
     `workflow_state.name`, `owner.mention_name`) alongside the ids
     so the approval card / chat reads nicely.
   - When `configured: false` or a field is missing, fall back to the
     current behavior (omit the arg) and add one line telling the LLM
     to ask the user for that field.

## 5. Out of scope (explicit)

- No change to `McpToolAgent` / the MCP proxy (`agent.rs`) — ad-hoc
  chat story creation via MCP keeps its current behavior.
- No new chat agent (`shortcut_get_settings` dropped).
- No `DEFAULT_SYSTEM_PROMPT` change.
- The "Analyze" button prompt is untouched.

## 6. Tests and docs

- Rust unit tests for the defaults endpoint: vault fields → resolved
  payload (group id+name, workflow state fallback chain, owner
  resolution), `configured: false` path, and a redaction test
  asserting no token field appears in the response (AGENTS.md §6).
- `cargo fmt`, `cargo build --all-targets` zero warnings,
  `cargo clippy`, `cargo test` (AGENTS.md §2-3).
- Doc sync in the same commit (AGENTS.md §5):
  `docs/integrations/shortcut.md` (new endpoint) and the PRs dashboard
  section of `docs/integrations/github.md` if it documents the Stories
  button; README env/config tables only if a new knob appears (none
  planned).

## 7. Open questions

1. Exact arg names in the remote `create_story` `inputSchema`
   (`mcp.shortcut.com`) — verify with a live `tools/list` before
   finalizing the JS arg mapping.
2. Endpoint name: `/api/integrations/shortcut/defaults` vs extending
   the existing per-PR `/shortcut` enrichment — the standalone route
   is preferred (no PR fetch needed server-side).

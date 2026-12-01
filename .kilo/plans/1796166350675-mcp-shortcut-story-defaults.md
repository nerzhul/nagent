# Plan — apply per-user Shortcut defaults on the MCP create-story path

Status: proposed, not started.

## 1. Goal

When the LLM creates a Shortcut story through the MCP server
(`mcp_shortcut_create_story` → `https://mcp.shortcut.com/mcp`), the
call is forwarded verbatim by `McpToolAgent::invoke`
(`crates/nagent-agents/src/agents/mcp/agent.rs`) and the remote
server knows nothing about the caller's nagent-side vault settings.
Result: the story is created **unassigned** (no `owner_ids`) and
ignores the saved **default team / workflow state** — only the
writing `language` is honoured today, via the per-user system block
(`USER_SHORTCUT_LANGUAGE_MARKER`, `crates/nagent-server/src/llm/prompt.rs`).

The native `shortcut_create_story` agent
(`crates/nagent-agents/src/agents/shortcut/create_story.rs`) applies
all of these server-side, but it lives behind the opt-in
`shortcut-agent` feature (off by default; MCP is the default
Shortcut surface in chat).

Goal: make the MCP path respect the same per-user defaults, and make
the LLM **ask for them** when they are not saved.

## 2. Matching the Shortcut MCP server — URL host, not `server_name`

`server_name` is the user-chosen registration name: the UI derives
`shortcut` from `https://mcp.shortcut.com/mcp`
(`nameFromUrl` in `crates/nagent-server/src/static/mcp-settings.js`)
but the name field is free-form (`mcp_servers.name` in
`crates/nagent-db/src/mcp_servers.rs`; `[agents.mcp].servers[].name`
for operator servers). A user naming the server `club` would break a
`server_name == "shortcut"` check, and a false positive would inject
Shortcut defaults into a non-Shortcut server.

**Decision:** match on the URL host — `mcp.shortcut.com` exactly, or
any `*.shortcut.com` suffix — checked on both `McpEndpoint::User`
(`row.url`) and `McpEndpoint::Static` (`McpServerConfig.url`).
`server_name == "shortcut"` stays only as a fallback convenience.

Extension point (not in v1): an explicit per-server
`vault_defaults_service = "shortcut"` field on the MCP server config /
`mcp_servers` row, so a self-hosted Shortcut MCP-compatible endpoint on
another host can opt in without code changes.

## 3. Server-side default injection in `McpToolAgent::invoke`

When the host matches AND the remote tool is a story-create write
(`tool.name == "create_story"`; confirm the exact name against the
live `tools/list` of `mcp.shortcut.com`), merge the caller's saved
defaults into the args **after `sanitize_args`** (so injected keys are
not dropped as undeclared) and **without overriding explicit LLM
args**:

| Injected arg | Source | Resolution |
| --- | --- | --- |
| `owner_ids: [<member-uuid>]` | vault `shortcut.username` | matched against `GET /members` (cached per user) — reuse the `resolve_owner_id` logic from `create_story.rs` |
| `group_id` | vault `shortcut.default_team` (`{"id","name"}` JSON) | sent as-is (team UUID) |
| `workflow_state_id` | vault `shortcut.default_workflow_state`, else first `unstarted` state (by position) of vault `shortcut.default_workflow` | reuse `load_default_workflow_state` / `load_default_workflow` / `derive_state_from_workflow` |

Arg names must match the remote `inputSchema` of `create_story`
(verify the real keys — `group_id` vs `team_id`, `owner_ids`,
`workflow_state_id` — against a live `tools/list`; map if different).

**Failure policy:**
- A saved field is malformed → `InvalidArguments` telling the LLM to
  fix it in Settings → Integrations → Shortcut (same contract as the
  native agent).
- `username` not saved → `owner_ids` is omitted (Shortcut then
  defaults the owner to the token's member) and the LLM-facing layer
  (§4) tells the model to ask the user for their mention name.
- Team / workflow-state not saved → omitted; the remote server uses
  its own defaults. The settings tool + prompt let the LLM ask the
  user instead of guessing.

Shared loaders (`load_default_team`, `load_default_workflow_state`,
`load_default_workflow`, `derive_state_from_workflow`,
`resolve_owner_id`, `find_member`) are factored out of
`create_story.rs` into `crates/nagent-agents/src/agents/shortcut/mod.rs`
so both the native agent and the MCP path use one implementation.

The Shortcut REST calls (`GET /members`, `GET /workflows`) go through
the existing `ShortcutClient` + per-user cache (`cached_get`), with
the user's own Shortcut token from the vault — the MCP path then never
needs the remote server to know the defaults.

## 4. LLM-callable settings tool + prompt instruction

So the MCP flow actively *asks for* the user's Shortcut settings when
they are missing:

1. New read-only agent **`shortcut_get_settings`**, registered in the
   default build alongside `shortcut-api` (NOT behind the opt-in
   `shortcut-agent`). Returns only the non-secret vault fields:
   `default_team`, `default_workflow`, `default_workflow_state`,
   `username`, `language`, `story_templates`. Never returns
   `api_token` / `access_token` / `refresh_token` (AGENTS.md §6).
   `ConfirmationDecision::Allow`, `untrusted_output() == false`.
2. `DEFAULT_SYSTEM_PROMPT` (`prompt.rs`, next to the
   `USER_SHORTCUT_LANGUAGE_MARKER` bullet): before calling
   `mcp_shortcut_create_story` or `shortcut_create_story`, call
   `shortcut_get_settings` once; pass `team` / `workflow_state_id` /
   owner from the saved defaults; only ask the user in chat when a
   required field is missing — never guess.

## 5. Files touched

- `crates/nagent-agents/src/agents/mcp/agent.rs` — host matching
  helper (`is_shortcut_mcp_url`) + injection hook in `invoke` (after
  `sanitize_args`, before `call_tool`).
- `crates/nagent-agents/src/agents/shortcut/mod.rs` — factor the
  shared vault loaders / owner resolution out of `create_story.rs`.
- `crates/nagent-agents/src/agents/shortcut/create_story.rs` — switch
  to the shared loaders (no behavior change).
- New `crates/nagent-agents/src/agents/shortcut/get_settings.rs` +
  registration in `agents.rs` / `shortcut_service.rs`.
- `crates/nagent-server/src/llm/prompt.rs` — system-prompt bullet +
  its marker test (the file already asserts markers at
  `prompt.rs:926-930`).
- Docs (same commit, AGENTS.md §5): `docs/integrations/mcp.md` and
  `docs/integrations/shortcut.md` sections on the MCP create-story
  defaults; `README.md` only if a config/env surface changes.

## 6. Tests

- Unit: `is_shortcut_mcp_url` (exact host, subdomain, non-Shortcut
  host, malformed URL); arg-merge precedence (explicit LLM arg wins
  over vault default; injected keys survive `sanitize_args`);
  `get_settings` redaction (token fields absent from output).
- `cargo fmt`, `cargo build --all-targets` zero warnings,
  `cargo clippy`, `cargo test -p nagent-agents` (AGENTS.md §2-3).

## 7. Open questions (to settle before implementation)

1. Exact arg names in the remote `create_story` `inputSchema` — must
   be verified against a live `tools/list` call to
   `https://mcp.shortcut.com/mcp`.
2. Whether a missing `username` should hard-fail with an
   "ask the user" `InvalidArguments` (stricter, guarantees assignment)
   or stay a silent omission (current remote behavior). The plan
   above keeps it non-blocking; the stricter variant is a one-line
   change if preferred.

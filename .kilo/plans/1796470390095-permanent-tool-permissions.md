# Permanent tool permissions — "Always allow" on the approval card + revocation in Settings

Status: **implemented** (2026-12-05), validated under workspace
edition 2024 (the workspace moved to `edition = "2024"` / Rust 1.100
the same day — see `Cargo.toml`, `Dockerfile`, `README.md`, CI
`dtolnay/rust-toolchain@1.100`; `cargo fmt` re-applied workspace-wide
in style 2024). This is the "future plan"
explicitly anticipated by `docs/architecture.md` §3.4
("A future plan can persist the override set to `nagent_db` if
needed"). Implementation notes vs the plan: the migration id is
`0022` (latest existing at plan time was `0021_task_params`, the §0
table's `0017` was stale); the `<dialog>` modal fallback
(`openApprovalModal`) turned out to be dead code, so only the inline
approval card got the 4th button (§5 item 4); the Settings revoke
call goes through `useApi().del(...)` which attaches the CSRF header
automatically (§6 item 3). Gates: `cargo build --workspace
--all-targets` zero code warnings, `cargo clippy --workspace
--all-targets` clean, `cargo fmt --check` clean, `cargo audit` no
vulnerabilities, `cargo test --workspace --no-fail-fast` green except
two pre-existing failures unrelated to this plan
(`nagent-agents` `github::loopback::repo_account_resolution_…` and
`nagent-server` `static_assets::chat_js_carries_math_bracket_normalizer`
— both fail identically without this plan's changes).

Goal: give the user a **fourth button on the tool-approval card —
"Always allow" (définitivement)** — that persists a per-user
`tool_permissions` row in `nagent_db` and survives sessions and
server restarts; and give Settings a **Tools tab** where every
permanently-allowed tool is listed with a **Revoke** button. The
session-wide "Toujours pour cette session" override
(`[APPROVE_ALWAYS:…]`) stays as-is; the new sentinel is
`[APPROVE_PERMANENT:tool_name]`.

Scope guard: the grant path is **user-initiated only** (approval
card click). The LLM can never grant a permanent permission by
itself. Pinned always-ask tools (`email_send`, destructive MCP
tools) stay always-ask: they get `allow_permanent_override() =
false` and the 4th button is hidden for them. The direct-invoke
route (`/v1/agents/:name/invoke`) stays honest — the bypass lives
only in the tool loop, exactly like the session override today.

## 0. Verdict: one new per-user table + one new sentinel + one new Settings tab

The existing machinery already has every seam this feature needs:

| Concern | Existing seam (verified 2026-12-05) | This plan |
| --- | --- | --- |
| Per-session overrides (in-memory) | `PermissionStore` + `SessionPermissionState.session_overrides` (`crates/nagent-server/src/llm/permission.rs:53`, `:295-320`); bypass at `llm/tool_loop.rs:831` (`has_override`) gated by `Agent::allow_session_override()` | keep; add a **persistent** layer consulted next to it |
| Decision sentinels | `parse_decision_prefix` + `DecisionPrefix` (`permission.rs:64-160`); intercept `run_permission_intercept` called from `llm/proxy.rs:503` | add `DecisionPrefix::ApprovePermanent { tool_name }` for `[APPROVE_PERMANENT:tool_name]` |
| Per-user persistence pattern | `mcp_servers` (migration `0016`, repo `nagent-db/src/mcp_servers.rs` enum Sqlite/Postgres + `ScopedMcpServers`, `UserDb::mcp_servers()` at `nagent-db/src/lib.rs` ~`:470`, types at `types.rs:400`) | migration `0022_tool_permissions` + `nagent-db/src/tool_permissions.rs` + `UserDb::tool_permissions()` + `ToolPermissionRow` |
| Auth-protected CRUD routes | `memories/routes.rs` (`GET /api/memories`, CSRF-checked `DELETE /api/memories/:id`, 404 on cross-user), mounted via `mount_memories` in the `auth.enabled` block of `http/mod.rs:330` | `tool_permissions/routes.rs` (`GET /api/tool-permissions`, `DELETE /api/tool-permissions/:tool_name`) + `mount_tool_permissions` merged next to `mount_memories` |
| DB handle reachable from the LLM path | `AppState.auth: Option<AuthState>`, `AuthState.store: nagent_db::Db` (`state.rs:140-141`); proxy handler already holds `State<Arc<AppState>>` (`proxy.rs` uses `app.mcp`, `auth_state.0`) | pass `app.auth.as_ref().map(|a| a.store.clone())` into `run_permission_intercept` and `run_tool_loop` |
| Opt-out flag on the trait | `Agent::allow_session_override()` default `true` (`nagent-agents/src/agents.rs:637`); overridden `false` in `agents/email/send.rs:144` (`email_send`) and `agents/mcp/agent.rs:572` (`!self.tool.destructive`) | add `Agent::allow_permanent_override()` default `true`, same two overrides `false` |
| Approval card UI | `static/chat.js` `appendApprovalCard` (~`:2085`, buttons at `:2140-2167`), `sendPermissionDecision` (sentinel build), `setApprovalCardState` (`:2196`); modal `openApprovalModal` (`:3250`); `approval_prompt_json` in `permission.rs` | 4th button "✓ Always allow" → kind `"permanent"`; new `permanent_allowed` field in the prompt JSON hides the button for pinned tools |
| Settings tabs | `index.html` `#settings-nav` (`v-for="s in sections"`, `:935-955`) + `<section data-section-page="…">` (privacy `:957`, llm `:1050`, integrations `:1250`, mcp `:1291`); `settings-nav-view.js` `SECTIONS`; section switching in `mode.js:139`; per-section Vue app via `mountApp("#settings-x", …)` + `app-shell-mounted` listener; script tags at end of `index.html` (`:1624-1643`) | new `tools` section + `static/settings-tools.js` |
| CSRF from the SPA | `window.nagentAuth.csrfHeaders()` → `x-csrf-token` (`static/auth.js:264-267`); server `check_csrf` (`auth/middleware.rs`, used in `memories/routes.rs:99`) | DELETE sends `nagentAuth.csrfHeaders()` |
| Audit rows | `Events::record(NewAuthEvent)` (`nagent-db/src/events.rs:49`); kind table in the module doc (`:3-…`); `target_service` may carry the tool name (not a secret, AGENTS.md §6) | kinds `tool_permission_grant` / `tool_permission_revoke` |
| Migrations | `sqlx::migrate!("./src/migrations")` (`nagent-db/src/migrate.rs:27`); latest is `0021_task_params` | `0022_tool_permissions.{up,down}.sql` is the next free id |
| Kill-switch pattern | `allow_user_memory` in `config/llm.rs` (~`:262`, env parse `:518`) | `allow_permanent_tool_permissions` in `[llm]`, env `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS`, default `true` |

## 1. Phase 1 — DB layer: migration, repo, types, accessor, audit kinds

1. **`crates/nagent-db/src/migrations/0022_tool_permissions.up.sql`**
   (and `.down.sql` dropping the table), mirroring `0016_mcp_servers`:
   ```sql
   CREATE TABLE IF NOT EXISTS tool_permissions (
       id         TEXT NOT NULL PRIMARY KEY,
       user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
       tool_name  TEXT NOT NULL,               -- snake_case agent name
       created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
       UNIQUE (user_id, tool_name)
   );
   CREATE INDEX IF NOT EXISTS tool_permissions_user
       ON tool_permissions (user_id);
   ```
   `UNIQUE(user_id, tool_name)` makes grant idempotent; the repo maps
   the unique violation to `Error::Conflict` like
   `mcp_servers::conflict_if_unique_violation`.
2. **`crates/nagent-db/src/tool_permissions.rs`** (new), cloned from
   `mcp_servers.rs` shape: `enum ToolPermissions { Sqlite(..), Postgres(..) }`
   with `new(&AnyPool)`, `for_user(Uuid) -> ScopedToolPermissions`,
   and methods `list(user_id) -> Vec<ToolPermissionRow>`,
   `has(user_id, tool_name) -> bool`,
   `grant(user_id, tool_name) -> Result<bool /*inserted*/, Error>`
   (`INSERT … ON CONFLICT DO NOTHING`, portable across sqlite/pg via
   the two engine impls), `revoke(user_id, tool_name) -> Result<u64, Error>`
   (rows affected; `0` = absent or foreign-owned → 404 at the HTTP
   layer). Scoped view drops `user_id` from per-row methods so a
   handler cannot touch another user's rows.
3. **`types.rs`**: `ToolPermissionRow { id: Uuid, tool_name: String,
   created_at: DateTime<Utc> }` next to `McpServerRow` (`:400`).
4. **`lib.rs`**: `pub mod tool_permissions;` + re-export, and
   `UserDb::tool_permissions()` next to `mcp_servers()` (~`:470`).
5. **`events.rs`**: add `tool_permission_grant` / `tool_permission_revoke`
   to the kind table in the module doc; rows recorded with
   `target_service = tool_name` (a tool name is not a credential —
   AGENTS.md §6 does not apply).
6. Unit tests in the repo module (sqlite in-memory): grant idempotency,
   has/list/revoke scoping (cross-user invisible).

## 2. Phase 2 — trait flag + tool-loop bypass

1. **`nagent-agents/src/agents.rs`** (~`:637`, next to
   `allow_session_override`): add to the `Agent` trait
   ```rust
   fn allow_permanent_override(&self) -> bool { true }
   ```
   with a doc comment mirroring the session one. Overrides:
   - `agents/email/send.rs:144` → `false` (`email_send` stays
     always-ask forever, not just per session);
   - `agents/mcp/agent.rs:572` → `!self.tool.destructive` (same
     posture as the session override).
2. **`llm/tool_loop.rs`**: `run_tool_loop` (signature `:158`) gains
   one param `tool_perms: Option<nagent_db::Db>` (clone of
   `AuthState.store`; `None` on the `auth.enabled = false` trust
   boundary, same as `resolver`). At loop start, when
   `Some(db)` and `user_id != Uuid::nil()`, load the user's set once:
   `let permanent: HashSet<String> = db.tool_permissions().list(user_id).await…`
   (one query per chat request — revocation in Settings therefore
   takes effect on the **next** chat request, no cache invalidation
   needed). At the gate (`:831`):
   ```rust
   let session_override = chat_session_id.map(|sid| permission_store.has_override(sid, &name)).unwrap_or(false);
   let permanent_override = permanent.contains(&name);
   let agent = agents.get(&name);
   let force_allow = (session_override && agent.allow_session_override())
       || (permanent_override && agent.allow_permanent_override());
   ```
   The direct-invoke route is untouched (bypass stays at this call
   site only).
3. **`llm/proxy.rs`**: at the `run_tool_loop` call (~`:632`) and the
   `run_permission_intercept` call (~`:503`), pass
   `tool_perms = app.auth.as_ref().map(|a| a.store.clone())`
   (the handler already has `State<Arc<AppState>>`).

## 3. Phase 3 — sentinel `[APPROVE_PERMANENT:tool_name]` + intercept persistence

In `llm/permission.rs`:

1. `DecisionPrefix` gains `ApprovePermanent { tool_name: String }`;
   `parse_decision_prefix` recognises `[APPROVE_PERMANENT:<name>]`
   with the existing `is_safe_tool_name` check (snake_case, ≤64
   chars). Mid-message occurrences still return `None`.
2. `run_permission_intercept` gains a param
   `tool_perms: Option<nagent_db::Db>`. On `ApprovePermanent`:
   - look the agent up in `agents` (reject unknown names — never
     persist a tool that does not exist in this build);
   - if `!agent.allow_permanent_override()` → do **not** persist;
     fall back to session-only behaviour (same as `ApproveAlways`)
     so a forged sentinel cannot elevate a pinned tool;
   - otherwise `db.tool_permissions().for_user(user_id).grant(tool_name)`
     (idempotent), record audit `tool_permission_grant`, and also
     `permission_store.add_override(sid, tool_name)` so the current
     session benefits immediately;
   - then behave exactly like `ApproveAlways`:
     `rewrite_refusal_after_approval(new_messages, &tool_name)` +
     `ensure_servable_tail`.
3. `approval_prompt_json` gains `"permanent_allowed": bool` (from
   `agent.allow_permanent_override()`, computed in `tool_loop.rs`
   where the agent is in scope) so the UI can hide the 4th button.
4. `shape_permission_body` (test-only helper) handles the new
   variant like `ApproveAlways`.
5. Unit tests: parse approve-permanent (valid / unsafe name /
   mid-message / malformed), intercept persists + idempotent grant,
   intercept refuses to persist for pinned tools, refusal-rewrite
   applied.

## 4. Phase 4 — HTTP API: list + revoke

New module `crates/nagent-server/src/tool_permissions/{mod.rs, routes.rs}`
(cloned from `memories/`):

- `GET /api/tool-permissions` → `200 { "data": [ { "tool_name", "created_at" } ], "count": N }`,
  newest first. Handler shape: `State(state): State<Arc<AppState>>,
  Extension(user): Extension<AuthUser>` →
  `state.auth.as_ref()?.store.for_user(user.id).tool_permissions().list()`.
- `DELETE /api/tool-permissions/:tool_name` → `check_csrf(&headers, &user)?`
  (same as `memories/routes.rs:99`), validate `tool_name` with the
  snake_case rule, `revoke(...)`, `affected == 0` → `AuthError::NotFound`
  (cross-user and missing are indistinguishable), else `204`.
  Audit `tool_permission_revoke`.
- `build_tool_permissions_router(state)`; when the kill-switch
  (§7) is off, mount an empty router.
- `http/mod.rs`: `mount_tool_permissions(state.clone())` merged in
  the `auth.enabled` protected block next to `mount_memories`
  (`:330`). `RequireAuth` + CSRF middleware apply automatically.
- E2E tests in `crates/nagent-server/tests/` (pattern of the existing
  memories/shortcut e2e): list empty → grant via sentinel → list shows
  it → DELETE with CSRF → 204 → list empty → DELETE again → 404;
  cross-user DELETE → 404; DELETE without CSRF → 403.

## 5. Phase 5 — chat UI: 4th button on card + modal

`static/chat.js`:

1. `appendApprovalCard` (~`:2140`): add a 4th button
   `✓ Toujours autoriser` (`chat-approval-card__button--forever`),
   hidden when `prompt.permanent_allowed === false`, calling
   `sendPermissionDecision(toolCallId, toolName, "permanent")`.
2. `sendPermissionDecision`: kind `"permanent"` → sentinel
   `[APPROVE_PERMANENT:${toolName}]`; `entry.dataset.state =
   "approved-permanent"`.
3. `setApprovalCardState`: kind `"permanent"` → result class
   `--forever`, text `✓ Toujours autorisé \`tool\` — révocable dans
   Réglages → Outils`.
4. `openApprovalModal` (`::3250`): **not done** — the `<dialog>` modal
   fallback is dead code (no caller left since the inline card became
   the primary surface, see chat.js:5333); only the inline card got
   the 4th button.
5. `static/style.css`: styles for `__button--forever` and
   `__result--forever` matching the existing allow/always/deny trio.
   No comments in CSS/JS (AGENTS.md §4).

## 6. Phase 6 — Settings "Tools" tab (list + revoke)

1. `index.html`: new `<section class="settings-section"
   id="settings-tools" data-section-page="tools" hidden …>` after the
   MCP section (`:1291`), with a help paragraph, a `<ul
   id="settings-tools-list">` and an empty-state `<li>`; add
   `<script type="module" src="/static/settings-tools.js">` next to
   the other settings scripts (`:1638-1643`).
2. `settings-nav-view.js`: add `{ id: "tools", label: "Tools", icon: … }`
   to `SECTIONS`. Section switching in `mode.js` works off
   `data-section-page` — no change needed there.
3. `static/settings-tools.js` (new, cloned from `settings-privacy.js`
   mount pattern): Vue app on `#settings-tools`; on mount
   `fetch("/api/tool-permissions")`; render one row per tool
   (`tool_name` chip + `created_at` + **Révoquer** button);
   revoke = `api.del("/api/tool-permissions/" + encodeURIComponent(name))`
   via `useApi()` from `vue-support.js` — mutating requests get the
   `x-csrf-token` header automatically — then remove the row (or show
   the error banner on failure).
4. `style.css`: list styles reusing `.settings-integrations-list`
   conventions (no comments).

## 7. Phase 7 — kill-switch + docs sync (AGENTS.md §5)

1. `[llm] allow_permanent_tool_permissions = true` (env
   `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS`) in `config/llm.rs`
   (next to `allow_user_memory`, ~`:262` + env parse `:518`) and
   `config_file.rs`. When `false`: the intercept grants
   session-only, the loop bypass ignores the DB, the routes mount
   empty, and the UI hides the 4th button (`permanent_allowed:
   false`).
2. Doc surfaces to update in the same change:
   `docs/architecture.md` §3.4 (replace the "future plan can persist
   the override set" note at ~`:920` with the permanent-permission
   description; add the new sentinel to the `:904` list),
   `docs/llm-configuration.md` (new env var), and the
   "Toujours pour cette session" mentions in
   `docs/integrations/{caldav,github,shortcut,local-exec}.md`.

## 8. Phase 8 — tests & quality gates

- `cargo test` — new unit tests (§1, §3) + e2e (§4); existing
  `permission.rs` tests keep passing (the three old sentinels are
  unchanged).
- `cargo fmt`, `cargo build --all-targets` with zero warnings,
  `cargo clippy`, `cargo audit` (AGENTS.md §2).
- Manual UI checklist: grant via card → new chat session → tool runs
  without card; restart server → still allowed; Settings → Tools →
  Révoquer → next call asks again; `email_send` card has no 4th
  button and a forged `[APPROVE_PERMANENT:email_send]` does not
  persist.

## 9. Risks / edge cases

- **Restart semantics**: permanent rows survive restarts (that is
  the point); pending approvals and session overrides still die with
  the process — unchanged.
- **Revocation latency**: the loop loads the set once per chat
  request, so a revoke applies to the next request; a call already
  mid-flight is unaffected. Acceptable and documented.
- **Unknown / renamed tools**: grant is validated against the live
  registry at click time; rows naming tools that later disappear
  from the build are inert (the loop's `agents.get(&name)` miss
  keeps the error path) and can be revoked from Settings.
- **Prompt injection**: the sentinel must be the first token of the
  user message (existing `parse_decision_prefix` rule); the LLM
  cannot emit it on the user's behalf.
- **No credentials involved**: only snake_case tool names are
  stored — AGENTS.md §6 redaction does not apply, but
  `target_service` in audit rows stays name-only.
- **Cross-user**: every repo method is `user_id`-scoped; DELETE of a
  foreign row returns 404, never 403-with-existence-leak.

# Named saved prompts — "Recurring tasks" tab with sandbox + optional `/command`

Status: **P0 + P1 landed** (migration 0014, `saved_prompts` repository,
`/api/prompts` CRUD, Tasks top tab with sandbox, `/name` slash commands
with UNIQUE-enforced dedup). **P2 open**: `list_prompts` chat tool.

Goal: let the user **save a prompt under a name** and **re-launch it in
one action**, so recurring complex tasks ("review this week's PRs",
"summarise my backlog", "analyse repo X") are one click instead of
re-typing a long prompt. Management lives in a **dedicated top tab**
("Tâches récurrentes" / Recurring tasks) with a **sandbox area** to
write and try the prompt before saving — not in Settings. Saving can
optionally also register a `/name` slash command in the chat composer,
with duplicate protection.

## 0. Current state (verified against the tree)

- Closest existing pattern: the per-user `story_templates` vault field
  (JSON array of `{name, story_type?, labels?, description_template?}`)
  read by `shortcut_list_templates` and edited in the integrations UI.
  Scoped to the `shortcut` service and story-shaped — not reusable for
  arbitrary prompts.
- Chat history is per-session in `localStorage` (`chat-sessions.js`);
  there is no prompt library, no slash commands, and no way to
  re-inject a saved text into the composer programmatically
  (`chat.js` exposes no `window.__nagentChat` handle yet).
- Memories (`crates/nagent-server/src/memories/`) are LLM-managed
  long-term facts, not user-authored runnable prompts — wrong fit.
- Top tabs are modes in `mode.js` (`PAIRS`, `VALID_MODES`, persisted in
  `localStorage["nagent.mode"]`); Stories/PRs tabs are hidden until an
  integration checkbox enables them — the tasks tab is **always
  visible** (no integration needed).

## 1. Storage

New `saved_prompts` table in `nagent-db` (prompts are not secrets, so
plaintext like `chat_messages`, behind the usual `for_user`
capability view). Migration `0014_saved_prompts.{up,down}.sql`:

```
saved_prompts(id TEXT PRIMARY KEY,          -- uuid
              user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
              name TEXT NOT NULL,           -- slug, UNIQUE per user (COLLATE NOCASE)
              description TEXT NOT NULL DEFAULT '',
              prompt TEXT NOT NULL,
              variables TEXT NOT NULL DEFAULT '[]',  -- JSON array of strings
              position INTEGER NOT NULL DEFAULT 0,
              created_at / updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
              UNIQUE(user_id, name))
```

- `name`: slug `[a-z0-9][a-z0-9-_]{0,40}`, case-insensitive unique per
  user (enforced by the UNIQUE index; the API maps the violation to a
  409 with the existing name — **no duplicates, ever**).
- `variables`: optional list of placeholder names; occurrences of
  `{name}` in `prompt` are substituted at launch (§4).
- REST routes on the auth-protected subtree (mounted next to
  `mount_memories` in `http/mod.rs`):
  `GET /api/prompts`, `POST /api/prompts`, `PUT /api/prompts/:name`,
  `DELETE /api/prompts/:name`. Non-GET verbs are CSRF-checked
  (`check_csrf`), cross-user access returns 404 via the scoped repo.
  No `POST /api/prompts/:name/run` — running is a client-side
  expansion + normal chat send (§4).

## 2. "Recurring tasks" top tab (management UI)

New always-visible mode `tasks` in `mode.js` (`mode-tasks-btn` /
`view-tasks`, before Settings), backed by a new classic script
`static/tasks.js`. The view has two panes:

1. **List pane** — saved prompts (name, description, `/name` badge if
   the slash command exists), each with Run / Edit / Delete buttons.
   Run = expand + jump to Discussion + send (§4).
2. **Sandbox pane** ("bac à sable") — editor form: name, description,
   prompt textarea, variables field, **"Try it" button** and **Save**.
   - *Try it* expands `{variables}` (small inline modal asking for each
     value; missing values stay literal) and sends the expanded prompt
     to the chat: switches to Discussion mode and calls
     `window.__nagentChat.send(text)` (new minimal handle in `chat.js`
     wrapping the existing `sendTyped(text)` path — no parallel send
     implementation). The result streams in the chat as usual; the
     user comes back to the tab to save. Nothing is persisted from a
     sandbox run except the normal chat history.
   - *Save* validates name slug + uniqueness against the server
     (409 → inline error "name already used"), then POSTs. A
     **"also create `/name` command" checkbox** (on by default when the
     name is a valid slug and not already taken) is informational only:
     the `/command` IS the saved prompt's name — there is nothing extra
     to store, so no duplicate can exist by construction. The checkbox
     only controls whether the composer autocomplete surfaces it
     (all saved prompts are surfaced; the checkbox is kept as a
     discoverability hint in the UI copy, not as separate state).

## 3. Slash commands in the composer (on-demand only)

Recurring tasks are **never surfaced unprompted**: nothing about them
is injected into the LLM system prompt (`llm/prompt.rs` stays free of
any saved-prompt block), and the only in-chat surface is the slash
autocomplete, which opens **only when `/` is typed at the start of the
message or after a whitespace** — a `/` inside a word or path
(`api/v1`) never triggers it. Everything else lives exclusively on the
Tasks tab.

In `chat.js`, on `input` in `#chat-input`: if the text before the
caret matches `(?:^|\s)/([a-z0-9-_]*)$`, show an autocomplete dropdown
(fetched once from `GET /api/prompts`, cached + refreshed on save /
delete events). Selecting `/name` replaces the `/token` with the
expanded prompt (prefill only — the user can edit before sending;
Enter sends as usual). Unknown `/foo` stays literal text. Expansion
at send time means history stores the **expanded** text (what actually
ran) — deliberate, keeps history truthful.

Duplicate protection: the slash command namespace is the
`saved_prompts.name` column with its `UNIQUE(user_id, name)` index —
a second prompt with the same name is rejected with 409 at save time,
so `/name` can never be ambiguous.

## 4. Launching (expanded text = normal user message)

Both entry points (tab Run button, `/name` in composer) expand
variables and call `__nagentChat.send(expanded)` (or prefill for the
slash picker). No new server execution path.

## 5. Chat-tool visibility (optional P1)

A local read-only tool `list_prompts` (no network → no confirmation,
like `shortcut_list_templates`) so the LLM can discover saved prompts.

## 6. Phasing

- **P0**: migration 0014 + `saved_prompts` repository (sqlite +
  postgres, scoped view) + `/api/prompts` CRUD routes + e2e tests
  (auth scoping, 409 on duplicate name, CSRF on writes).
- **P1**: `tasks` mode + tab + `tasks.js` (list pane + sandbox pane
  with Try-it via `__nagentChat.send`) + `__nagentChat` handle in
  `chat.js` + slash-command autocomplete in the composer.
- **P2**: `list_prompts` chat tool + LLM discoverability.

## 7. Validation

`cargo fmt`, `cargo build --all-targets` zero warnings, `cargo clippy`,
`cargo test` (db tests on sqlite + Postgres CI parity via
`NAGENT_TEST_PG_URL`; server e2e with loopback), `cargo audit`.
Doc sync: `docs/architecture.md` (table + routes + new mode),
`docs/ui_features.md` (tasks tab, sandbox, slash commands). Zero
comments in JS/HTML/CSS files (AGENTS.md §4).

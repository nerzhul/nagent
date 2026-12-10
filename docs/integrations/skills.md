# Per-user skills (plan 1796053196518)

> **Status**: phase 1 shipped (storage + CRUD + Settings UI). Phase 2
> (LLM wiring: `SkillSource` trait, `load_skill` / `save_skill`
> agents, per-round skills block in the system prompt) is planned —
> see `.kilo/plans/1796053196518-user-skills.md`.

## What a skill is

A skill is a **personal, named bundle of markdown instructions** owned
by one user: a one-line `description` (used for discovery) and a
`body` (the instructions the model loads on demand). Skills are data
the user owns, close to a saved prompt — stored **plaintext** like
`mcp_servers`, never in the credentials vault, because they are not
secrets (AGENTS.md §6 applies to the body the same way as to any
user-authored text: errors, logs and audit rows carry the skill
name only, never the body).

Skills are strictly per-user in v1: every row is scoped to its
`user_id`, cross-user access is an invisible `404`, and there is no
sharing, no operator-level directory and no remote import.

## Storage (phase 1, shipped)

Migration `0026_skills.{up,down}.sql` creates the `skills` table:

```
id TEXT PK, user_id TEXT REFERENCES users(id) ON DELETE CASCADE,
name TEXT,               -- slug [a-z0-9][a-z0-9-_]{0,40}, the load_skill handle
 description TEXT DEFAULT '',  -- one-liner shown in the injected block
body TEXT,               -- markdown instructions
enabled INTEGER DEFAULT 1,
position INTEGER DEFAULT 0,   -- list ordering
created_at / updated_at TEXT,
UNIQUE (user_id, name)
```

The repository (`nagent-db/src/skills.rs`) mirrors `mcp_servers.rs`:
an engine-agnostic `Skills` enum (sqlite / postgres) plus a
`ScopedSkills` view obtained via `store.for_user(user_id).skills()`.
Caps enforced in both the repo and the HTTP layer:
`MAX_SKILL_BODY_BYTES` (32 KiB), `MAX_DESCRIPTION_BYTES` (512),
`MAX_SKILLS_PER_USER` (64). A `UNIQUE (user_id, name)` violation maps
to `Error::Conflict` → HTTP 409.

## HTTP surface (phase 1, shipped)

Mounted by `mount_skills` on the auth-protected subtree
(`RequireAuth` + CSRF on the mutating verbs):

- `GET /api/skills` — list the caller's skills (metadata + body; the
  user owns them), ordered by `position`.
- `POST /api/skills` — create (201; 409 on duplicate name, 400 on
  slug / cap violations); appended at the end when `position` is
  omitted.
- `PUT /api/skills/:name` — replace (rename allowed; 404 when absent
  or foreign-owned, 409 on collision).
- `DELETE /api/skills/:name` — 204 / 404.

No audit rows on this HTTP CRUD (non-secret user content, like
`mcp_servers`).

## Settings UI (phase 1, shipped)

Settings → **Skills** (`#settings-skills`, nav entry in
`settings-nav-view.js` `SECTIONS` between MCP and Tools, logic in
`static/skills.js`): an add/edit form (slug name, one-line
description, markdown body up to 32 KiB, enabled checkbox) and a row
list with Enable/Disable, Edit and Delete (confirm dialog). Mutations
go through `/api/skills*` with the CSRF header.

## Phase 2 (planned): the LLM can discover, load and create skills

- `SkillSource` capability trait in `nagent-agents` (mirrors
  `MemorySource`), threaded through `UserContext`; DB-backed
  `UserDbSkillSource` adapter in `nagent-server/src/skills/adapter.rs`.
- `load_skill` agent (read-only, `Allow`) returns the full body;
  `save_skill` agent writes a skill **only when the user explicitly
  asks in chat**, behind the approval card which renders name +
  description + body. `save_skill` is pinned always-ask:
  `allow_session_override() = false` and
  `allow_permanent_override() = false`, so no session-wide or
  permanent "always allow" can ever skip its card (there is no
  per-agent invoke HTTP route in any build, AGENTS.md §9).
  No `delete_skill` agent in v1 —
  deletion stays in the Settings UI.
- A per-user skills block (`USER_SKILLS_MARKER`) is injected into the
  system prompt right after the admin prompt on every round, listing
  enabled skills as `name — description`, BM25-ranked against the
  latest user message and byte-capped; the model calls `load_skill`
  to pull a full body only when relevant (progressive disclosure).
- Kill-switches: `SKILLS_ENABLED=false` (subsystem off) and
  `LLM_ALLOW_USER_SKILLS=false` (no injection + defensive strip in
  `llm/privacy.rs`).

Doc note: A3 presets (plan 1791234616248) are operator-shipped
starters for the composer system-prompt textarea; skills are the
per-user, LLM-loaded counterpart.

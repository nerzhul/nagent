# From the GitHub PR list: one-button PR analysis + related story shortcuts

Status: **P0 landed** — `preview` arg on `shortcut_create_story`, PR-row
Analyze/Stories buttons, story-preview card with Publish/Refine in chat.
**P1 open**: deep analysis once plan 1795894436141 P1 ships the
files/diff/reviews GitHub tools; refine via `web_fetch` / local-fs.

Goal: from the existing **PRs dashboard** (`static/github-prs.js` +
`GET /api/integrations/github/prs`), add an **"Analyze" button per PR**
that launches a deep PR analysis in chat, and a **"Create stories"
button** that turns the analysis into Shortcut stories using the saved
story shortcuts (`story_templates`) — one click each.

## 0. Current state (verified against the tree)

- PRs dashboard: pure-API list (`github_api.rs`) + `github-prs.js`
  table with repo/state/account filters, CI enrichment, client-side
  sort. No per-row action buttons today.
- Chat tools can read a PR's **metadata + capped body**
  (`github_get_pr`) but **not** its code: no files, no diff, no
  commits, no reviews/comments.
- Story creation from chat exists: `shortcut_create_story`
  (`create_story.rs`) with `template` (from the `story_templates` vault
  field), default team/workflow/state, owner resolution, BM25
  auto-epic. `shortcut_list_templates` lists the saved shortcuts.
- **Missing tools (explicitly flagged)**: see §1 — without them the
  "analysis" can only paraphrase the PR body.
- `nagent-shortcut` already has the `add_story_comment` wire
  (`docs/architecture.md` §2 shortcut note) but **no
  `shortcut_add_comment` agent is registered** — relevant if we later
  want to post the analysis back as a story comment; out of scope here.
- `chat.js` exposes no programmatic handle; `mode.js` exposes
  `__nagentMode` but no way to prefill the composer from another tab.

## 1. Missing tools this plan depends on

From plan `1795894436141` (GitHub project analysis tools), the PR
analysis needs at minimum:

- `github_get_pr_files` — changed files + capped patches
- `github_get_pr_diff` — full diff (capped)
- `github_list_pr_commits` — commit list
- `github_list_pr_reviews` + `github_list_pr_comments` — review state

If those are not built first, the "Analyze" button degrades to a
metadata-only review — acceptable as P0, but the button label must
say so. **Dependency: plan 1795894436141 P1.**

## 2. Chat handle (small enabling change)

Expose a minimal handle in `chat.js`:

```js
globalThis.__nagentChat = {
  prefill(text),   // set #chat-input value, focus, keep user in control
  send(text),      // prefill + submit the message as a user turn
}
```

`send` reuses the exact existing submit path (attachments, history,
streaming) — no parallel send implementation. Mode switch is done by
the caller via the existing `modechange` machinery (`__nagentMode` /
mode buttons).

## 3. "Analyze this PR" button

- In `github-prs.js`, add a per-row **Analyze** button (icon + label,
  keyboard-reachable, announced in a live region).
- Click → switch to chat mode → `__nagentChat.send(...)` with a
  structured prompt, e.g.:
  > "Analyse the PR `owner/repo#123` titled \"…\". Use
  > `github_get_pr`, `github_get_pr_files` (and `github_get_pr_diff`
  > if the file list is truncated), `github_list_pr_commits`,
  > `github_list_pr_reviews` and `github_list_pr_comments`. Produce:
  > 1) summary of intent, 2) risk areas (with file:line), 3) missing
  > tests / docs, 4) suggested review comments, 5) follow-up tasks.
  > Answer in the chat language."
- The analysis runs through the normal tool-approval flow (each
  `github_*` call gets its inline approval card; session override
  allowed), so nothing new security-wise.

## 4. "Create stories from this PR" button

Two complementary paths:

1. **One-click chat flow (primary)**: a button in the PR row (and a
   matching action chip at the end of an analysis reply) →
   `__nagentChat.send(...)`:
   > "From the analysis of `owner/repo#123` above, create one Shortcut
   > story per actionable follow-up (max 5) with
   > `shortcut_create_story`. Use the `story_templates` entry named
   > `pr-followup` as `template` if it exists, else pick the best
   > matching template via `shortcut_list_templates`; set `story_type`
   > per item (bug/feature/chore). Link each story to the PR URL in the
   > description. Report the created story ids + names."
2. **Direct creation (no LLM)**: a pure-API
   `POST /api/integrations/shortcut/stories` mirroring
   `shortcut_create_story`'s resolution rules (template, default team,
   owner, auto-epic) so a simple button can create a single
   "Review PR owner/repo#123" story without a chat round-trip. Same
   confirmation posture as the chat tool (the route requires an
   explicit body; the UI shows a confirm dialog).

Both paths reuse the **saved story shortcuts** (`story_templates` vault
field) as the naming/description convention — that is what makes the
created stories consistent ("story shortcuts attenantes").

## 4.5 Preview & refine loop (one click → preview → refine → publish)

The user requirement: the one-click must **show what will be published
to Shortcut before anything is written**, and allow **refining the
draft via an analysis** (web via `web_fetch`, local files via the
plan-1795894436141 local-fs agent once it lands, GitHub via the
`github_*` tools) before publishing.

Design (chosen over a server-side draft store because the analysis
itself needs the LLM, and the LLM already resolves everything inside
`shortcut_create_story`):

1. **`preview: true` argument on `shortcut_create_story`** (default
   `false`). When set, `invoke()` resolves template / team / owner /
   epic / workflow state exactly as a real call, builds the POST body,
   but **skips the POST and the cache invalidation** and returns
   `{ ok: true, data: { preview: true, payload: <the exact POST body>,
   template, team, owner_id, workflow_state, epic_match, language } }`.
   `requires_confirmation` returns `Allow` for `preview: true` — a
   preview is a pure computation + already-approved cached reads, no
   mutation, so no approval card.
2. **Preview card widget in chat.js**: when a `shortcut_create_story`
   tool result has `data.preview === true`, render a card in the
   assistant bubble (same pattern as the `get_weather` widget): story
   name, type, labels, team, epic, workflow state, and the description
   in markdown — i.e. exactly what would be published — plus two
   buttons:
   - **Publish** → sends a chat turn instructing the LLM to call
     `shortcut_create_story` with the *same args but `preview:
     false`* (the payload JSON is embedded in the message). The real
     call then goes through the normal write approval card — the
     single write path stays approval-gated.
   - **Refine** → prefills the composer with "Refine the pending story
     preview `<name>`: " and focuses it; the user adds instructions
     ("check <url>", "look at local file X", "compare with PR #42"),
     the LLM uses `web_fetch` / local-fs / `github_*` tools, then calls
     `shortcut_create_story` again with `preview: true` to show the
     updated draft. Loop until the user clicks Publish.
3. **One-click from the PR row** ("Create stories" button) sends a
   single chat turn: analyze the PR (metadata today; files/diff once
   plan 1795894436141 P1 lands), draft up to 5 follow-up stories, and
   call `shortcut_create_story` with `preview: true` for each — never
   `preview: false` in that turn. The preview cards appear inline;
   the user refines or publishes from there.

Rejected alternative: a pure-API `POST …/stories/preview` endpoint —
it would duplicate the resolution logic server-side and still could
not do the web/local refine step without the LLM. Kept as a possible
P2 for a no-LLM single "Review PR" story if ever needed.

## 5. Phasing

- **P0** (this iteration): `preview` arg on `shortcut_create_story` +
  unit tests (preview returns the payload and performs no POST;
  confirmation is `Allow` for previews) + PR-row **Analyze** and
  **Create stories** buttons (`github-prs.js`) using `__nagentChat`
  (landed with plan 1795894436142) + preview-card widget with
  Publish/Refine in `chat.js`. Works with today's metadata-only GitHub
  tools; the analysis deepens automatically once plan 1795894436141
  P1 ships the files/diff/reviews tools.
- **P1**: full analysis prompt (files/diff/reviews) + `pr-followup`
  template documentation in `docs/integrations/shortcut.md` +
  refine examples using `web_fetch` / local-fs.
- **P2** (optional): direct `POST /api/integrations/shortcut/stories`
  no-LLM single-story creation.

## 6. Validation

`cargo fmt`, `cargo build --all-targets` zero warnings, `cargo clippy`,
`cargo test`, `cargo audit`. Doc sync: `docs/architecture.md` (new
route + chat handle), `docs/ui_features.md` (PRs tab buttons),
`docs/integrations/github.md` and `docs/integrations/shortcut.md`.
Zero comments rule in JS/HTML/CSS (AGENTS.md §4) applies to the new
button markup handlers.

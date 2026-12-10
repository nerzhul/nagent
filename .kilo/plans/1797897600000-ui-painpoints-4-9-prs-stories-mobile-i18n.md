# UI pain points 4 + 9 — PRs/Stories depth, Tasks/Blueprints mobile, i18n dictionary (N1)

Status: **plan, not started** (written 2026-12-22). Anchors verified
against HEAD `fa4b687`. Source: roadmap `1796658886857` §1.2 **pain
point 4** ("PRs/Stories lack detail views, filters, sort, bulk actions;
Tasks/Blueprints editor desktop-only") and **pain point 9** ("No i18n
layer at all — the English sweep landed; only the dictionary is
missing", = backlog item **N1**). Pain 4 overlaps **X3** (PR detail
drawer + saved filters; Stories filters/sort/group) and the mobile half
of **N8**; this plan scopes exactly those two pain points, N8 as a
whole stays separate.

## 0. Measured today (why this plan exists)

**Pain 4 — PRs tab** (`static/github-prs.js` 767 LOC,
`github-prs-view.js` 154 LOC):
- Filters already exist client-side: account (`#prs-account-filter`),
  repo (`#prs-repo-filter`), state (`#prs-state`), drafts
  (`#prs-include-drafts`), CI/story enrichment checkboxes, and a
  `sortSpec` — but none of it is persisted, and there is **no detail
  view** (row click only sends prompts to chat via `openInChat`).
- The server side already has everything a drawer needs:
  `GET /api/integrations/github/prs?repo=&state=&limit=&enrich=&refresh=`
  (`credentials/github_api.rs:16`, `ListPrsQuery` `:139` — fields
  `repo`, `state`, `limit`, `enrich`, `refresh`, `account`,
  `include_drafts`), single-PR detail
  `GET /api/integrations/github/prs/:owner/:repo/:number`, plus
  `/ci` and `/shortcut` sub-resources (`github_api.rs:30-46`). All
  pure-API, vault-PAT-backed, response-cached.
- No bulk actions (no row selection at all).

**Pain 4 — Stories tab** (`static/shortcut-stories.js` 212 LOC,
`stories-view.js`, `stories-detail-view.js` 53 LOC):
- A detail drawer **exists** (`#stories-detail`, mounted by
  `stories-detail-view.js`, fed by `GET
  /api/integrations/shortcut/stories/:id` — story + comments).
- The list endpoint already supports server-side search:
  `GET /api/integrations/shortcut/stories?query=&limit=&include_done=`
  (`credentials/shortcut_api.rs:522`, `ListStoriesQuery` `:104`) — the
  free-text `query` is always ANDed with `owner:<mention_name>` +
  `!is:archived` (+ `!is:done` unless opted in), so the dashboard can
  never list other people's stories.
- Missing in the UI: search box wiring beyond the raw query, sort,
  group-by (type/state/label), saved filters, bulk actions, prev/next
  navigation inside the filtered list.

**Pain 4 — Tasks / Blueprints mobile:** `tasks-view.js` (603 LOC) is a
desktop table; the blueprint editor has partial breakpoints
(`style.css:6964` 1000px, `:6970` 780px stacks palette/canvas/inspector)
but the SVG canvas is mouse-only (pan/zoom, drag) and the roadmap still
classes both views as desktop-only.

**Pain 9 — i18n:** no `t()`/dictionary exists anywhere (grep over
`static/`); strings are hardcoded English after the sweep.
`lang-preselect.js` already implements `navigator.languages`
preselection into a `<select>` (currently used for the LLM
`reply_language` pref, `preferences.js:21` — a different concern from
UI language). No UI-language setting, no dictionary, no
`data-i18n`-style attributes.

## 1. Phase 1 — PRs tab depth

1. **PR detail drawer**: new `#prs-detail` container in the
   `#view-prs` markup + `prs-detail-view.js` modeled on
   `stories-detail-view.js` (Vue `mountApp`, `window.__nagentPrDetail`
   bridge). Row click opens it and fetches
   `/api/integrations/github/prs/:owner/:repo/:number` (diff stats +
   capped body), `/ci` (lazy, behind the existing enrich toggle), and
   `/shortcut` when Shortcut is configured. Drawer shows title, state,
   author, CI state, linked stories, diff stats, capped body (Markdown
   component already used by the stories drawer).
2. **Saved filters**: persist the current filter set (account, repo,
   state, drafts, enrich) to `localStorage` key `nagent.prs.filters`
   on change, restore on tab open, "Reset" button clears it. Sort spec
   (`sortSpec`) joins the persisted state; sortable columns: updated,
   created, number, CI state.
3. **Bulk actions (read-only)**: row checkboxes + a selection bar with
   "Open in chat" (reuses the existing `openInChat(prompt)` builder),
   "Copy PR links", and "Enrich CI for selected" (fires the per-PR `/ci`
   endpoints). **No remote mutations** — the dashboard stays a pure-API
   read surface (AGENTS.md §9 spirit: no agent dispatch, no write
   tools from the UI).

## 2. Phase 2 — Stories tab depth

1. Wire the existing `?query=` box into structured filters: free text,
   story type, workflow state, labels — composed into the Shortcut
   query string client-side (the server still force-adds
   `owner:`/`!is:archived`, `shortcut_api.rs:536-556`).
2. Sort (updated/created/estimate desc) and group-by (type / state /
   label) **client-side over the fetched page** (the endpoint returns
   one page; no new server route needed in v1).
3. Saved filters: `localStorage` key `nagent.stories.filters` +
   reset, same pattern as PRs.
4. Bulk (read-only): multi-select → "Open in chat" / "Copy story
   links".
5. Prev/next buttons in the existing `#stories-detail` drawer
   navigating within the currently filtered list.

## 3. Phase 3 — Tasks & Blueprints usable on mobile

1. **Tasks** (`tasks-view.js`): under 640px (existing breakpoint
   `style.css:806`) render the runs/tasks tables as stacked cards;
   touch-sized row actions (the `@media (hover: none)` block at
   `style.css:976` already exists — extend it).
2. **Blueprint editor**: touch pan/zoom on the SVG canvas (pointer
   events, not mouse-only), larger palette/inspector touch targets,
   palette as a wrap-around row under 780px (the stacking CSS exists,
   the gestures do not).
3. Both changes are CSS + pointer-event wiring only; no layout change
   on desktop (≥1000px untouched).

## 4. Phase 4 — i18n dictionary (N1 / pain 9)

1. New module `static/i18n.js`: `t(key, vars?)` with `{var}`
   interpolation, a dictionary registry, and `setLang(lang)` /
   `getLang()`. Language resolution order: `localStorage`
   `nagent.ui.lang` → `lang-preselect.js`-style `navigator.languages`
   match → `"en"`. Dictionaries live at `static/i18n/<lang>.json`
   (served by the existing static handler, cache-busted with
   `?v=` + `version.txt`); `en.json` is fetched at boot and is the
   fallback for every missing key in any other language — **one
   source of truth per language, no inline duplicate**.
2. Attribute walker `applyI18n(root)` handling `data-i18n` (text),
   `data-i18n-aria`, `data-i18n-title`, `data-i18n-placeholder`;
   invoked on `app-shell-mounted` and after each Vue mount, and
   re-run on `nagent:i18n-changed`. Vue templates call `t()` directly
   (expose `t` from the `mountApp` helper in `vue-support.js`).
3. Language selector in Settings → Privacy next to the existing
   reply-language select (which stays LLM-only). v1 stores UI language
   in `localStorage` only (per-browser); a server-side preference is
   a follow-up (needs a `preferences` column — `nagent-db/src/preferences.rs`).
4. v1 string coverage: app shell (`index.html` static labels — mode
   buttons, sidebar, auth portal), welcome view, settings nav and
   section headers, view headers + primary buttons of PRs / Stories /
   Tasks / Sandboxes / Blueprints, common toasts and confirm dialogs.
   The remaining per-view dynamic strings migrate incrementally; every
   new UI string from now on goes through `t()` / `data-i18n`.
5. First translated dictionary: `static/i18n/fr.json` (en is the
   fallback/default). Keys are stable English ids (`"mode.discussion"`),
   never English sentences.

## 5. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | PRs: detail drawer + persisted filters/sort + read-only bulk selection | M | none (endpoints exist) |
| 2 | Stories: structured filters + sort/group + saved filters + bulk + drawer prev/next | S–M | none (endpoint exists) |
| 3 | Tasks cards + blueprint-editor touch gestures under 640/780px | M | none |
| 4 | `i18n.js` + `en.json`/`fr.json` + selector + chrome coverage + key-coverage e2e | M | none |

## 6. Invariants (never regress)

- Zero comments in HTML/CSS/JS (AGENTS.md §4 + user-level discipline);
  English-only *code and commit content* (§1) — translated strings live
  only in `static/i18n/*.json`.
- `[hidden]` specificity trap: every new element toggled via `hidden`
  with an author `display` rule gets its own `#id[hidden]` entry in
  `style.css` (AGENTS.md §8 item 3) — `#prs-detail[hidden]` included.
- Vue mount-point trap (AGENTS.md §8 item 2): `#app-sidebar`,
  `#chat-form`, `#view-tasks` children are recreated on mount — markup
  added there must exist in the component template too and be wired
  after mount (expando `__nagentWired`, not data-*).
- No HTTP route dispatches to an agent by name (AGENTS.md §9); the PRs /
  Stories dashboards stay pure-API read surfaces — bulk actions never
  mutate remote state.
- Per-user scoping untouched: the PRs/Stories endpoints already resolve
  the caller's vault PAT / Shortcut token server-side
  (`credentials/github_api.rs`, `credentials/shortcut_api.rs`); the
  Shortcut `owner:` scoping must remain server-side.
- No credential or untrusted upstream content rendered without the
  existing escaping / `safeHttpsUrl` helpers (AGENTS.md §6).
- e2e suites stay green; add one e2e that parses `index.html` for
  `data-i18n*` keys and asserts each exists in `static/i18n/en.json`.
- `docs/ui_features.md` synced in the same commit (new i18n section +
  updated §1.1/§4.x for the PRs/Stories/Tasks changes) per AGENTS.md §5.

## 7. Open questions

1. First translation beyond `en`: `fr` only, or `fr` + one more?
   (Recommend: `fr` in v1, the dictionary format makes adding languages
   a data-only change.)
2. UI language per-browser (localStorage, v1) vs server-side
   preference? (Recommend: localStorage in v1; server-side once
   `preferences` grows a `ui_language` column.)
3. Bulk actions stay read-only forever, or should any write surface
   (e.g. label a story) ever be added? (Recommend: read-only; writes go
   through the chat tool loop with the permission ladder.)
4. Does phase 3 (Tasks/Blueprints mobile) fold into the wider N8
   mobile pass later? (Recommend: ship the scoped version here; N8
   then covers the remaining views.)

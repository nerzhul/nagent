# Implementation plan — Settings breadcrumbs / deep-links

Step-by-step implementation guide, written for an implementing LLM.
Follow the existing code patterns exactly, read every file referenced
below BEFORE editing it, and do not invent new patterns. JS files:
ZERO comments (AGENTS.md §4). All content in English (AGENTS.md §1).
Backlog item: consolidated plan §3.1 / §5 row 4.

## Goal

Make the URL hash the single source of truth for navigation state:
mode, settings section, AND settings sub-tab (e.g.
`#/settings/memory/projects`). Reloading the page — or opening a
shared link — must land on exactly that state. localStorage remains
only a fallback for when the hash is empty.

## Current state (verified 2026-12-20 — re-verify before editing)

- `crates/nagent-server/src/static/router.js`:
  - `parseHash()` returns `{ mode: parts[0], section: parts[1] }` —
    it IGNORES `parts[2]` (no sub-tab support today).
  - `routeFor(mode, section)` builds `#/<mode>/<section>` for
    `settings` and `discussion` only.
  - `pending` holds the parsed hash; `hashchange` →
    `applyFromHash(true)`; on `app-shell-mounted` the hash is
    re-parsed into `pending` and dispatched.
- `crates/nagent-server/src/static/mode.js`:
  - `STORAGE_KEY = "nagent.mode"`,
    `SECTION_STORAGE_KEY = "nagent.settings.section"`,
    `SECTION_DEFAULT = "privacy"`.
  - `boot()` applies `readStoredMode()` + `readStoredSection()`
    (localStorage). It runs at module evaluation AND on
    `app-shell-mounted` (`window.addEventListener("app-shell-mounted", boot)`).
  - `onRoute((p, dispatch) => { if (p.mode || dispatch) show(p.mode, p.section, ...) else syncHashFromDom(); })`.
  - `show()` writes the stored mode/section; `syncHashFromDom()`
    writes `#/<mode>/<section>` from the DOM (early-returns when
    `getPendingRoute().mode` is set).
  - BUG: `mode.js` imports `router.js`, so the router's
    `app-shell-mounted` listener is registered FIRST. On shell mount
    the hash route is dispatched, then `boot()` runs and OVERWRITES
    it with the localStorage values. The URL loses; a shared
    `#/settings/audit` link lands on the stored section instead.
- Sub-tabs live only in component state, never in the URL:
  - `static/settings-memory.js`: `state.tab` + `setTab(tab)`
    (personal | projects).
  - `static/settings-audit.js`: `activeTab` Vue ref (overview |
    authEvents | webhookEvents | runs | approvals).
- `static/settings-nav-view.js` dispatches
  `nagent:settings-section-request`; `mode.js` listens and calls
  `showSettingsSection(section)`.

## Invariants (never regress)

- ZERO comments in JS files (AGENTS.md §4).
- Non-settings modes must behave exactly as today (discussion
  session deep-links `#/discussion/<session-id>` keep working).
- Empty hash must still fall back to localStorage, then to
  `SECTION_DEFAULT` / `DEFAULT_MODE` — no behavior change for
  first-time visitors.
- `history.replaceState` pattern (no history spam) stays as-is;
  back/forward must work via the existing `hashchange` listener.

## Step 1 — Read first (no edits)

Read end to end: `static/router.js`, `static/mode.js`,
`static/settings-memory.js` (state + setTab + wireMemoryBrowser),
`static/settings-audit.js` (activeTab + selectTab), and
`static/settings-nav-view.js`. Then find every other settings
component with internal tabs:
`grep -rn "activeTab\|state.tab\|setTab" crates/nagent-server/src/static/*.js | grep -v vendor`.
List them in your commit message.

Acceptance: you can explain the current boot order (router listener
registered before mode.js boot) and where each piece of navigation
state lives today.

## Step 2 — router.js: third hash segment

Files: `crates/nagent-server/src/static/router.js`.

Changes:
- `parseHash()` also returns `subtab: parts[2] || ""`.
- `routeFor(mode, section, subtab)` appends `/<subtab>` for
  `settings` mode only (keep `discussion` at two segments).
- `go(mode, section, subtab)` passes the subtab through; keep the
  existing `location.hash === url` short-circuit behavior.
- Keep every existing export signature backward compatible where
  possible (callers that pass two args get `subtab = ""`).

Acceptance: `deno check` on the file; a unit-style manual check in
the browser console: `parseHash` on `#/settings/memory/projects`
returns `{mode:"settings", section:"memory", subtab:"projects"}`.

## Step 3 — mode.js: hash wins at boot

Files: `crates/nagent-server/src/static/mode.js`.

Changes:
- In `boot()` and `rebind()`: if `getPendingRoute().mode` is
  non-empty, apply THE HASH route (mode + section + subtab) and do
  NOT overwrite it with `readStoredMode()` / `readStoredSection()`.
  Only when the hash has no mode do the localStorage values apply
  (current behavior preserved for first visits).
- `show(mode, section, subtab)`: accept the subtab, persist it
  (extend the stored-section value or add a
  `nagent.settings.subtab` key — pick one, stay consistent), and
  include it in `syncHashFromDom()` output for settings mode.
- `syncHashFromDom()`: read the active sub-tab from the DOM where
  possible (e.g. the selected settings sub-tab button) so the hash
  stays correct after in-page navigation.
- Do NOT remove the localStorage keys — they are the fallback and
  preserve today's first-visit behavior.

Acceptance: with localStorage set to `privacy`, opening
`#/settings/audit` directly lands on Audit (not Privacy); reloading
while on `#/settings/memory` stays on Memory; clearing the hash and
reloading falls back to the stored section.

## Step 4 — settings-memory.js: sub-tab in the hash

Files: `crates/nagent-server/src/static/settings-memory.js`.

Changes:
- On wiring (`wireMemoryBrowser`), initialize `state.tab` from the
  hash subtab when present (`router` import or `location.hash`
  parse — reuse the router, do not hand-parse twice), then call
  `setTab(state.tab)` so the panels/aria match.
- In `setTab(tab)`: after applying the tab, update the hash via the
  router (`router.go("settings", "memory", tab)` or
  `router.replace(routeFor(...))` — match how mode.js writes hashes;
  prefer replace to avoid history spam).
- Keep the `projectsListLoaded` first-open load behavior added
  recently: opening `#/settings/memory/projects` directly must
  trigger the projects list load exactly once.

Acceptance: opening `#/settings/memory/projects` directly shows the
Projects tab with its list loaded; clicking Personnel then Projects
updates the hash each time; reload preserves the tab.

## Step 5 — settings-audit.js and other tabbed settings components

Files: `crates/nagent-server/src/static/settings-audit.js`, plus
every component found in Step 1's grep.

Changes (same pattern as Step 4):
- Initialize `activeTab` from the hash subtab on mount.
- On `selectTab`, write the subtab into the hash (replace, not push).
- Apply the identical pattern to each tabbed settings component
  found in Step 1; if a component has no stable sub-tab id, give it
  one (snake_case) and use it in the hash.

Acceptance: `#/settings/audit/runs` opens Audit on the Runs tab;
reload keeps it; every tabbed settings component from the Step 1
list behaves the same.

## Step 6 — Tests and docs

- `deno check` on every modified JS file.
- `cargo test -p nagent-server --test static_assets` (served-asset
  contract) and the full `cargo test -p nagent-server` suite.
- Manual browser checklist (record results in the commit body):
  1. Reload on each settings section → same section.
  2. Reload on `#/settings/memory/projects` → Projects tab, list
     loaded.
  3. Open a shared `#/settings/audit/runs` link in a fresh profile
     (empty localStorage) → Audit/Runs, not the default section.
  4. Back/forward buttons navigate sections and sub-tabs.
  5. Logout → login: the hash route still wins.
  6. Discussion session links `#/discussion/<id>` unchanged.
- Docs sync (AGENTS.md §5): update `docs/architecture.md` if it
  describes the routing; remove the breadcrumbs row from the
  consolidated plan backlog (§5) and the §3.1 bullet per the
  backlog-only convention; mention doc updates in the commit body.

## Out of scope

- Moving localStorage persistence away entirely (it stays the
  fallback).
- Deep-links for non-settings modes beyond what exists today.
- A full client-side router rewrite — extend the existing
  router.js/mode.js, do not replace them.

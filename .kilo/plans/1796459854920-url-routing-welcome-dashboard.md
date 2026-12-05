# Plan — Shareable URL routes + welcome dashboard widgets

Status: **phases 1–4 implemented and green** (uncommitted, working tree).
Phase 5 (pretty URLs) intentionally not done.

Implemented:

- Phase 1 — `static/router.js` (hash router: `hashchange` →
  `__nagentMode.show`, deep-link `pending` applied on
  `app-shell-mounted`, invalid hashes rewritten) + `mode.js` hash mirror
  via `history.replaceState` (`syncHashFromDom`), `show()` /
  `resyncHash` exports, `dashboardflags` event, clicks navigate through
  `location.hash` so `modechange` fires exactly once. Hash routes:
  `#/welcome`, `#/transcript`, …, `#/settings/<section>`, `#/stories`,
  `#/prs`. Verified with a Deno DOM-stub harness (26 checks: boot
  default, click nav, deep links, disabled-tab fallback, reload
  semantics hash-wins/storage-fallback).
- Phase 2 — `welcome` mode (`DEFAULT_MODE = "welcome"`, stored mode
  still wins), `#view-welcome` + `#mode-welcome-btn` in the shell
  template, `welcome-view.js` Vue mount on `#welcome-widgets`,
  `welcome.js` data layer, `.welcome-*` CSS cards.
- Phase 3 — PR card reads `data.total` from
  `GET /api/integrations/github/prs?state=open&limit=1` (envelope
  `{ data: { total, count, prs } }`; `total` is computed before the
  limit truncation in `nagent-github` client.rs, both single- and
  multi-account paths) and links to `#/prs`; stories card reads
  `data.total ?? data.count` from
  `GET /api/integrations/shortcut/stories?limit=1` and links to
  `#/stories`. Both gated on `prsEnabled()` / `storiesEnabled()` with a
  "Connect in Settings" disabled state → `#/settings/integrations`.
  Fixed after review: PR count initially read `body.total` (undefined)
  and always showed 0 — now unwraps `body.data`.
- Phase 4 — 5 new substring guards in `tests/static_assets.rs`
  (router wiring, index.html markers + script order, mode.js default /
  hash sync / dashboardflags, welcome.js endpoints + `data` unwrap,
  welcome CSS incl. 720px collapse), `#view-welcome[hidden]` added to
  the high-specificity hide rule (the "new panel visible on every
  panel" pitfall — `main { display: block }` beats UA `[hidden]`) and to
  `css_hides_inactive_view_with_higher_specificity`; `docs/ui_features.md`
  §1.1 checklist for adding a view, new §1.7 (routes + welcome), §7.2
  hash row.

Gates: `cargo fmt`, `cargo build --workspace --all-targets` zero
warnings, `cargo clippy --workspace --all-targets -- -D warnings` clean,
`cargo test -p nagent-server` all 30 test binaries ok (incl. 49/49
static_assets), `cargo audit` no vulnerabilities, `deno lint` clean on
the new files. `cargo test --workspace` has one PRE-EXISTING failure
unrelated to this plan: `nagent-agents` loopback
`repo_account_resolution_tries_accounts_and_caches` fails with
left=4/right=3 whenever `github-agent` feature is unified in (e.g.
`cargo test -p nagent-agents -p nagent-server`, because nagent-server's
default features pull `nagent-agents/all-agents`); reproduces on
pristine HEAD with `--features github-agent` alone. Not touched here
(AGENTS.md §3 arbitration: needs a user decision).


Related: `.kilo/plans/1796392906641-vue3-ui-adoption.md` (the in-DOM Vue 3
mount pattern this plan reuses), `crates/nagent-server/tests/static_assets.rs`
(the substring-guard smoke-test convention this plan extends).

User requests covered:

1. The UI has no navigation paths — links are not shareable. Today the active
   view lives only in `localStorage["nagent.mode"]` and a DOM `hidden` flip.
2. A welcome panel displaying modern widgets; by default a PR-count widget
   linking to the PRs view, and the same for stories.

## Why hash routing, not the History API

`http::build_router` (`crates/nagent-server/src/http/mod.rs:100-101`) serves
the SPA shell only at `/` and `/index.html`; there is no catch-all fallback,
so a History-API route like `/prs` would 404 on refresh or on a pasted link.
Hash routes (`#/prs`) need **zero server changes**, work unchanged with the
rust-embed static serving, need no CSP change, and survive copy-paste. A
pretty-URL phase with a server fallback is kept as an optional last phase.

## Current state (evidence)

- `static/mode.js` owns navigation: `PAIRS` maps 7 modes
  (`transcript`, `discussion`, `tasks`, `blueprints`, `settings`, `stories`,
  `prs`) to button/view ids; `applyMode()` flips `hidden` / `aria-selected`,
  persists to `localStorage["nagent.mode"]`, dispatches `modechange` on
  `document`. No `location.hash` / `pushState` anywhere in `static/*.js`
  (the only `replaceState` calls are query-string cleanups in
  `integrations.js:237` and `settings-mcp.js:40`).
- Settings sub-nav: `applySettingsSection()` + `localStorage["nagent.settings.section"]`;
  section ids are the array in `settings-nav-view.js` (`privacy`, `llm`,
  `integrations`, `mcp`).
- Lazy loaders key off `modechange`: `chat.js:6715`, `github-prs.js:1134`,
  `shortcut-stories.js:390`. The router must keep dispatching it exactly once
  per navigation so those paths are untouched.
- PR count source: `GET /api/integrations/github/prs?state=open&limit=1`
  returns `{ repos, filter, state, total, count, prs, repo_errors }` where
  `total` is computed **before** `prs.truncate(limit)`
  (`crates/nagent-github/src/client.rs:2402-2403`), so `limit=1` yields the
  true open-PR count for one cheap, cached call.
- Stories count source: `GET /api/integrations/shortcut/stories?limit=1`
  returns `{ data: { query, total, count, stories } }` —
  `nagent-shortcut/src/client.rs` (`list_stories`) passes through the
  Shortcut search API `total`; fall back to `count` when `total` is absent.
- The Stories / PRs tabs are gated on each integration's `show_dashboard`
  flag via `__nagentMode.setStoriesEnabled` / `setPrsEnabled`
  (`mode.js`). The welcome widgets must respect the same gating and offer a
  "connect in Settings" empty state pointing at `#/settings/integrations`.
- Dashboard list endpoints are pure-API (never the LLM) and sit behind the
  protected subtree, so the widgets must degrade gracefully on 401/403
  (sign-in state) exactly like the dashboard views do.

## Phase 1 — hash router (point 1)

New classic module `static/router.js` (deferred, loaded next to `mode.js`),
integrated with `mode.js` rather than replacing it:

1. **Route table** in `router.js`: `#/transcript`, `#/discussion`,
   `#/tasks`, `#/blueprints`, `#/welcome`, `#/stories`, `#/prs`,
   `#/settings` and `#/settings/<section>` (section ids validated against
   the same list `settings-nav-view.js` uses). Unknown hashes redirect
   (replace) to the default route.
2. **Boot order**: on DOMContentLoaded read `location.hash` first; if empty
   or invalid, fall back to `localStorage["nagent.mode"]` /
   `nagent.settings.section`, then to defaults; write the resolved route back
   with `history.replaceState` so the URL always reflects the visible view.
3. **Sync both ways, one dispatch**: `hashchange` → parse → validate →
   `applyMode(mode)` + `applySettingsSection(section)` (dispatching
   `modechange` / `settingssectionchange` exactly once). Mode-button and
   settings-rail clicks no longer call `applyMode` directly — they only set
   `location.hash`, and the `hashchange` handler does the rest. The
   `setStoriesEnabled` / `setPrsEnabled` fallback (hidden tab ⇒ default
   mode) must also rewrite the hash so a stale `#/prs` cannot strand the
   user on an empty view.
4. **localStorage stays** as the no-hash fallback; the two stores are
   written together on every navigation so reload-without-hash behaves as
   before.
5. Sidebar buttons stay `<button role="tab">` (a11y + existing tests keep
   their ids); they gain `data-href="#/…"` and the click handler navigates.
   Widgets and any in-app link use plain `<a href="#/…">` so the browser
   gives us copy-link / open-in-new-tab for free.
6. Keep the `__nagentMode` handle API intact (`current`,
   `showSettingsSection`, `rebind`, …) and add `navigate(mode, { replace })`
   + `route()` so other modules (welcome widgets, chat session list) can
   build links without touching the DOM.

No server change in this phase. No CSP change (hash navigation is not a
script-src concern).

## Phase 2 — welcome view shell (point 2, scaffolding)

1. `index.html`: add `<main id="view-welcome" class="view" hidden>` with a
   header ("Welcome") and a widget grid container `#welcome-widgets`; add a
   `mode-welcome-btn` tab as the **first** entry of `#mode-toggle`
   (`data-mode="welcome"`, `aria-controls="view-welcome"`); register the
   pair in `mode.js` `PAIRS` and `VALID_MODES`.
2. `mode.js`: `DEFAULT_MODE = "welcome"`. Users with a stored
   `nagent.mode` still land on their last view (stored mode wins over the
   new default), so this is backwards compatible; only fresh profiles /
   cleared storage land on the welcome panel. Route `#/welcome`.
3. New `static/welcome-view.js` Vue 3 mount on `#welcome-widgets` following
   the vue3-adoption pattern: in-DOM template, `mountApp` from
   `vue-support.js`, state pushed through a `window.__nagentWelcome` hook,
   re-mount on `app-shell-mounted` (same shape as `stories-view.js`).
4. New classic `static/welcome.js` (deferred) owning the data layer: fetches
   counts, pushes them into the Vue island via `window.__nagentWelcome`,
   refreshes on `modechange` → welcome and on `integrationsupdated`.
   It carries its own `apiFetch` copy (20 s timeout + caller AbortSignal),
   matching the existing convention in `github-prs.js` / `shortcut-stories.js`
   — dedup into a shared helper is explicitly deferred to a later cleanup.
5. CSS: new BEM blocks in `style.css` — `.welcome-grid`, `.welcome-card`,
   `.welcome-card__count`, `.welcome-card__label`, `.welcome-card__icon`,
   skeleton `.welcome-card--loading`, error/empty states, hover lift, and a
   `@media (max-width: 640px)` single-column collapse. Zero comments in CSS
   (AGENTS.md §4).

## Phase 3 — welcome widgets (point 2, data + links)

Default widget set, each a card with big count + label + icon + whole-card
link:

| Widget   | Data source                                             | Link                  | Gating |
|----------|---------------------------------------------------------|-----------------------|--------|
| PRs      | `GET /api/integrations/github/prs?state=open&limit=1` → `total` | `<a href="#/prs">`    | `__nagentMode.prsEnabled()`; else "Connect GitHub" → `#/settings/integrations` |
| Stories  | `GET /api/integrations/shortcut/stories?limit=1` → `data.total ?? data.count` | `<a href="#/stories">` | `__nagentMode.storiesEnabled()`; else "Connect Shortcut" → `#/settings/integrations` |

1. Each widget has 4 states rendered by the Vue island: loading (skeleton),
   count, zero ("Nothing open"), error / not-configured (401/403 or
   `configured: false` on `/api/integrations/{github,shortcut}` →
   settings link).
2. Requests are cancelled when leaving the view (caller AbortSignal into
   `apiFetch`) and re-issued on re-entry, mirroring `github-prs.js`.
3. Stretch (only if cheap, same phase): agents-count widget
   (`GET /v1/agents`) linking to `#/discussion`, and recent chat sessions
   (from `localStorage["nagent.chat.sessions"]`) linking to `#/discussion`.
   PR + stories are the required pair; do not gold-plate.
4. Widgets must never call the LLM — pure-API endpoints only, same rule as
   the dashboard tabs.

## Phase 4 — tests + docs

Tests (extend `crates/nagent-server/tests/static_assets.rs`, same substring-guard
style as the existing guards):

- `router.js` served at `/static/router.js` with a JS MIME, and contains the
  `hashchange` listener plus the `#/settings/` route prefix.
- `index.html` carries `id="view-welcome"`, `id="mode-welcome-btn"`,
  `data-mode="welcome"`, and the `<script>` tags for `router.js`,
  `welcome.js`, `welcome-view.js`.
- `mode.js` still dispatches `modechange` and now syncs `location.hash`;
  `DEFAULT_MODE` is `welcome`.
- `welcome.js` contains both count endpoints with `limit=1`
  (`/api/integrations/github/prs` and `/api/integrations/shortcut/stories`).
- `style.css` carries `.welcome-grid` / `.welcome-card` and the mobile
  media-query collapse.
- If the optional server fallback (phase 5) is implemented: `GET /prs`
  returns 200 + the shell HTML, while `/api/...` unknown paths still 404 and
  the protected subtree still rejects unauthenticated requests.

Docs (AGENTS.md §5 — same commit as the change):

- `docs/ui_features.md`: new section documenting the URL scheme
  (`#/…` route table incl. `#/settings/<section>`), the boot order
  (hash → localStorage → default), the welcome view + widget table
  (data sources, gating, states); update §1.1 modes list and §7.2
  persistence summary (hash + `nagent.mode` dual write).
- `docs/architecture.md` §1.1 only if phase 5 adds the server fallback.
- README only if it documents UI navigation (check first; likely not).

## Phase 5 — optional, only if explicitly requested

- Pretty URLs via History API: add a fallback in `http::build_router` that
  serves `index_handler` for unknown non-`/api`, non-`/static`, non-`/ws`
  GET paths; `router.js` switches from hash to `pushState` with a
  `popstate` listener; new tests as above. Note: this touches the security
  surface (path must never shadow an API route or leak the shell to
  unauthenticated users when auth is on — decide and document the auth
  behaviour of the fallback before implementing).
- Deep link to a chat session: `#/discussion/<sessionId>`.

## Gates (AGENTS.md §2/§3)

- `cargo fmt`, `cargo build --workspace --all-targets` (and `--all-features`
  when relevant) with **zero warnings**, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace --all-features`, `cargo audit`.
- `deno lint` on the touched JS if deno is available (gate used by the
  vue3-adoption plan).
- Manual browser check: cold load with empty hash lands on `#/welcome`;
  pasting `#/prs` in a new tab opens the PRs view directly (when the tab is
  enabled); `#/settings/integrations` opens Settings on the integrations
  section; widgets show counts and their links navigate; mode switches still
  lazy-load chat history / PR list / stories exactly once per switch.
- No commit without an explicit user instruction (AGENTS.md §7); English
  only in all committed content (AGENTS.md §1).

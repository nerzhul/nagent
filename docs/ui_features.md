# nagent UI features

This document inventories the user-visible features of the nagent web UI.
It is meant as a single reference for engineers and reviewers to know what
the frontend currently offers, where each feature lives in the code, and
how features relate to one another. It is descriptive, not a tutorial.

The UI is served as static assets from `crates/nagent-server/src/static/` and
loaded by a single `index.html` page. There is no build step, no bundler,
and no npm install at runtime: every JS module, CSS file, and third-party
library is shipped as a plain file and served by the Rust static handler
(`crates/nagent-server/src/http/static_assets.rs`). The page bootstraps two
top-level modes — **Transcript** and **Discussion** — only one of which is
visible at a time. When the operator enables `auth.enabled = true` on the
server, the UI is also gated by a **global portal** so anonymous
visitors never see the chat/voice controls at all — see §8.

## 1. Top-level structure

### 1.1 Modes (Welcome / Transcript / Discussion / Scheduled / Stories / PRs / Tasks / Reminders / Blueprints / Sandboxes / Settings)

- A `role="tablist"` toggle in the sidebar switches between the views
  (`#mode-welcome-btn`, `#mode-transcript-btn`, `#mode-discussion-btn`, …).
- The active mode is persisted in `localStorage` under `nagent.mode`
  (`crates/nagent-server/src/static/mode.js`) and mirrored into
  `location.hash` (`#/mode`, `#/settings/<section>` — see §1.7), so every
  view has a shareable URL; the toggle is rehydrated before listeners are
  wired so the first paint already reflects the saved mode.
- A `modechange` `CustomEvent` is dispatched on `document` whenever the
  mode flips; `chat.js` listens for it to lazily hydrate the model list
  and history on first entry to Discussion.
- A read-only handle `mode.current()` (the `mode` export of
  `static/mode.js`) is available for tests and debugging.
- A fourth mode, **Stories** (`#mode-stories-btn` / `#view-stories`), is
  conditional: it only exists when the Shortcut integration's "Show my
  stories dashboard" checkbox is ticked
  (`crates/nagent-server/src/static/shortcut-stories.js` reads
  `GET /api/integrations/shortcut` and calls
  `mode.setStoriesEnabled`). A persisted `stories` mode with
  the tab hidden falls back to the default mode (Welcome) instead of
  showing an empty view. The tab's content comes from the pure-API endpoints
  `/api/integrations/shortcut/stories…` — never through the LLM.
  Clicking a story opens its detail in a modal overlay (× / backdrop /
  Esc to close); each list row carries a quiet icon-only "↗" link
  (tooltip "Open in Shortcut" on hover/focus) and the overlay header
  a text link — both point at the story's `app_url` (validated
  https-only before it becomes an `href`, always `target="_blank"`
  with `rel="noopener noreferrer"`). The list is scoped server-side
  to the caller (`owner:<mention_name>` ANDed with the free-text
  filter) and hides done stories unless the "Include done" checkbox
  is ticked. The header carries structured filters (type / label,
  composed into the Shortcut query server-side), client-side sort and
  grouping, and a persisted filter set (`nagent.stories.filters` +
  Reset); rows are multi-selectable for read-only bulk actions
  ("Open in chat", "Copy story links"), and the detail overlay has
  prev/next navigation within the currently filtered list.
- The **PRs** tab (`#view-prs`) lists the caller's pull requests from
  `/api/integrations/github/prs…` with account / repo / state /
  drafts filters (persisted in `nagent.prs.filters` together with the
  sort spec, plus a Reset button), a row-click detail drawer
  (`#prs-detail`, fed by `GET …/prs/:owner/:repo/:number` plus the
  `/ci` and `/shortcut` sub-resources when the matching enrich toggle
  is on), and read-only bulk selection (checkbox column + selection
  bar: "Open in chat", "Copy PR links", "Enrich CI for selected").
  All of it is pure-API read surface — no remote mutations from the
  dashboard.
- **Adding a new view/mode — checklist** (missing any step is the
  classic "the new panel shows on top of every other panel" bug):
  1. `<main id="view-x" class="view" hidden>` inside
     `<template id="app-shell-template">` + a `#mode-x-btn` tab in
     `#mode-toggle`;
  2. the `x` entry in `VALID_MODES` + `PAIRS` in `mode.js` (plus its
     `#/x` hash route via `router.js`);
  3. **`#view-x[hidden]` added to the high-specificity hide rule in
     `style.css`** — the global `main { display: block }` rule beats
     the user-agent `[hidden] { display: none }`, so without the ID
     selector the hidden view stays visible on every panel;
  4. `<main id="view-x"` added to the inside-template assertion list
     in `tests/static_assets.rs` (`index_html_wraps_app_shell_in_template`)
     and a `[hidden]` guard in `css_hides_inactive_view_with_higher_specificity`.

### 1.2 Header and version display

- The sidebar foot (`crates/nagent-server/src/static/index.html`) shows
  two version pills next to the theme and collapse buttons:
  - `backend <span id="backend-version">` populated from `GET /api/version`.
  - `frontend <span id="frontend-version-self">` populated from
    `/static/version.txt`.
- An **update banner** (`#update-banner`) becomes visible when the server's
  frontend version no longer matches the version served to the current
  tab (`app.js` `maybeShowUpdateBanner`). It offers a Reload button and
  a Dismiss button; a `VERSION_POLL_MS = 5 * 60 * 1000` (5 minutes)
  interval re-checks the server version.

### 1.3 Voice oscilloscope (shared widget, per-mode placement)

The voice oscilloscope — a waveform canvas + a speech-probability
level bar — is a **reusable widget, not a single shared DOM node**.
Its drawing, frame buffering, and level-meter logic live in
`createScope` in `crates/nagent-server/src/static/audio.js`, and both
modes drive it through their own `AudioCapture` instance. What
changes between modes is *where the widget is mounted in the DOM*:

- **Transcript mode**: the oscillo is mounted at the top of the
  Transcript view, above the controls. It appears as soon as the
  user clicks Record and disappears when recording stops. The CSS
  owns the opacity / height transition.
- **Discussion mode**: the oscillo is mounted **inline inside the
  conversation**, rendered as a voice bubble inside `#chat-messages`
  (see §4.10). It follows the same visual lifecycle (appear on
  Record, disappear on stop) but lives among the chat messages
  rather than at the top of the page.

The shared-code contract means a future mode (or a re-skin) can
mount a third instance of the widget without touching `createScope`
or `AudioCapture` — only the DOM anchor changes.

### 1.4 Tasks tab (named pointers to blueprints)

- A mode, **Tasks** (`#mode-tasks-btn` / `#view-tasks`), is always
  visible (no integration checkbox gates it) and sits before Settings
  in `#mode-toggle`. Backed by `static/tasks-view.js` and the per-user
  `GET/POST /api/tasks`, `PUT/DELETE /api/tasks/:name`,
  `GET /api/tasks/:name/blueprint`, `POST /api/tasks/:name/run` (SSE).
  A task is a slug `name` pointing at one blueprint plus a stored
  `params` JSON object (`{node_id: {field: value}}`, the baseline migration)
  holding one entry per `input.*` node of the blueprint — these are
  the recurring input values reused on every run.
- Layout: the task list (`#tasks-list`) takes the full content width;
  the edition form (`#tasks-sandbox`) opens as a fixed right-side
  drawer (same overlay + drawer pattern as the integrations panel,
  `#tasks-backdrop` behind it) hidden until "New task" / "Edit" opens
  it; backdrop click or Esc closes it.
- On screens ≤640px the task cards stack vertically with full-width,
  touch-sized (≥36px) action rows (`@media (max-width: 640px)` plus
  `@media (hover: none)` in `style.css`); the blueprint editor stacks
  palette / canvas / inspector under 780px with wrap-around palette
  items, larger touch targets, bigger node pins, and pinch-to-zoom
  on the SVG canvas (two-pointer tracking in `blueprint-editor.js`;
  pan/drag/edge gestures were already pointer-event based).
- **List pane** (`#tasks-list`): one card per task showing a `/name`
  chip and the referenced blueprint, with Run (primary) / Edit
  blueprint / Edit / Delete actions. Run executes
  `POST /api/tasks/:name/run` immediately with the task's stored
  params and streams the run into the run drawer. A task whose
  blueprint is gone, or whose blueprint gained `input.*` nodes the
  task has no stored value for (`missing_inputs` in the list payload),
  is rendered red (`tasks-item--invalid`) with the missing input
  labels until it is re-saved. The empty state is a dashed card
  with its own "+ New task" call to action and points at the Blueprints
  tab, where graphs are built.
- **Runs pane** (`#tasks-runs`, the only place runs are managed): the
  25 newest runs across all blueprints, newest first. Each row expands
  with **View** (status, timing, per-node outputs) and can be removed
  with **Delete** (`DELETE /api/blueprints/:name/runs/:run_id`, behind
  `window.nagentConfirm`; the run's persisted events and artifacts go
  with it). The blueprint editor no longer carries run history — it
  only launches runs. While a task runs, the active-run panel mirrors
  the SSE stream live: per-node steps, a `done/total` node counter and
  the final output, with "Open in blueprint editor" to jump to the
  graph.
- **Reminders & timers** moved out of this view: they live in their own
  top-level **Reminders** view (§1.4c), reached from the Tasks submenu
  in the left sidebar. The chat header's activity drawer was removed at
  the same time, so that view is the single surface for the activity
  data.
- **Edit drawer** (`#tasks-sandbox`): creation/edition form — a name
  (the `/name` slug, with a `/` prefix adornment), a blueprint
  picker fed by `GET /api/blueprints`, and one field group per
  `input.*` node of the selected blueprint (`#tasks-f-params`,
  prefilled from the task's stored params when editing, else from the
  node's config defaults). Saving prunes unknown node ids server-side.
  A duplicate name returns `409` and shows an inline error.
- **Blueprint edits propagate to tasks**: when a blueprint update
  removes `input.*` nodes, the server strips those nodes' entries from
  the `params` of every task referencing the blueprint
  (`tasks.set_params`, audit `task_params_pruned`); added nodes simply
  show up as `missing_inputs` (red) until the task is re-saved.
- **Slash commands**: typing `/` at the **start of the message or
  after a space** in `#chat-input` opens an autocomplete dropdown of
  the caller's tasks (fed by `GET /api/tasks` via the `tasksView`
  export of `static/tasks-view.js`); a `/` inside a word or path (e.g. `api/v1`)
  never opens it. ArrowUp/Down + Enter/Tab select, Esc closes, clicking
  an item selects. Selecting a `/name` opens the referenced blueprint's
  run view prefilled with the task's stored params — it does not send
  anything by itself. Unknown `/foo` stays literal text. The command
  namespace is the `tasks.name` column with its `UNIQUE(user_id, name)`
  index, so no duplicate `/command` can ever exist.
- **Dev sandbox** (plan 1796759253278, mandatory in the UI since plan
  1797854580000): the edit drawer has a "Dev sandbox" dropdown
  (`#tasks-f-sandbox`, shown only when `/api/features` advertises
  `sandboxes`), fed by `GET /api/sandboxes`, persisted as `sandbox`
  in the task create/update body (`tasks.sandbox_id`,
  ownership-checked server-side). When the sandboxes feature is on,
  the "No sandbox" choice is gone and saving without a sandbox is
  blocked — every task run executes inside one (and its diff is
  reviewable in the run drawer). New tasks preselect the first
  sandbox (the `default` one provisioned at account creation). The
  task list shows a `sandbox: <name>` badge for attached tasks. At
  run time the sandbox is resolved with precedence task > chat
  session > none.

### 1.4a Scheduled tab (latest digest of each scheduled task)

- A mode, **Scheduled** (`#mode-scheduled-btn` / `#view-scheduled`,
  i18n `mode.scheduled` — « Planifiées » in French), sits between
  Discussion and Stories in `#mode-toggle` (Sandboxes sits after
  Blueprints). It is **hidden unless the caller
  has at least one schedule**: `static/scheduled-view.js` fetches
  `GET /api/schedules/digests` on shell mount and calls
  `mode.setScheduledEnabled(count > 0)`, the same visibility gate
  Stories/PRs/Sandboxes use.
- The button carries a caret (`#scheduled-caret`) that expands a
  sidebar list of the scheduled task names (`#sidebar-scheduled` /
  `#scheduled-tasks`, reusing the chat-session list styles and the
  `.sidebar-chats` indent/border treatment), mirroring the Discussion →
  chats pattern. The list is **closed by default** and purely manual:
  nothing opens or closes it automatically, and it never closes the
  chat list; the toggle is persisted in `localStorage` under
  `nagent.sidebar.scheduledOpen`. A task name is highlighted only
  while the Scheduled mode is active, so the menu never looks like two
  modes at once; symmetrically, the active chat session is highlighted
  only in Discussion mode (see §4.1). Clicking a name selects the task
  (persisted in `localStorage` under `nagent.scheduled.task`) and
  opens the mode.
- The view itself only reads digests: a picker row of the scheduled
  tasks (with a « paused » hint for disabled schedules) and, for the
  selected task, its cron / next run, a status pill and the **latest
  digest** — the `output.*` nodes' text of the task blueprint's most
  recent run (any source), rendered as markdown, plus an "Open run"
  button that opens the existing run drawer
  (`blueprintRun.viewRun(blueprint, run_id)`).
- Backend: `GET /api/schedules/digests` (`scheduler/routes.rs`)
  joins every schedule with its task, blueprint and latest run; the
  digest text comes from `run_digest_text` (`blueprints/routes.rs`),
  the same extraction `deliver_chat_report` posts to chat, capped at
  `MAX_REPORT_CHAT_BYTES` — the view and the chat report cannot
  drift. Schedules whose task or blueprint is gone are skipped; a
  blueprint that never ran yields an empty digest and a null `run_id`.
- Refresh triggers: shell mount, entering the mode (`modechange`),
  schedule edits from the Tasks tab (`nagent:schedules-changed`
  dispatched by `tasks-view.js` on schedule save/delete/run-now), the
  server-push `schedule_report` event (`nagent:schedule-report`
  dispatched by `chat/activity.js`), and the manual Refresh button.

### 1.4b Sandboxes tab (per-user dev sandboxes)

- A mode, **Sandboxes** (`#mode-sandboxes-btn` / `#view-sandboxes`),
  hidden by default; `static/sandboxes-view.js` unhides it when
  `/api/features` reports `sandboxes: true` (server
  `[sandboxes].enabled`), via `mode.setSandboxesEnabled` —
  same pattern as the Stories / PRs tabs, including the
  persisted-mode fallback when the flag turns off.
- Backed by `GET/POST /api/sandboxes`, `GET/PATCH/DELETE
  /api/sandboxes/:id`. The table (`#sandbox-list`) has name,
  size, creation date, inline rename and delete behind
  `window.nagentConfirm` (hard delete server-side). No file
  explorer, no preview.
- **Detail row with tabs** — the "Repos" button per row expands a
  detail row organised as three tabs (`.sandbox-detail-tabs`:
  **Repos** / **Run worktrees** / **Chat worktrees**, counts in the
  labels, selection remembered per sandbox): one table visible at a
  time instead of a stacked wall of sections. Above the tabs a
  checkbox (`.sandbox-rules-optout`) toggles the per-sandbox
  project-rules opt-out (`PATCH /api/sandboxes/:id {rules_opt_out}`,
  plan 1797985400000 H5, the baseline migration): when checked, each clone's
  `AGENTS.md` is injected (fenced, capped at 16 KiB) into the chat
  prompts of sessions working in this sandbox.
- **Repos tab** (plan 1796827409303): the cloned git repos of that
  sandbox (`GET /api/sandboxes/:id/repos`: dest, current branch,
  remote, size, delete behind `window.nagentConfirm` via
  `DELETE /api/sandboxes/:id/repos/:dest`) and a clone form
  (`POST /api/sandboxes/:id/clone`: repo `owner/repo` or https URL,
  GitHub account dropdown fed by `GET /api/integrations/github/accounts`,
  optional branch, local dir under the sandbox's `git/` — default the
  repo name — and `--depth`, default 1). The clone authenticates with
  the saved GitHub account; the token never leaves the server
  (temp `GIT_ASKPASS`, AGENTS.md §6). Per-row **Diff** opens the
  side-panel diff drawer below.
- **Run worktrees tab** (plan 1797854580000 phase 3): the per-run
  worktrees (`GET /api/sandboxes/:id/worktrees`: run id, branch
  `nagent/run-<id>`, head, size, clean/dirty) with a per-entry
  **Clear** button and a **Clear all** button (`DELETE
  /api/sandboxes/:id/worktrees/:run_id`, behind
  `window.nagentConfirm`; local `git worktree remove --force`, never a
  remote verb). Run rows expose `worktree` + `isolated` in the run
  JSON, and the run drawer's Diff section reads the run's worktree.
- **Chat worktrees tab** (plan 1797899000000 W1 phase 3): the
  per-chat-session worktrees (`GET /api/sandboxes/:id/chat-worktrees`:
  session title or id, repo `dest`, branch `nagent/chat-<session>`,
  head, size, clean/dirty). Per entry:
  - the session cell is a **link button** — clicking it refreshes the
    session list and jumps to Discussion with that session loaded;
  - **Diff** opens the side-panel diff drawer against the worktree's
    creation commit (`GET
    /api/sandboxes/:id/chat-worktrees/:session_id/diff`);
  - **Sync** fetches the clone's origin and rebases the worktree onto
    the fresh upstream (`POST …/sync`, behind `window.nagentConfirm`
    which warns that a conflict stops the rebase mid-flight and points
    at the chat session to fix it — `rebase` is allowed through
    `local_exec`'s git verbs); the conflicted file list lands in the
    detail status line;
  - **Checkpoints** opens the side drawer listing the worktree's
    checkpoint commits (plan 1797985400000 H3 — the tool loop commits
    one with a `nagent-checkpoint:` message before each agent write
    round), each with a **Restore** button (`POST …/checkpoints/restore`,
    destructive `git reset --hard`, behind `window.nagentConfirm`);
  - **Remove** (`DELETE
    /api/sandboxes/:id/chat-worktrees/:session_id`, behind
    `window.nagentConfirm`). The worktrees themselves are created by
    the LLM through the `local_git_worktree` tool (inline approval
    card, like the other `local_*` tools) or by the session's composer
    hint; deleting the chat session cascade-removes its worktree.
- **Diff drawer** (right side, `.drawer` overlay): both the repo and
  the chat-worktree **Diff** buttons open it — title + subtitle, base
  stats, per-file hunks, **Download patch** (`?format=patch`). A
  **Unified/Split** toggle in the drawer header switches between the
  unified diff and a side-by-side two-column view (deletions left,
  additions right, context on both sides); split view is a frontend-only
  transformation of the existing JSON payload (plan 1798000000000).
  Keyboard navigation (N6): `j` / `k` expand and scroll to the next /
  previous file, `a` toggles every file expanded / collapsed — a hint
  (`j/k: navigate · a: toggle all`) sits in the drawer header. One
  instance at a time; Escape / scrim / × close it. Replaces the old
  inline diff host inside the detail row. The **Commit…** /
  **Publish…** actions open a side pane inside the diff drawer (the
  panel widens leftward and the pane docks beside the diff in a
  two-column split, sliding in from the left; Escape closes the pane
  before the drawer). The pane carries the
  usual LLM selector (the same model groups as the chat picker,
  defaulting to the model selected in the current chat session) and a
  **Draft with LLM** button that fills the commit message textarea
  from a server-side LLM draft of the worktree patch (`POST …/chat-worktrees/:session_id/commit-message`,
  model taken from the selector); committing / publishing stays a
  separate explicit click.
- **Session context icons in the chat header** (plan 1797985400000
  ergonomics follow-up): the session-scoped context moved out of the
  composer row into `.chat-header` —
  - **Mode icon** (`#chat-mode-btn` inside `#chat-mode-wrap`): bolt
    icon = Apply, clipboard icon = Plan (accent-coloured while Plan is
    on); the dropdown lists both modes with a one-line description and
    marks the active one. Per-session default Apply — see §4.6.
  - **Sandbox icon** (`#chat-sandbox-btn` inside `#chat-sandbox-wrap`):
    a cube icon button opening a small dropdown menu (`#chat-sandbox-
    menu`: "No sandbox" + one entry per sandbox, active one marked).
    The choice is persisted server-side on the chat session
    (`PATCH /v1/chat/session/:sid {sandbox}`, loaded via `GET
    /v1/chat/session/:sid` on session switch) and sent on every turn
    as `body.sandbox` (id only — `chat/stream.js`), which the proxy
    resolves + strips before forwarding upstream. If the selected
    sandbox is deleted, the icon falls back to "No sandbox".
  - **Worktree icon** (`#chat-worktree-btn`): a git-branch icon shown
    only when the current session owns a chat worktree (tooltip =
    branch · repo · head · dirty · path); clicking it opens the
    **diff drawer** for that worktree directly from the chat (plan
    1797985400000 ergonomics follow-up), falling back to the Sandboxes
    tab when no worktree could be resolved (checkpoints and sync stay
    in the Sandboxes tab). Decorative lookups fail hidden.
  The composer row keeps only per-send controls (model, attach,
  location, mic, send) — the reasoning level moved into the model
  picker's per-model submenu (plan `1797532119304` §4.8).

### 1.4c Reminders view (activity center)

Top-level view (`#view-reminders`, mode `reminders`) hosting the
activity center — the live reminders (`GET /api/reminders`) and
in-memory timers (`GET /api/timers`) the assistant set through the
chat (consolidated plan §3.1 L1 / §4.2c). Reached from the left
sidebar's **Tasks submenu** (`#sidebar-tasks-sub`, the caret on the
Tasks button), where the **Reminders** entry (`#mode-reminders-btn`)
sits before **Blueprints**; the command palette offers it too when the
feature is on.

- Gated by the `reminders` feature flag: `reminders-view.js` calls
  `mode.setRemindersEnabled(...)` on every features refresh, which
  hides the sidebar entry and falls back to the default mode when the
  flag turns off while the view is open (same pattern as Stories /
  PRs / Sandboxes / Scheduled).
- Rows show the message, fire time and status (`pending` / `fired`),
  with **Cancel** (`POST /api/reminders/:id/cancel` /
  `POST /api/timers/:id/cancel`, CSRF-checked; a foreign /
  already-fired / unknown id is an indistinguishable
  `cancelled: false`) and a **Refresh** action in the page header.
- The list refreshes on view entry, on the 2-minute auto-refresh, and
  on every `nagent:activity-changed` event (a reminder/timer firing or
  being cancelled elsewhere). `static_assets.rs::
  reminders_live_in_their_own_sidebar_view` pins the view ids, the
  submenu position before Blueprints, and the absence of the list from
  the Tasks view.
- Delivery is unchanged: `chat/activity.js` still owns the
  `/api/events` WebSocket that appends the system chat bubble, fires
  the browser notification and reads the text aloud (§4.2c).

### 1.5 Blueprints tab (node-graph editor)

- A mode, **Blueprints** (`#mode-blueprints-btn` / `#view-blueprints`),
  always visible next to Tasks. Backed by `static/blueprints-view.js` (list +
  routing), `static/blueprint-editor.js` (canvas) and
  `static/blueprint-run.js` (run view), over the per-user
  `/api/blueprints*` routes (plan 1796228370881; see
  `docs/blueprints.md`).
- **List view**: the caller's blueprints with "+ New blueprint"
  (name + description) and per-card Edit / Run / Duplicate / Delete.
- **Import template menu** (`#bp-import-menu`, L2 daily brief plan
  `1797365547598`): when `GET /api/blueprints/templates` returns any,
  the header actions carry an "Import template" dropdown next to
  "+ New blueprint" listing the shipped templates (name, description
  as tooltip); picking one installs it. Install materializes the
  template as the caller's own blueprint **and** task
  (`POST /api/blueprints/templates/:name/install`, 201); a 409 (name
  already taken) toasts "already installed — edit or duplicate it
  instead". The shipped `daily-brief` template is then scheduled from
  the **Tasks** tab (cron is UTC); see `docs/blueprints.md`
  §Shipped templates.
- **Export / Import file** (plan 1798000000000): the editor header
  carries an **Export** button that downloads a portable
  `.blueprint.json` (name / description / graph / skills — no internal
  id or timestamps) via `GET /api/blueprints/:name/export`. The list
  header carries an **Import file** button (`#bp-import-file-btn` +
  hidden file input) that creates a blueprint from such a file via
  `POST /api/blueprints/import` (same validation as create; a name
  clash returns 409 and an inline error).
- **Editor view**: three panes — palette (node types from
  `GET /api/blueprints/meta/node-types`: the v1 `input.text`,
  `input.github_pr`, `input.shortcut_story`, `llm.prompt`,
  `output.text` plus the five L2 `input.*` data providers
  `input.email_inbox`, `input.caldav_today`, `input.github_notifications`,
  `input.reminders`, `input.weather`, and any allowlisted `tool.<agent>`),
  an SVG canvas (`#bp-canvas`) with pan/zoom where nodes
  are cards wired by dragging output pin → input pin (bezier edges; one
  edge per input port; click an edge + Del to remove; drag a card to
  move it), and an inspector with the selected node's config form. New
  nodes are placed smartly: same type as the selected node → below it;
  next category in the input → process → output chain → to its right
  (or below the last node of that type if one exists); otherwise the
  canvas center. The `llm.prompt` model field is a combobox fed by the
  grouped `llm_models` of `/api/features` (`provider/model` full ids),
  the `input.github_pr` account field lists the caller's GitHub
  accounts (`GET /api/integrations/github/accounts`), and the
  template textarea autocompletes `{{…}}` with the connected port
  names. Save = `PUT /api/blueprints/:name`; validation errors (cycle,
  unknown port, bad config → HTTP 400) are mapped back onto the
  offending nodes/edges with red outlines + a message.
- **Run view** ("▶ Run"): a form with one labeled field per `input.text`
  node, then the SSE stream of `POST /api/blueprints/:name/run` —
  node cards light up live (pending / running / done / failed), edges
  animate, a step drawer lists the execution, and the final
  `output.text` renders as markdown with "copy" / "send as chat
  message". Past runs are listed per blueprint (`GET …/runs`) and
  re-openable. The **Check CI** section shows the run's GitHub Actions
  conclusion per job, and for failed jobs a collapsible **Log tail**
  (the `log_excerpt` the CI endpoint already carries; N2).

### 1.6 Generic select component

- `static/vue-components.js` exposes `window.nagentCombo`
  (`enhance(select, {filter})` / `enhanceAll(root)`): it turns any
  `<select>` into a button + dropdown combo (the same pattern as the
  chat model picker `#chat-model`, wired separately by
  `chat-model-combo.js`). The `<select>` stays in
  the DOM hidden as the value holder, so existing `value` reads and
  `change` listeners keep working; the combo dispatches a bubbling
  `change` on the select when an option is picked. The filter input is
  only shown when the select has more than 8 options. All selects in
  `index.html` (language, TTS voices, reply language, LLM provider
  kind/model, auth, PR filters, task blueprint picker, blueprint
  picker) and the dynamically created ones (integration field selects,
  GitHub `default_account`, blueprint inspector selects) are enhanced
  automatically on `DOMContentLoaded` / `app-shell-mounted`.
- `static/vue-components.js` exports `nagentConfirm(message, opts)`
  (danger confirm) and `nagentPrompt(message, defaultValue, opts)`
  (text input dialog), backed by the `<dialog class="confirm-dialog">`
  component in the same file — the app-wide replacement for the raw
  `window.confirm` / `window.prompt` / `alert()` calls.

### 1.7 URL routes (hash-based) and the Welcome view

- Every view has a shareable hash route: `#/welcome`, `#/transcript`,
  `#/discussion`, `#/tasks`, `#/blueprints`, `#/settings` and
  `#/settings/<section>` (`privacy` / `memory` / `llm` /
  `integrations` / `mcp` / `skills` / `tools` / `notifications`),
  plus the conditional `#/stories` and `#/prs`.
  `#/discussion/<session-id>` deep-links a chat session: on load and on
  every session switch the hash is mirrored with the active session id
  (`router.replace`, no `hashchange` loop), and a hash carrying a known
  session id selects it at boot (`initChatSessions`), so a refresh lands
  on the same conversation.
- `static/router.js` (included **before** `mode.js`) owns the hash side:
  `hashchange` → route callbacks registered through the router's
  `onRoute()` — `mode.js` subscribes and calls `show(mode, section)`.
  A deep link present at load is held as the router's pending route
  (`getPendingRoute()`) and applied on `app-shell-mounted` with
  `dispatch: false`, so no spurious initial `modechange` fires. Unknown hashes fall back to the default mode and
  the hash is rewritten to match. Hash routing (not the History API) is
  deliberate: the server serves the shell only at `/` and `/index.html`
  (`crates/nagent-server/src/http/mod.rs`), so path-based routes would
  404 on refresh.
- `mode.js` mirrors the active view back into `location.hash` via
  `history.replaceState` (which does not fire `hashchange`, so there is
  no loop) on every `applyMode` / `applySettingsSection`.
  `localStorage["nagent.mode"]` stays as the no-hash fallback; both
  stores are written on every navigation. Mode-button and settings-rail
  clicks only set `location.hash`; the `hashchange` handler applies the
  mode, so `modechange` / `settingssectionchange` are still dispatched
  exactly once per navigation.
- The **Welcome** view (`#view-welcome`, first sidebar tab
  `#mode-welcome-btn`) is the default mode for fresh profiles
  (`DEFAULT_MODE = "welcome"` in `mode.js`; a stored `nagent.mode` still
  wins, so existing users land where they left off).
- The Welcome view renders a widget grid (`#welcome-widgets`, Vue mount
  `welcome-view.js`) fed by the classic module `welcome.js`:
  - **PRs card** — `GET /api/integrations/github/prs?state=open&limit=1`,
    response envelope `{ data: { total, count, prs, … } }` (the handler
    wraps the client payload in `data`); the card reads `data.total`,
    which the server computes before the limit truncation, so `limit=1`
    is enough. Links to `#/prs`.
   - **Stories card** — `GET /api/integrations/shortcut/stories?limit=1`,
     reads `data.total` (falling back to `data.count`); links to
     `#/stories`.
   - **Active worktrees card** (plan 1797985400000 follow-up) — sums
     `chat_worktrees` + `run_worktrees` over `GET /api/sandboxes` (the
     list response carries both counts per sandbox, computed from the
     `worktrees/` / `runs/` directories); the hint shows the breakdown
     (`N chat · M run`). Gated on `sandboxesEnabled()`; when the
     feature is off the card shows "Server feature off". Links to
     `#/sandboxes`.
  - Both cards are gated on the same `show_dashboard` flags as their
    tabs (`mode.prsEnabled()` / `mode.storiesEnabled()`); when the tab
    is disabled the card shows a "Connect in Settings" state linking to
    `#/settings/integrations`. States: loading / ok / zero / error /
    disabled. Counts reload on entering the view, on
    `integrationsupdated`, and on `dashboardflags` (dispatched by
    `mode.js` whenever a dashboard tab is shown/hidden). Pure-API
    endpoints only — never the LLM.
- Below the widget grid, `#welcome-sections` (rendered imperatively by
  `welcome.js`, outside the Vue mount point) makes the Welcome view a
  home (plan 1797854460000 item N7):
  - **Quick actions** — New chat (clicks the sidebar
    `#chat-new-session`), New task (`#/tasks` then the `+ New task`
    button), Open sandboxes (`#/sandboxes`). Recent sessions live in
    the sidebar session list, so the Welcome view does not repeat them.
  - **Recent runs** — `GET /api/tasks/runs?limit=5` as rows
    (`/task` or blueprint name, status pill, start time); click routes
    to `#/blueprints` and opens the run drawer via
    `blueprintRun.viewRun(blueprint, runId)`.
  - **Try an agent** — `GET /v1/agents` (read-only agent surface,
    AGENTS.md §9), first 6 by name with a description; click routes to
    Discussion and prefills the composer with `/<agent> ` via
    `chat.prefill`.

## 2. Audio capture pipeline (shared)

The audio stack is identical in both modes. It is implemented in
`crates/nagent-server/src/static/audio.js` and exposed as the `AudioCapture`
class. `app.js` (Transcript) and `chat.js` (Discussion) each instantiate
their own `AudioCapture` against their own DOM, sharing only the
underlying Silero VAD.

When the server reports `features.stt = false` (i.e. `[voice.external]`
is absent on `nagent-server`, or `[stt].enabled = false` in the voice
service's `voice.toml`), the `applyFeatureGates()` function in `chat.js`
hides every STT
control up-front: the Transcript Record button, language picker,
translate-to-EN and auto-stop checkboxes, the transcript voice
oscilloscope, the Discussion mic button, the Discussion language
picker, translate-to-EN and backend chip (all inside the chat settings
drawer, §4.3), inline voice oscilloscope, and the
parent `.chat-audio` and `#view-transcript > .controls` sections.
The `#chat-settings-btn` trigger is hidden only when STT **and** TTS are
both off, since the same drawer also holds the read-aloud controls —
a TTS-only server keeps it. `.chat-audio` wraps only the language
section inside the drawer for exactly that reason.
The body gets a `stt-disabled` class as defence-in-depth. The
`Ctrl+Shift+R` (Transcript, in `shortcuts.js`) and `Ctrl+Shift+D`
(Discussion, in `chat.js`) keyboard shortcuts are gated the same
way and become no-ops.

Pipeline:

```
MicVAD (on-device Silero, vendored) → WebSocket(/ws) → server-side Whisper
```

Concrete behaviour:

- **VAD singleton**: `ensureVad()` lazily constructs one `MicVAD` for the
  page lifetime using `model: "v6"` and assets from
  `/static/vendor/vad/`. The model is a ~3 MB download; instantiating
  twice is avoided by caching the construction promise.
- **VAD configuration**: `positiveSpeechThreshold: 0.6`,
  `negativeSpeechThreshold: 0.4`, `minSpeechFrames: 6`,
  `preSpeechPadFrames: 1`, `postSpeechPadFrames: 3`. ORT is configured
  with `logLevel: "error"`, `wasm.proxy = false`, `wasm.numThreads = 1`.
- **Cross-mode dispatch**: a module-level `activeRecorder` pointer
  routes `onFrameProcessed` / `onSpeechEnd` callbacks to whichever
  `AudioCapture` is currently recording. This works around the fact that
  MicVAD accepts its callbacks once at construction time and offers no
  swap API.
- **Cross-mode exclusivity**: every `AudioCapture` registers itself in
  `allRecorders`; clicking Record in one mode tears down any other
  instance before starting, so only one microphone stream is ever open.
- **Wire protocol**: a postcard-style binary codec mirrored from
  `stt-proto` lives in `audio.js` (`Tag`, `writeVarint`, `writeString`,
  `encodeAudioFrame`, `decodePayload`, etc.). The server returns
  `PartialTranscript`, `FinalTranscript`, `BackendInfo`, and `Error`
  tags.
- **Inactivity watchdog**: while recording, a 5 s timer
  (`INACTIVITY_TIMEOUT_MS = 5_000`) auto-stops the capture if no frame
  crosses `INACTIVITY_SPEECH_THRESHOLD = 0.4`. The timer is gated on
  `#inactivity-check`; Transcript mode persists the toggle in
  `localStorage` under `nagent.audio.inactivityEnabled`.
- **Auto-stop on view hide**: when the owning `containerEl` becomes
  `hidden` (e.g. the user switches modes), the capture pauses itself.
- **Public `stop()`**: `AudioCapture.stop()` is idempotent and is called
  by `chat.js` as soon as the FinalTranscript triggers the LLM request,
  so the mic closes during the model's response.

## 3. Transcript mode

Implemented by `crates/nagent-server/src/static/app.js`. The DOM lives under
`<main id="view-transcript">` in `index.html`.

### 3.1 Toolbar controls

- **`#record-btn`**: single toggle button with `data-state` reflecting
  the pipeline state. Idle → "Record"; click → disabled "Loading…"
  during VAD init (prevents double-clicks); running → red "Stop".
- **`#lang-select`**: language picker with the values
  `""` (Auto-detect), `en`, `fr`, `es`, `de`, `it`, `pt`, `ja`, `zh`.
  Preselected from `navigator.languages` on first load by
  `preselectFromBrowser` (see [§7.1](#71-locale-aware-preselection)).
- **`#translate-check`**: translate the transcript to English.
- **`#inactivity-check`** (default checked): auto-stop after 5 s of
  silence. Persisted in `localStorage`.
- **`#download-btn`**: disabled until at least one line exists; downloads
  the full transcript as `transcript.txt` with the format
  `<ts> [<lang>] (<latency>) <text>` per line.
- **`#clear-btn`**: disabled until at least one line exists; pops an
  in-app confirmation dialog (the `confirm-dialog` component in
  `vue-components.js`) before wiping the in-memory list.
- **`#status`**: status pill (`idle`, `loading`, `connecting`,
  `listening`, `recording`, etc.) updated by `AudioCapture` callbacks.
- **`#backend-info`**: shows backend hints surfaced by the server
  (e.g. whisper.cpp build flags, GPU backend).

### 3.2 Transcript list

- An ordered list (`<ol id="transcript-list">`) appended in document
  order. Each `<li>` shows the language code in brackets, a local
  timestamp, an optional `latency` chip (audio → FinalTranscript
  round-trip, rendered as `123ms` / `1.2s`), and the recognised text.
- An empty-state row (`"No transcript yet. Click Record to start."`)
  appears when the list is empty and is removed on the first
  appendLine.
- While recording, `PartialTranscript` frames from the voice service
  render as one live italic `li.transcript-partial` at the bottom of
  the list (replaced on each partial, cleared when the final transcript
  lands, when recording stops, or on clear — plan 1797854460000 N4).
  Partials are display-only and never persisted to history or the
  server; in Discussion the same partial shows as `listening: <text>`
  in `#chat-status` while recording.
- Auto-scrolls to the bottom on each new line.

## 4. Discussion mode (chat)

Implemented by `crates/nagent-server/src/static/chat.js` (thin coordinator)
plus the `static/chat/` module cluster (sessions, stream, render, tools,
slash commands, …). The DOM lives under `<main id="view-discussion">`, which
holds a chat-main area and nothing else: the documents panel, the
integration rows and the speech controls all live in right-hand drawers
(§4.2b) opened from the chat header, so the conversation gets the full
width instead of losing a fixed 260px rail on every screen.

Plan 1798000000001 adds three Discussion-mode conveniences:

- **Session timeline** (`chat-timeline.js`): the header toggle
  (`#chat-timeline-toggle`) swaps `#chat-messages` for a condensed
  one-row-per-event list (user / assistant / tool call, timestamp +
  icon); clicking a row returns to the full view and scrolls to the
  message.
- **Smart composer suggestions** (`chat-suggestions.js`): ghost chips
  above the input (`#chat-suggestions`) derived from the previous
  session topic and the configured integrations (GitHub PRs, email
  inbox); dismissible per browser session.
- **Cross-session message search** (S4): the sidebar search input also
  queries `GET /v1/chat/search/messages` and lists content matches
  (session title + snippet) below the session-title matches; clicking
  a match switches session and scrolls to the message.

Settings → Audit gains an **Export CSV** button (`#audit-export-btn`)
that downloads the current audit tab via `GET /api/audit/export`.

Plan 1798000000002 (UX comfort bundle) adds four more conveniences:

- **Quick actions on tool cards** (N13): every resolved tool card
  carries a row of contextual buttons — "Copy error" + "Retry" on
  failed tools, "Open in GitHub" on `github_*`, "Copy PromQL" on
  `query_metrics`, "Copy command" on `local_exec` (§4.6.2).
- **Notification center** (N7): a bell in the sidebar header with an
  unread-count badge; the panel lists the persisted notifications
  (§4.2c).
- **Extended command palette search** (N9): when the Ctrl+K query
  matches no command, the palette also fetches message-content
  matches (`GET /v1/chat/search/messages`, session title + snippet,
  clicking switches session and scrolls to the message) and skill
  name/description matches, grouped below the command results.
- **Diff review keyboard navigation** (N6): the sandbox diff drawer
  supports `j` / `k` / `a` (§1.4b).

### 4.1 Chat sessions (app sidebar sub-section)

- The session list lives in the app sidebar (`#app-sidebar`), in the
  `.sidebar-chats` block nested inside `#mode-toggle` right under the
  Discussion tab, rendered by the `app-sidebar.js` Vue app. A caret
  on the Discussion tab collapses/expands it (state persisted in
  `nagent.sidebar.chatsOpen`); the block is always available and
  hidden only when the sidebar is collapsed to its 56px icon rail.
  Clicking a session (or New chat) from another mode navigates to
  Discussion first (`ensureDiscussionMode` in `chat/sessions.js`).
  The active session is highlighted only while the Discussion mode is
  active (`currentMode` gate in `app-sidebar.js` + the `index.html`
  bindings) — symmetric to the Scheduled list highlight.
- `#chat-new-session` button to start a fresh conversation.
- `#chat-sessions` renders the in-memory session list sorted by
  `updatedAt` desc; each item supports **delete** (trash icon revealed on
  row hover, `DELETE /v1/chat/session/:sid`). There is no inline rename
  UI — the title is auto-derived from the first user turn
  (`deriveTitle`, capped at `TITLE_MAX`) and pushed to the server with
  `PATCH /v1/chat/session/:sid/title` (the baseline migration; the proxy also
  derives it server-side via `set_title_if_empty` on the first
  persisted user message). Clicking an item switches the active
  session.
- The server is the source of truth (plan 1796922474025 phase 2): the
  UI session id **is** the server session id. `chat-sessions.js` keeps
  only an in-memory cache (sessions + per-session history, capped at
  `HISTORY_CAP = 200`) for the page lifetime — nothing chat-related is
  written to localStorage (only the model picker pref
  `nagent.chat.model` stays local). On boot, `initChatSessions`
  fetches `GET /v1/chat/sessions`, activates the most recent one (or
  mints a fresh one via `POST /v1/chat/session`); a session's messages
  are loaded once from `GET /v1/chat/session/:sid/messages` on first
  open (`ensureHistoryFromServer` in `chat/server-sync.js`).
- `TITLE_MAX = 60` caps the auto-derived title (first user turn,
  collapsed whitespace, trailing ellipsis when truncated). New
  sessions start with the `DEFAULT_TITLE = "New chat"` placeholder
  until the first user turn derives the real title.

### 4.2 Header / model picker

- **Model picker** (`chat-model-combo.js`, plan `1797532119304` §7):
  provider subsections kept; each row shows the display name from the
  upstream model card when published (else the id), a « Preview »
  badge when the card's `released_at` is younger than the 90-day
  recency window (plan §4.7), and — on reasoning-capable rows only —
  the reasoning-level chevron/submenu described in §1.4. A « More
  models… » row opens Settings → LLM; the footer reads « Managed by
  <provider> » for the selected model's group. Labels go through the
  `i18n/` dictionaries. The hidden `#chat-model` `<select>` remains
  the system of record (value holder + `change` dispatch).
- **Context pill** (`#chat-context-pill`, fed by the `context_usage`
  SSE frame): `ctx 12.4k / 32k · 38%` with a fill bar — neutral below
  `context_warn_pct`, amber at/above it, red at 95%+. When the frame
  carries `suggest_compact: true` the pill becomes clickable and calls
  `POST /v1/chat/session/:sid/compact` (one-shot history compaction on
  the next turn, regardless of `auto_compact_threshold_pct`).
- **Tool trace on reload**: tool results stream live as bubbles during a
  turn and are persisted server-side (`chat_tool_events`, migration
  `0032`; `GET /v1/chat/session/:sid/tool-events`). `chat_messages`
  stores only the final assistant text, so tool calls and their results
  live in the browser's local history plus those events. On session load
  (`server-sync.js`) the merge keeps the local rows that carry
  `tool_calls` and attaches each persisted event to its `tool_results`
  entry, which is what `toolEntries` (`chat-messages-view.js`) renders.
  Live and reloaded sessions therefore show the same per-tool block, and
  the model only ever received the summarized copy (`llm/tool_output.rs`).
- **Layout**: the conversation is not a framed panel. Turns flow on the
  page background inside one reading column (`--chat-read`, 60rem,
  applied by `.chat-messages > *` and by `#chat-form`), so the composer
  sits on the same axis as the prose. The assistant answers as
  borderless markdown with a right gutter reserved for its
  hover-revealed affordances; the user turn is a quiet accent-tinted
  bubble (`16px 16px 4px 16px`). The composer is a sticky capsule with
  the textarea on top and the action row below, and it owns the focus
  ring (`#chat-form:focus-within`) since neither the textarea nor the
  capsule draws a border of its own.
- **Pinned header**: `.chat-header` is `position: sticky` at the top of
  `.chat-main` with a translucent blurred fill, so `#chat-status` (the
  LLM status pill) and the export / settings buttons stay reachable at
  the bottom of a long answer instead of forcing a scroll back up.
- Header controls, in order: the status pill (right-aligned by
  `margin-left: auto`), then the icon buttons sharing the
  `.chat-icon-btn` chrome — `#chat-docs-btn`, the per-session tools
  (todo, specs, filter, mode, sandbox, explorer), `#chat-export-menu`
  and `#chat-settings-btn`. `#chat-docs-btn` is hidden until its
  feature is available (the `documents` flag, `documents.js`). The
  environment and activity buttons were removed from this header:
  integrations are managed in Settings → Integrations (§4.4a) and
  reminders / timers in the Reminders view (§1.4c). There is
  **no Clear button**: clearing is a per-session action and lives on
  the session row in the sidebar chat list (§4.1), next to the session
  it would delete.
- `#chat-docs-btn` (`.chat-icon-btn`): opens the documents drawer
  (§4.2b), which hosts the attachment panel of §4.2a.
- `#chat-settings-btn` (`.chat-icon-btn`): opens the chat settings
  drawer, see §4.3.
- `#chat-export-menu` (`.chat-icon-menu`, a `<details>` whose
  `<summary>` is the icon button): the per-session export menu; hidden
  until the first message lands.
- `#chat-model` populated from `feature("llm_models")`, which is
  populated server-side from the upstream `/v1/models` query inside
  the `GET /api/features` response (see `crates/nagent-server/src/http/features.rs`
  and `crates/nagent-server/src/llm/proxy/mod.rs::fetch_upstream_model_list`).
  The frontend never calls `/v1/models` directly — that route is
  kept for direct callers (`curl`, SDKs) but the chat UI uses the
  feature-flag payload exclusively. The server bounds the upstream
  fetch with `UPSTREAM_MODELS_TIMEOUT` (3s) and collapses to
  `[default_model]` on any failure so the dropdown is never empty.
- `#chat-status` mirrors the same status-pill semantics as Transcript.
- **Global toasts** (plan 1797854460000 item N6): `static/toast.js`
  renders a fixed `#toast-root` container (bottom-right, above scrims)
  with queued toasts (`info` / `success` / `error`, auto-dismiss,
  close button, `role="status"` + `aria-live="polite"`).
  `vue-support.js::showToast` (still exported as `window.showToast` /
  `window.nagentUi.showToast`, so all existing callers work unchanged)
  delegates to it and additionally mirrors `error` toasts into
  `#chat-status` for 4 s, preserving the old composer status-line
  behavior.
- `#chat-location-pill`: lives in the prompt bar next to the model
  picker (not in the header). It is an icon-only pin button: with no
  cached position its click runs the geolocation opt-in; once a
  position is cached the accuracy / age / last-updated detail is
  exposed as a hover (and focus-visible) tooltip via `data-tip`
  (`chat/location.js`), and the click navigates to the Settings tab →
  Privacy & context section for location management (see §4.4a).
  Hidden outright when `window.isSecureContext === false`.

### 4.2b Chat drawers (`#chat-docs`, `#chat-sheet`)

Both right-hand panels are the same component: a `.chat-sheet` shell
spanning the view, holding a `.chat-sheet__scrim` and a
`.chat-sheet__panel` aside. One controller owns them all —
`static/chat-settings-sheet.js`, exposed as the `drawers` module
export (`{ open, close, closeAll, isOpen }`) — keyed by a
small `DRAWERS` descriptor array (`docs`, `settings`).

- **One at a time**: they slide in from the same edge, so opening one
  closes the others. Esc, the scrim, the `×` close button and a mode
  change all close; Tab is trapped inside the open panel and focus
  returns to the trigger on close.
- **`draweropen` event**: the controller dispatches
  `document`-scoped `CustomEvent("draweropen", { detail: { name } })` on
  every open, so consumers can render lazily instead of watching
  `data-open`.
- **`#chat-docs`** (`.chat-sheet__panel--narrow`, 320px): the attachment
  panel of §4.2a. `documents.js` still resolves `#documents-panel` by id
  and gates `#chat-docs-btn` from the `documents` feature flag — hiding
  the trigger rather than the panel, so the drawer can never be opened
  with an empty body.
- **`#chat-sheet`**: the speech controls of §4.3.

The environment drawer (`#chat-env`) and the activity drawer
(`#chat-activity`) were removed from the chat header: the integrations
rows moved to Settings → Integrations (§4.4a) — the only remaining
surface, editor modal included — and the activity center to the
Reminders view (§1.4c). The server-side tool list (`GET /v1/agents`)
that the environment drawer showed is no longer surfaced in the UI.

### 4.2c Reminders, timers and the activity center (consolidated plan §3.1 L1)

One-shot notifications the assistant sets through the `reminder_set` /
`timer_set` chat agents. Reminders are persisted server-side
(`reminders` table, migration `0002`) and survive restarts and session
switches; timers are in-memory only in v1 (a server restart drops them —
the plan's explicit trade-off). A boot supervisor claims due rows every
`[reminders].tick_secs` seconds (atomic `pending` → `fired`, the
`schedules` claim contract) and pushes them to the browser over
`GET /api/events` — the first server→browser WebSocket in the product
(`reminders/hub.rs::EventHub`, server-push only, `reminder_due` /
`timer_due` / `schedule_report` frames, fired-but-undelivered reminder
rows replayed on connect so a reminder that came due while the tab was
closed is never lost).

On a due event `static/chat/activity.js`:

- appends a **system chat bubble** (`⏰ reminder: …` / `⏱ timer: …`,
  `.chat-system` — a centered muted pill) to the active session and
  persists it via `POST /v1/chat/session/:sid/messages` so it survives
  reloads; toasts instead when no session is open;
- fires a **browser `Notification`** when the Settings → Notifications
  toggle (`nagent.notifications.enabled`, localStorage) is on and the
  permission is granted — the toggle requests the permission on enable
  (`Notification.requestPermission` needs a user gesture, so the
  settings pane is the only place that asks);
- **reads the text aloud** when the `tts` feature is on and
  `nagent.chat.ttsEnabled` is checked, through the shared
  `chat.speakText` player hook (never force-enables TTS).

**Scheduled report push** (`schedule_report` frame, L2 daily brief plan
`1797365547598`): the blueprints scheduler broadcasts it after a
scheduled run with `report = "chat_session"` posts its digest into the
most recent chat session. `activity.js` fires a browser `Notification`
with a ~140-char preview (title "nagent — daily brief") and, when the
run's target session is the open one, appends a **view-only assistant
bubble** — no re-POST, because the server already persisted the message
(a reload fetches the durable copy); it is never read aloud (digests are
long). The hub is the same `/api/events` socket reminders use, so the
push rides the `reminders` feature gate; a brief that fires while the tab
is closed is simply not pushed — its digest stays in the session history.

The activity center — the Reminders view (§1.4c) — lists the live items
from `GET /api/reminders` + `GET /api/timers` with fire time, status
badge (`pending` / `fired`) and a Cancel button (`POST …/:id/cancel`,
CSRF-checked; a foreign / already-fired / unknown id is an
indistinguishable `cancelled: false`). The subsystem is gated by
`[reminders].enabled` (default on, requires the auth DB): when off,
`/api/features` reports `reminders: false`, the routes are not mounted,
no supervisor runs, the six agents fail closed, and the UI surfaces
(Reminders view, Notifications settings tab, WebSocket client) stay
hidden.

**Notification center** (N7, plan 1798000000002): the same two events
that ride the hub are persisted as rows in the `notifications` table
(migration `0013`) — the reminders supervisor inserts a `reminder` row
when it claims a due reminder, and the blueprints `deliver_chat_report`
inserts a `schedule_report` row after posting the digest (both
best-effort; a failed insert never blocks the dispatch). The sidebar
header carries a bell (`#notifications-bell`) with an unread-count
badge; the panel (`#notifications-panel`, `static/notifications.js`)
lists the rows unread-first then newest-first (`GET
/api/notifications`, capped at 100), marks a row read on click (`POST
/api/notifications/:id/read`, CSRF-checked; a foreign / already-read /
unknown id is an indistinguishable `ok: false`) and offers **Mark all
read** (`POST /api/notifications/read-all`). The badge polls every 30s
and refreshes on every `nagent:activity-changed` event; the bell hides
itself when the API is unreachable. Cross-user rows are invisible
(scoped repo, e2e: `tests/notifications_e2e.rs`).

### 4.2d In-conversation filter (hidden by default)

The message filter (X1 phase 3, `#chat-filter-bar` +
`static/chat/filter-bar.js`) is **discreet chrome**: the bar is hidden
by default and revealed on demand —

- the header loupe button (`#chat-filter-toggle`, `aria-expanded` /
  `aria-controls="chat-filter-bar"`, highlighted while open) toggles
  it;
- the `/` shortcut (when focus is not in a text field and the
  Discussion view is visible) reveals it and focuses the input.

It hides again — clearing the query so no dimmed bubbles survive a
hidden bar — via the header button, **Esc** in the input, or a session
switch. While open: the query input, the live match count, previous /
next match navigation, the **Search full history** button (server-side
BM25-style search beyond the client `HISTORY_CAP`, merged into the
store), and the **×** button (clears the query, keeps the bar open).
Matching dims non-matching bubbles without destroying the DOM (the
streaming re-render path stays intact). The bar's author `display:
flex` rule beats the UA `[hidden]` rule, so `#chat-filter-bar[hidden]`
has its own `style.css` entry (AGENTS.md §8 item 3).

### 4.2e Todo surfaces (`todo_write`, consolidated plan P1-8 phase 4)

The per-session `todo_write` checklist (the model's working plan) gets
two read surfaces, both hydrated from the in-memory `TodoStore` the
agent writes:

- **The header popover** (`#chat-todo-btn` + `#chat-todo-pop`,
  `static/chat/todo-strip.js`): a checklist icon button in the chat
  header opens a fixed popover with the session's current list — the
  always-available answer to "where is my todo", independent of scroll
  position and store state. The icon turns accent-colored
  (`.has-items`) whenever the session carries a list, and a small
  accent badge on the button shows the progress (`done/total`, e.g.
  `1/3`), hidden when the session has no list. The popover
  hydrates on `nagent:session-switch` / shell mount via
  `GET /v1/chat/session/:sid/todos` (the store snapshot; an empty
  store — server restart — yields empty items, never an error) and
  refreshes live on every `todo_write` tool result through the
  `nagent:todo-updated` event. Rows: ✓ completed struck through,
  ▶ the single `in_progress`, · pending.
- **Inline checklist cards** (the `TodoCard` component in
  `static/chat-messages-view.js`, the weather-card precedent): every
  `todo_write` tool result renders a compact checklist card inside its
  assistant bubble, computed declaratively from the record's
  `tool_results` — so the cards survive a reload like the rest of the
  trace, and scrolling history shows the phasing evolution.

**Restart resilience**: the in-memory store is empty after a server
restart; when the endpoint yields nothing, the popover falls back to
the last persisted `todo_write` result in the session history
(`tool_results`), so the list keeps showing until the model writes a
new one.

An earlier iteration also floated a persistent strip above the composer
and pinned strip + composer in one attached card; both were removed —
the strip's expand/collapse and pinned-card treatments proved fiddly
and visually noisy, and the popover + inline cards carry the same
information with one render path each. The composer keeps its own card
(`#chat-form`), the queued-messages outbox its own inset card.

The endpoint carries the same `(user, session)` binding check as the
other session routes (`touch_and_verify`: 403 for a foreign or unknown
sid) and is covered by `tests/todos_e2e.rs` (round trip, foreign
session, unauthenticated).

### 4.3 Chat settings drawer (`#chat-sheet`)

The Discussion view's speech controls live in **one** right-hand
drawer, opened by the sliders button of the chat header
(`#chat-settings-btn`, `.chat-icon-btn`). Before the drawer these
controls were printed twice in the same view — a permanent
`.chat-audio` bar above the conversation plus a second copy inside the
`Advanced` disclosure — so the view carried two pickers for one choice
and the conversation lost the vertical space.

- **Lifecycle**: the controller is
  `crates/nagent-server/src/static/chat-settings-sheet.js`
  (the `drawers` export, the controller shared with the documents
  drawer — §4.2b). The shell and
  the panel stay mounted; `data-open="true"` on `#chat-sheet` drives
  both the slide-in (`transform` on `.chat-sheet__panel`) and the scrim
  fade, so closing mid-open retracts from wherever the transition got
  to. Esc and a scrim click close it; Tab is trapped inside the panel
  (it is `role="dialog" aria-modal="true"`); focus returns to the
  trigger on close; leaving Discussion closes it without restoring
  focus. The trigger carries `aria-expanded` / `aria-controls`.
- **Feature gates**: `applyFeatureGates()` in `chat.js` hides the
  trigger only when the server reports **both** `features.stt = false`
  and `features.tts = false` — a TTS-only server keeps the drawer for
  the read-aloud section alone. The language section keeps the
  `.chat-audio` class exactly because the existing STT gate hides that
  one block, leaving the TTS section visible.
- **Speech recognition section** (`.chat-audio`, inside the drawer):
  - `#chat-lang-select`: same values as the Transcript picker,
    preselected from the browser locale on first load
    (`lang-preselect.js` via `chat/location.js::bootLocationUi`).
  - `#chat-translate-check`: same semantics as the Transcript checkbox.
  - `#chat-backend-info`: backend info chip.
- **Read aloud section**:
  - `#chat-tts-check` / `#chat-tts-label` (hidden when the server
    reports `features.tts = false`): toggles read-aloud. Created lazily
    from a user gesture to satisfy the browser's autoplay policy.
    `applyFeatureGates()` keeps the label and `#chat-tts-settings`
    hidden when the runtime flag is off, so an operator whose voice
    service runs with `[tts].enabled = false` never sees a "Read aloud"
    surface at all.
  - `#chat-tts-settings` (hidden when read-aloud is off):
    - `#chat-tts-voice-en` and `#chat-tts-voice-fr` populated
      dynamically from `GET /v1/audio/voices` (only installed voices).
    - `#chat-tts-speed` slider labelled `0.5x…1.5x`. Piper's
      `length_scale` is inverted (smaller = faster); the displayed value
      is the human-facing multiplier and the wire value is the inverse
      mapping computed in `chat.js`.
    - `#chat-tts-autoplay` (default checked): auto-play next response.
    - `#chat-tts-stop-on-send` (default checked): cut off the previous
      reply's audio when a new turn starts.
    - `#chat-tts-test`: synthesises a fixed sample phrase and plays it
      through the same Web Audio queue the LLM replies use, without
      involving the LLM proxy.
- **Ids are unchanged on purpose**: `chat.js` (audio capture wiring, TTS
  boot), `chat/tts.js`, `chat/location.js` and `lang-preselect.js` all
  resolve these nodes by id, so only their position in the DOM moved.
  `static_assets.rs::chat_settings_live_in_one_drawer_not_a_duplicated_bar`
  pins both facts: every id appears exactly once and inside the drawer.
- **One dropdown per field**: the `<select>` elements inside the drawer
  are re-hosted by the shared combo enhancer (`mountCombo` in
  `vue-components.js`), which moves each select inside a `.combo` span
  and sets `hidden` on it — the `.combo-btn` is the visible control.
  The drawer's CSS therefore styles `.chat-sheet__field .combo` and
  carries a `.chat-sheet__field select[hidden] { display: none }` guard;
  without it the raw native select paints underneath the combo and the
  drawer shows two language pickers.
  `static_assets.rs::combo_rehosted_select_never_paints_a_second_dropdown`
  guards that rule.
- `#chat-record-btn` (SVG mic/stop icons, title
  `Start voice recording (Ctrl+Shift+D)`) stays in the composer.

### 4.4 Integrations — Settings-only surface

The chat-side integrations section (`#chat-integrations`) and its
environment drawer (`#chat-env`, opened by `#chat-env-btn`) were
removed from the Discussion view: the header button duplicated
Settings → Integrations and pulled credential management into the
conversation. Everything now lives in Settings → Integrations
(§4.4a) — the service list, the Configure / Edit buttons and the
per-field editor modal (`static/integrations.js`, opened from the
settings list through the `integrations` module export). The modal
PUTs the values to `PUT /api/integrations/:id/credentials`
(CSRF-protected) and issues `DELETE` for Remove; `password` fields
render as `<input type="password">` and are never displayed back.

When `feature("llm") === false` (LLM proxy not wired on this server)
the chat header is hidden and `#chat-disabled-notice` is shown instead
(`disabledNoticeEl` / `loadModels` in `chat.js`), so the picker never
offers an unusable list. A reachable upstream that returns no models
still keeps the picker visible — the server falls back to
`[default_model]`.

### 4.4a Settings tab (`<main id="view-settings">`)

Top-level view reachable via the gear-icon `<button
role="tab" id="mode-settings-btn">` in `#mode-toggle` (Transcript
and Discussion stay text-only — the Settings tab is the only one
with an icon, to minimise diff on the working tabs). Owns every
per-user preference migrated to the server-side `user_preferences`
row. The tab is its own `<main id="view-settings" hidden>`
sibling of `#view-transcript` / `#view-discussion`; the existing
`modechange` event already supports a third value (`"settings"`),
so no event-bus change was needed.

Each section, in vertical rhythm with the rest of the UI
(`border-bottom: 1px solid var(--border)` dividers):

- **Privacy & context** (`#settings-privacy`):
  - `#chat-reply-language` — the same picker that used to live in
    the Advanced disclosure. Drives the LLM reply language
    (server-side system-block injection, gated by
    `LLM_ALLOW_USER_REPLY_LANGUAGE`) and the TTS voice choice
    (`chat.js::resolveTtsVoice` reads from this preference, not
    from the STT picker). "Auto" maps to wire-level `null`.
  - `#chat-timezone-toggle` + `#chat-timezone-status` — opt-in for
    forwarding the browser's IANA timezone to the LLM context.
  - `#chat-location-advanced` (hidden until a position is cached):
    `#chat-location-toggle` (include my location in LLM context),
    `#chat-location-refresh` / `#chat-location-forget`,
    `#chat-location-status` (compact "captured Xs ago" status line).
  - `#chat-memory-toggle` — opt-in for the long-term memory
    subsystem (per-user encrypted triple store + per-project learned
    memory). `#chat-memory-browser-link` opens the full browser
    (Settings → Memory); the small list that used to live here was
    removed so the browser is the only memory-list owner (plan
    `1797586592010`, X5).
- **Memory** (`#settings-memory`, plan `1797586592010` X5 browser):
  two tabs — **Personal** (`#memory-panel-personal`) and
  **Projects** (`#memory-panel-projects`) — over the encrypted
  memory stores:
  - metadata-only list with deterministic pagination + a bounded
    search box per tab (the server decrypts a capped candidate set
    for BM25; the list never carries plaintext);
  - the Projects tab adds a project selector
    (`#memory-project-select`, from `GET /api/project-memories/projects`),
    a kind filter (incl. `digest`), an automatic/manual origin badge,
    a source-session link (or an unavailable marker), **Regenerate**
    (digest detail → `POST /v1/chat/session/:sid/digest`), **Start
    handoff session** (mints an empty session, attaches the source
    sandbox, switches to it — the new session receives the latest
    other-session digest on its first turn) and **Export Markdown**
    (`GET /api/project-memories/export`, credential entries replaced
    with `<redacted>`);
  - opening a row reveals its plaintext through the explicit
    detail endpoint (credential-like content refuses with a safe
    error); the detail panel offers edit (optimistic
    `expected_revision` — a stale edit surfaces a reload message),
    confirmed Forget, and the digest actions above;
  - logic lives in `static/settings-memory.js` + the pure,
    Deno-tested `static/settings-memory-core.js`
    (`scripts/verify-memory-browser.ts`); memory text renders via
    `textContent` only (no `innerHTML`).
  Session rows also gained a **Summarize session** action (the
  document icon next to Archive/Delete) that calls the same digest
  route.
- **LLM** (`#settings-llm`):
  - `#chat-system` textarea — free-form additional instructions
    appended to the server's default system prompt (env
    `LLM_SYSTEM_PROMPT` / TOML `[llm].system_prompt`). Persisted to
    `user_preferences.additional_instructions` via the
    `additional_instructions` field on `PutPreferencesBody`. The
    request-build code (`chat.js::streamReply`) reads `systemEl.value`
    synchronously on every turn — keeping the `id` identical to the
    previous Advanced disclosure meant no chat.js selector change.
  - `#chat-temperature` number input (`0…2`, step `0.1`, UI
    default `0.8`). Persisted to `user_preferences.temperature`
    via the `temperature` field on `PutPreferencesBody`. Empty
    input collapses to wire-level `null` so the LLM proxy falls
    back to the upstream model default sampling.
  - **Subtask model** select (Settings → LLM, `v-model="subtaskModel"`
    in `static/settings-llm.js`). Lists the caller's model catalog
    (`llm_model_groups`) plus an "Inherit" entry; persisted to
    `user_preferences.subtask_model` via the `subtask_model` field
    on `PutPreferencesBody` (localStorage mirror
    `nagent.chat.subtaskModel`). Drives tier 2 of the `task_spawn`
    model ladder (tool argument > this preference >
    `[llm].subtask_model` > parent model); validated at spawn time
    against the instance allowlist and the resolvable upstream —
    the preferences endpoint stores the string as-is because it
    holds no LLM state.
  - `#settings-llm-reset` — "Reset to defaults" button. Restores
    the LLM inputs (system, temperature, subtask model) to their
    UI baseline and writes `null` on
    the wire for `additional_instructions` so the server keeps
    SQL `NULL`.
  - **Export / Import settings** (`#settings-export-btn` /
    `#settings-import-btn` + hidden `#settings-import-file`,
    status line `#settings-io-status`; logic in
    `static/settings-io.js` + the pure, Deno-tested
    `static/settings-io-core.js`):
    - **Export** is **password-gated**: clicking the button opens
      `#settings-export-dialog`, which warns that the file contains
      integration credentials in clear text and asks for the account
      password. The password is POSTed to
      `POST /api/me/settings/export` (CSRF-protected, same argon2 +
      rate-limiter posture as login); a wrong password answers a
      generic 401 and is never echoed or logged. On success the
      server returns the preferences (incl. the privacy toggles) and
      every saved integration field **decrypted from the vault** —
      the target instance has a different credentials key, so this is
      the only way to migrate integrations — plus the blueprints and
      tasks; the browser merges in the allow-listed `nagent.chat.*`
      localStorage mirrors and downloads
      `nagent-settings-<yyyymmdd-hhmm>.json`. Payload:
      `{app, kind: "nagent-settings-export", version: 3,
      exported_at, preferences, integrations, localStorage,
      blueprints, tasks}`. The localStorage allow-list
      (`settings-io-core.js::ALLOWED_LS_KEYS`) still excludes the
      precise-location cache, the server session id, sessions and
      histories. On `auth.enabled = false` builds (no vault, no
      password) the button falls back to a local-only export
      (integrations section empty).
    - **Import** parses + validates the file (`kind` / `version`
      check, localStorage keys filtered against the same
      allow-list, blueprint/task names re-validated against the
      `/name` slug contract, graphs capped at `max_graph_bytes`,
      integration service/field keys
      validated against a slug regex and length-capped), gates on an
      in-app confirmation dialog (the `confirm-dialog` component in
      `vue-components.js`) summarising
      what will be overwritten (with an explicit credentials warning
      when integrations are present), then writes the localStorage
      mirrors, PUTs the
      preferences through `saveToServer`, restores each integration
      via `PUT /api/integrations/:id/credentials` (re-encrypted
      into this instance's vault), upserts each blueprint
      (`POST /api/blueprints`, on `409` → `PUT /api/blueprints/:name`)
      then each task (`POST /api/tasks`, on `409` →
      `PUT /api/tasks/:name`; blueprints first because a task
      references its blueprint by name),
      repaints the Settings inputs, and reports counts in the
      status line. This is the supported path for migrating
      settings — including credentials — between two nagent
      instances. Version 2 export files (with a `prompts` section)
      are refused: the saved-prompts system was removed.

Header also hosts the **Agents banner** (`#chat-agents-banner`,
moved here from the old Advanced disclosure): shown when the
server advertises tools, naming the agents the model can call.

- **Integrations** (`#settings-integrations`): the per-user
  service cards (`#settings-integrations-list`), populated by
  `settings-integrations.js` (the editor modal itself lives in
  `integrations.js`).
- **MCP** (`#settings-mcp`, plan 1796030114001): per-user remote MCP
  servers. URL-first add form (`#mcp-server-add-form` — paste e.g.
  `https://mcp.shortcut.com/mcp`, press "Add server"; the name is
  derived from the host when left empty, auth/token/allowlist under
  "Advanced"). `auth = "oauth"` stores the row and immediately
  redirects the browser through `/api/auth/mcp/:name/start` (RFC 9728
  discovery + RFC 7591 DCR + PKCE); the callback lands on
  `/?mcp_connected=<name>` and shows a banner. When a probe answers
  401 the form auto-suggests OAuth or a pasted bearer token. New
  servers are saved **enabled** by default (the "Enabled" checkbox is
  on — MCP is active out of the box). Rows (`#settings-mcp-servers-list`)
  with Enable/Disable (PUT `enabled`, re-registers or unregisters the
  `mcp_<name>_*` agents), List-tools (probe — works while disabled),
  Connect / Reconnect OAuth, and Remove actions. All handlers live
  in `settings-mcp.js` as document-level delegation because the
  section is cloned from `#app-shell-template` after the `/api/me`
  probe.
- **Skills** (`#settings-skills`, plan 1796053196518): per-user skills
  — named markdown instruction bundles. Add form (`#skill-form`: slug
  name, one-line description, markdown body up to 32 KiB with live
  in-place syntax highlighting — a `<pre>` overlay behind the
  transparent textarea, rendered with the vendored highlight.js
  `markdown` grammar and scroll-synced, enabled checkbox) backed by
  `POST /api/skills`; rows
  (`#settings-skills-list`) with Enable/Disable (PUT `enabled`), Edit
  (fills the form, PUT on save — rename allowed), Delete (confirm,
  `DELETE /api/skills/:name`). All mutations CSRF-protected; cross-user
  access is a 404. The nav entry hides itself when `GET /api/features`
  reports `skills: false` (subsystem killed by `SKILLS_ENABLED=false`
  or `LLM_ALLOW_USER_SKILLS=false`). Logic in `static/skills.js`.
- **Tools** (`#settings-tools`, plan 1796470390095): the permanent
  tool-permission grants — `GET /api/tool-permissions` rows (tool name,
  granted-at) with a per-row Revoke (`DELETE
  /api/tool-permissions/:tool_name`). Hidden for anonymous users;
  mounts nothing when the operator kill-switch
  `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false` is set. Logic in
  `static/settings-tools.js`.
- **Notifications** (`#settings-notifications`, consolidated plan §3.1
  L1): the browser-notification toggle for the reminders / timers of
  §4.2c. Enabling it calls `Notification.requestPermission()` (the
  browser only honours the prompt from a user gesture, which is why the
  settings pane is the place that asks); the pane shows the current
  permission state and a denied-state hint. The toggle persists to
  localStorage (`nagent.notifications.enabled`) — it is a device-level
  browser permission, not a server preference. The section is hidden
  when `/api/features` reports `reminders: false` (same filtering as
  the Skills section). Logic in `static/settings-notifications.js`.

Persistence: every input persists to `user_preferences` via
`PUT /api/me/preferences` (CSRF-protected, atomic full-row
replace of all five fields: location, timezone, reply_language,
additional_instructions, temperature). The localStorage mirrors
under `nagent.chat.*` (`nagent.chat.locationEnabled`,
`nagent.chat.timezoneEnabled`, `nagent.chat.replyLanguage`,
`nagent.chat.system`, `nagent.chat.temperature`) are written by
`savePreferencesToServer` first so a slow PUT never blocks the UI;
they are the source of truth for the synchronous request-build
path on anonymous / `auth.enabled = false` servers where the DB
row does not exist. `loadPreferencesFromServer()` re-hydrates
both the localStorage mirror and the Settings tab inputs on boot
so a fresh device login picks up the server-side choice instead of
falling back to defaults.

### 4.5 Chat input form

- `#chat-input` textarea with the following shortcuts
  (`title` attribute documents them):
  - **Enter**: send the message.
  - **Ctrl+Enter / Shift+Enter**: insert a newline.
  - **Ctrl+Shift+D**: toggle voice recording.
  - **`/`**: opens the task autocomplete (see §1.4); selecting a `/name`
    opens the referenced blueprint's run view prefilled with the task's
    stored params — it does not fill the composer.
  - **`@`**: opens the mention menu (see below).
- **@-mention context injection** (consolidated plan §2.1 H2): typing
  `@` opens a picker over five mention kinds — `@file:<path>`,
  `@folder:<path>`, `@url:<link>`, `@diff`, `@doc:<id>` — and
  selecting a kind inserts its token so the user types the path / URL /
  document id after it (Arrow keys + Enter/Tab navigate, Esc closes;
  the menu never re-opens while the token argument is being typed).
  Every parsed mention renders as a removable chip strip above the
  input (`chat/mentions-core.js` parser, chip UI in the
  `chat-composer-view.js` template); the × removes the token from the
  text. Mentions are resolved **server-side at send time** by the
  `llm/proxy/mentions.rs` stage of `POST /v1/chat/completions` (after
  sandbox resolution): `@file:`/`@folder:` read through the attached
  sandbox root (canonicalized confinement, symlink-escape rejection,
  256 KiB per-file / 20-file / depth-3 folder caps, binary sniff),
  `@url:` fetches through the shared egress client (SSRF pre-flight
  blocks loopback/private; v1 HTML→text strip), `@diff` renders the
  session's chat-worktree diff (or the sandbox's single-repo
  working-tree diff) as a capped unified patch, `@doc:` reads an
  uploaded document through the ownership-checked document source. The
  content is injected as one ephemeral `<user-mentions>` system block
  — fenced per mention, attribute values XML-escaped, fence-closing
  tags inside content neutralized, an explicit "DATA, not
  instructions" header, and an `error="…"` note instead of a failed
  turn when a mention cannot resolve (max 8 per turn). The token stays
  in the user message (transparency); the block is never persisted.
  Verified by `scripts/verify-chat-mentions.ts` (parser parity with
  the Rust unit tests) and `tests/mentions_e2e.rs`.
- **Reasoning level** (plan `1797532119304` §7/§4.8): no separate
  composer select anymore — each reasoning-capable row of the model
  picker carries a chevron that opens a per-model level submenu
  (Off / Auto / Low / Medium / High, filtered to the levels the
  capability hint knows for that model; the `[llm].reasoning_default`
  level carries a « default » badge). The choice is persisted per
  model (`nagent.chat.reasoningLevel.<fullId>`, legacy global key
  `nagent.chat.reasoningLevel` still read as the fallback,
  `chat/reasoning-prefs.js`); every turn sends the selected model's
  level as `reasoning.level` unless Auto, and the proxy maps it onto
  the provider's own knob (see §4.6.6). Models with no known
  reasoning support get no chevron.
- **Session mode (Plan/Apply)** — lives in the **chat header** (icon
  dropdown next to the sandbox / worktree icons, see §1.4b), not in
  the composer row: the composer stays about sending. **Every session
  starts in Apply**; Plan is a per-session choice
  (`nagent.chat.planModeBySession` map keyed by session id,
  `chat/plan-mode.js`, re-anchored on every active-session change via
  `setActiveId`). While Plan is on, every turn sends `plan_mode:
  true`; the proxy strips the key before the upstream, filters the
  tool surface to `PLAN_MODE_TOOLS` (`local_read_file`, `local_grep`,
  `local_find`, `local_list_files`, `web_fetch`, `memory_recall`,
  `memory_list`), injects a system block telling the model to produce
  a plan with verification steps, and the tool loop rejects any
  dispatched call outside the read-only set with a tool error.
  Switching **Plan → Apply** re-enables writes and asks for
  confirmation first (`nagentConfirm`); switching back to Plan is
  unconfirmed. The header menu closes on outside click and Escape.
- `#chat-location-pill`: the single location affordance in the
  composer action row, right after the model picker. First click
  calls `navigator.geolocation.getCurrentPosition` (opt-in); once a
  position is cached the pill is an icon-only button whose hover
  tooltip (`data-tip`) carries the accuracy / age / last-updated
  detail, and the click opens the Settings-tab Privacy controls
  (see §4.4a). Hidden outright when `window.isSecureContext === false`
  (e.g. plain-HTTP LAN deploy). The old footer `#chat-location-share`
  button was removed — the pill replaces it.
- `#chat-record-btn` (mic toggle): shared `AudioCapture` instance
  routed to chat. The mic closes (`audioCapture.stop()`) as soon as
  the FinalTranscript triggers the LLM request; the user can re-click
  Record to send a follow-up.
- `#chat-send`: SVG send icon, submits the form.
- `#chat-stop` (hidden by default): stops an in-flight LLM stream via
  `AbortController`.
- **Mid-turn outbox editing** (plan 1797985400000 Q1): messages
  queued mid-turn (`#chat-outbox`, `chat/queue.js`) render with a ✎
  **edit** button next to the ✕ remove. Clicking it swaps the item for
  an inline textarea (draft held in a per-item reactive map,
  autofocus + caret at end): Enter or ✓ saves (trimmed, non-empty),
  Esc or ✕ cancels. The drain loop **waits while any item is editing**
  (`isEditing` gate in `waitForIdle`), so nothing is sent before it is
  edited and queue order is preserved; the save replaces the text
  in place (position kept). If the drain already shifted the item
  between click and save (turn went idle), the save is a no-op with an
  "already sent" toast — no silent loss, no re-queue. The pure state
  moves live in `chat/outbox-core.js` (no Vue/store), verified by
  `scripts/verify-chat-queue.ts`.

### 4.6 Assistant message rendering

Every assistant turn in `#chat-messages` follows the same rendering
contract, regardless of which model, tools, or widgets are involved.
Since the chat turn timeline UI (consolidated plan
`1797354386849`), an assistant turn renders as an **ordered timeline
of blocks** — the turn's text rounds and tool calls stay interleaved
in arrival order instead of being folded into a collapsed footer and
a reasoning pill:

```
┌ assistant turn ─────────────────────────────┐
│ ▾ Thought for 3s         (collapsible pill, │  ← only delta.reasoning
│   live last-line label)                     │
│                                             │
│ Je relis le plan…                           │  ← text block, markdown,
│                                             │     always visible
│ ┌─ tool card ────────────────────────────┐  │
│ │ 🔍 local_read_file   0.2s   path…   ›  │  │  ← inline card: icon, name,
│ │   (body collapsed: args + result)      │  │     caption, status, duration
│ └────────────────────────────────────────┘  │
│ ┌─ tool card ────────────────────────────┐  │
│ │ 🛠 local_grep          3.7s   pattern…│  │
│ └────────────────────────────────────────┘  │
│ …                                           │
│ Final answer markdown…                      │
│                              🔊  ← replay   │
│ [ 🛠 N tools ▾ ]     ← collapse-all chip    │
└─────────────────────────────────────────────┘
```

The blocks live in a `.turn-blocks` container (subtle left rail,
column layout). Text rounds render as `.turn-block--text` markdown
blocks; every tool call is its own inline `ToolCard` at its arrival
position; the approval card, weather card, todo card and story
preview keep their slot rules (§4.6.3, §4.7) inside the same
container. A slim `🛠 N tools ▾` chip heads the container and
collapse/expands every tool card body at once (default: headers
visible, bodies collapsed).

**Persistence & reload parity**: the server persists the turn as an
ordered `chat_message_blocks` timeline (migration `0004`:
`reasoning` / `text` / `tool` blocks, `tool` payloads carrying the
`tool_call_id` that joins the session's `tool_events` rows). The
messages endpoint returns them per assistant message (`blocks`), and
the view renders the same block order the live stream showed. Rows
persisted before migration `0004` carry no `blocks` — the view falls
back to the legacy render (reasoning pill + prose + collapsed tools
footer) for them, so old sessions never regress.

**SSE contract**: streamed content/reasoning deltas keep painting
incrementally, and each round boundary additionally emits an
`event: round` frame (`{"index": n, "kind": "text"|"reasoning",
"text": "…"}`, 1-based `index` matching the `round` field the
`tool_call` frames carry). The live bubble commits each text block
from its `round` frame, so the strings rendered live and the strings
persisted are the same by construction. Old clients ignore the
unknown event name.

#### 4.6.1 Loading state

- While the response is streaming, the assistant bubble shows a
  `chat-loader` (three bouncing dots, `role="status"`,
  `aria-label="Loading response"`) as the first block of the
  `.turn-blocks` container, in place of the prose body.
- The loader is appended via `appendChild` (not `innerHTML =`) so the
  per-bubble replay button that `appendBubble` already attached is
  not destroyed when the loader is later removed.
- On the first SSE delta the loader is removed and the prose body
  starts accumulating into the first `.turn-block--text`. If the LLM
  emits a `tool_call` first, the current text block is closed and the
  tool card takes its place in the timeline.

#### 4.6.2 Tool cards (when tools were used)

- **Position**: every tool call is its own inline `ToolCard` at its
  arrival position in the `.turn-blocks` timeline — interleaved with
  the text blocks of the rounds around it — not one collapsed footer
  below the prose. A slim `🛠 N tools ▾` chip heads the container
  with the live count and collapses / expands every card body at
  once.
- **Disclosure**: card bodies are collapsed by default (headers
  always visible: icon, mono name, duration chip, humanized caption,
  status mark, chevron). Clicking a header expands that card; the
  chip toggles all of them.
- **Status visuals**: `pending` = spinner + header shimmer;
  `approved` / `approved-always` / `approved-permanent` = ✓ green;
  `errored` = ✗ red border with the error excerpt in the body;
  `denied` / `dropped` / `cancelled` = dimmed; `needs-approval` =
  amber border (the approval card mounts inline at the tool's
  position, §4.6.3).
- **Per-card layout**: header `<icon> <name> <duration> <caption>` —
  the caption is the human-readable one-liner produced by
  `describeTool` (chat/tools.js), which covers the local-fs tools
  (path + line window for `local_read_file`, grep pattern, joined
  argv for `local_exec`, glob/pattern for `local_find_file` /
  `local_list_files`), `github_*`, `web_fetch` (URL), `search_tools`
  and the rest. The body carries the args JSON behind a nested
  `<details>` and a capped result preview (~2 KB / 40 lines) with a
  "Show more" toggle; `content_full` stays server-side
  (`chat_tool_events`) and is never rendered (AGENTS.md §6).
- **Quick actions (N13 / N3)**: `resolveToolBubble` appends a
  `.chat-tool-quick-actions` row at the bottom of each resolved card
  (chat/tools.js `renderQuickActions`, rebuilt on every re-render so
  the row never duplicates): failed tools get **Copy error** +
  **Retry** — Retry (N3) pre-fills `#chat-input` with the error
  excerpt (≤ 500 chars) and the original args as editable JSON, then
  focuses the composer and switches to Discussion (the args are not
  persisted server-side, so the composer is the retry surface);
  `github_*` tools get **Open in GitHub** (owner / repo from the args
  when present, github.com otherwise), `query_metrics` gets **Copy
  PromQL**, and `local_exec` gets **Copy command** (joined argv).
- **Implementation**: the live path mounts the Vue `ToolCard`
  component (vue-components.js) via `mountToolCard` into a
  `.chat-tool-card-host` div that `appendToolBubble`
  (chat/tools.js) appends to `.turn-blocks` on each `tool_call`
  event; `resolveToolBubble` updates it in place through the host's
  `_view`. The reload path renders the same component from the
  persisted blocks (`toolCardFor` in chat-messages-view.js joins the
  block's `tool_call_id` against the message's tool entries), so
  live and reload cannot drift. Rows persisted before migration
  `0043` carry no blocks and keep the legacy collapsed
  `ToolsFooter` + `ToolEntry` render.
- **Per-entry layout**: `<icon> <name> <duration> <caption>` — the
  caption is a human-readable one-liner produced by
  `describeTool` (chat.js). `get_datetime` shows the local
  timestamp; `caldav_list_events` shows the date range and count;
  `web_fetch` shows the URL; `wikipedia` shows the query; etc.
  `<duration>` is the `duration_ms` carried by the `tool_result`
  SSE frame, rendered by `formatToolDuration`; it is absent when
  the call never ran (denied, blocked, unknown tool). The args
  JSON lives behind a nested
  `<details class="chat-tool-args">` toggle and the payload is the
  `<pre class="chat-tool-result">` body, so the user sees a clean
  line by default and dives into the arguments on demand.
- **Implementation**: the footer is a
  `<details class="chat-message__tools-summary">` lazily created
  by `ensureToolsFooter` (chat/tools.js); its body is a
  `<div class="chat-message__tools-list">`. Each entry is the Vue
  `ToolEntry` component mounted per `tool_call` SSE event into a
  `<div class="chat-tool-entry-host">` by `mountToolEntry`
  (vue-components.js), then updated in place by
  `resolveToolBubble` through the host's `_view`. Live and
  reloaded sessions therefore share one template: the same
  component renders the entries restored from history by
  `toolEntries` (chat-messages-view.js), so the two paths cannot
  drift again. The footer survives the
  per-tick `innerHTML = ""` reset in `applyMarkdown` via the
  bubble's `_toolsFooterEl` tracker (mirroring `_weatherCards`).
- **Visibility during tool runs**: while a tool call is in flight,
  the assistant prose body is hidden via the
  `chat-message--tool-pending` class on the bubble. The CSS for
  that class exempts the tools footer, the weather card, and the
  approval card so progress and the approval buttons stay
  visible (style.css:~1700). Both the `finally` block in
  `streamReply` and `resolveToolBubble` drop the class on
  success **and** on tool error so the prose becomes visible
  regardless of which tool ran.
- **Deny with reason**: clicking `✕ Refuser` on the
  inline approval card opens a
  small popover anchored to the button with three radio choices
  (`Données sensibles` / `Mauvais moment` / `Demander autrement`)
  plus a free-text input (max 500 chars) and `Confirmer le refus` /
  `Annuler` buttons; Escape and outside-click cancel. The chosen
  reason is sent to the server inside the deny sentinel
  (`[DENY:<tool_call_id>|<reason>]`, control chars stripped and
  truncated to 500 chars on both client and server) and is
  appended to the synthetic denial `tool_result` the LLM receives
  on the next round (`"Utilisateur a refusé l'opération. Raison :
  …"`), so the model can adapt its follow-up. With no reason
  selected the plain `[DENY:<id>]` sentinel and the historical
   one-line denial are emitted unchanged. The decided card shows
   `✕ Action refusée — <reason truncated to ~80 chars>`.
- **Dropped-sibling warning (N5 / P0-1)**: when a round parks on its
  first gated call, the sibling tool calls it never dispatched are
  surfaced rather than dropped silently. The approval card carries a
  `chat-approval-card__dropped` line — "N sibling tool calls were
  dropped because this round paused for approval: …" — built from the
  `needs_approval` frame's `prompt.dropped` list, and on reload each
  sibling re-renders as a tool entry in the `dropped` state from the
  persisted `chat_tool_events.decision` row (the baseline migration).

#### 4.6.3 Widget inset

- **Position**: the widget slot is a *sibling* of the tool entry
  `<div class="chat-tool-entry-host">`, NOT a child of it.
  Putting the card inside the `<details>` made it disappear the
  moment the user collapsed the tool summary (the card was the
  visible answer — losing it with the trace defeated the point of
  the widget). The card now sits as a direct child of the assistant
  bubble, immediately after the `<details>`, so the visual stack
  reads: tool trace → weather card → prose body. The hint inserted
  by `finalizeAssistantForToolResult` ("🌤️ Détails ci-dessous.")
  is positioned directly before the card so the contracted view
  reads: tool trace → hint → card → 🔊.
- **Presence**: the slot is shown only when the tool that resolved
  advertises a widget renderer (see §4.7). For tools without a
  renderer the slot is empty and the prose body sits directly below
  the tools row.
- **Idempotency**: `renderWeatherWidget` (chat.js) walks the
  bubble's tracked `_weatherCards` array and removes the
  previously-rendered card before inserting the new one, so a
  session re-hydration racing the live stream never produces two
  cards for the same tool call.
- **Re-mount across markdown re-renders**: the card is a direct
  child of the assistant bubble, so `applyMarkdown`'s per-tick
  `innerHTML = ""` reset wipes it along with the prose. The bubble
  carries a parallel `_weatherCards` array (mirroring
  `_toolUsageEls`) that `applyMarkdown` re-mounts after every
  render — order matches the order the cards were inserted, with
  each card placed immediately before the replay button so it
  stays the last visible element.
- **Weather replace**: on `get_weather` success with non-trivial
  prose, `finalizeAssistantForToolResult` adds the
  `chat-message--weather-replaced` class to the assistant bubble.
  This class is the canonical CSS hook for the "card-as-answer"
  layout — the prose is reduced to the italic hint "🌤️ Détails
  ci-dessous." (inserted directly before the card) while the tool
  trace and the weather card stay visible. Short replies
  (≤ 120 chars, single line) are kept verbatim and the class is not
  applied.

#### 4.6.6 Finalised state — Widget-only bubble

- When the assistant's prose has been replaced by a renderable
  widget (today: only the weather card via
  `finalizeAssistantForToolResult`), the bubble gets the
  `chat-message--widget-only` class alongside the historical
  `chat-message--weather-replaced`. The new class is
  renderable-tool-agnostic so future widgets get the same
  treatment automatically.
- **🔊 suppressed** (Decision C from the tool-footer plan): CSS at
  style.css hides the per-bubble `.chat-message-replay` button on
  widget-only bubbles — there is no prose to speak, the button
  would otherwise sit on top of a 4-word italic stub. The class
  is only added by `finalizeAssistantForToolResult`, which runs
  after `chat-message--streaming` has been removed, so the
  streaming-state CSS gate already lifted.
- The class is renderable-tool-agnostic; once a second widget is
  added (future plan), no CSS or JS change is needed — the
  `finalizeAssistantForToolResult` helper picks up the new
  widget and applies the same class.

#### 4.6.4 Prose body

- The LLM reply is processed by a Markdown pipeline
  (`renderMarkdown` in `chat.js`):
  0. `normalizeMathDelimiters(text)` rewrites the model-friendly
     `[\n … \n]` and `[\frac{…}]` shorthand into the `\[…\]`
     delimiters KaTeX actually recognises (chat.js:193-222). Without
     this pre-pass the model cannot reliably emit display math
     without escaping every backslash.
  1. `marked` parses the accumulated LLM stream into HTML.
  2. `DOMPurify` sanitises the result so a prompt-injection reply
     cannot smuggle `<script>` tags or `onerror=` handlers.
  3. Math delimiters (`$…$`, `$$…$$`) are normalised before parse
     so the model can emit LaTeX without escaping each backslash.
  4. KaTeX `auto-render` is invoked on the rendered DOM with
     `window.renderMathInElement(root, KATEX_RENDER_OPTIONS)` so
     `\frac{5000W}{500W}` becomes a stacked fraction. KaTeX (core +
     `contrib/auto-render` + CSS) is **lazy-loaded**: `renderMathInDom`
     (`vue-components.js`) only triggers `ensureKatex()` from
     `vendor-lazy.js` when the rendered text actually contains math
     delimiters, and re-renders the root once the load settles. Until
     then math shows as raw text (graceful degradation — the same
     fallback a network failure produces).
  5. `decorateSafeLinks` post-processes `<a>` tags so external links
     get `rel="noopener noreferrer"` and `target="_blank"`.
  6. `decorateCodeBlocks` (C8) runs `highlight.js` (vendored
     `vendor/highlight/`, `window.hljs`) over every `<pre><code>`:
     a `language-*` class maps to `hljs.highlightElement`, no class
     falls back to `hljs.highlightAuto`; each `<pre>` also gets a
     hover-revealed `.code-copy-btn` (top-right) that copies the raw
     code text to the clipboard with a 1.4 s check-mark flash.
     highlight.js is lazy-loaded through the same `vendor-lazy.js`
     loader (`ensureHighlight()`, triggered by the first rendered code
     block or by the skills-editor body); each root re-decorates once
     after the load settles, so code blocks show unhighlighted (copy
     button included) until then.
- During the stream the markdown is re-rendered on each accumulated
  delta so links, math, highlighting and code-copy buttons stay
  current; the final render happens once on the full reply. A lazy
  vendor load landing mid-stream is picked up by the next delta (and
  by the one-shot re-decoration/re-render each scheduled root keeps).

#### 4.6.5 Finalised state — TTS replay button

- **Visibility gate (two-tier)**:
  - **CSS** (style.css:1682-1684): while the assistant bubble is
    mid-stream, `chat-message--streaming` hides its
    `.chat-message-replay` button via `display: none`. The class is
    added at `streamReply` start and removed in its `finally`.
  - **JS** (chat.js, `refreshReplayButtonVisibility`):
    on every state change the function walks every assistant
    bubble and toggles `btn.hidden` from BOTH the runtime
    `feature("tts")` flag and the live `__ttsAvailable` probe —
    it does **not** look at streaming, tool-pending, or
    weather-replaced state. Tool-pending bubbles hide the button
    structurally (no `.chat-message-replay` is attached to the
    placeholder), not via class.
  - Net effect: the button is hidden when
    `feature("tts") === false` or while the current bubble is
    actively streaming. The runtime `tts` flag from `/api/features`
    is the authoritative source — there is no UI probe of the voice
    service; when the voice service has `[tts].enabled = false`
    (or is down), every replay button is hidden / the request
    errors surface at click time.
- **Click semantics** (`replayMessage` in `chat.js`):
  - Idle → speak the full sanitised bubble text in one HTTP
    round-trip (no per-sentence streaming).
  - Clicking the *same* playing button → stop playback.
  - Clicking a *different* bubble's button while another is playing
    → stop the previous one, start the new one.
  - The button auto-enables the master `#chat-tts-check` if it was
    off, so a first-time user does not need to open the chat settings
    drawer (§4.3) first.
- Clicking the button re-synthesises the bubble's prose through the
  same Piper-backed audio queue as live replies (see §4.9). The
  button is hidden again if the user starts a new turn while the
  replay is playing (`stopOnSend` semantics).

#### 4.6.6 Reasoning trace (thinking)

- Reasoning-capable models (qwen3.5 with reasoning on, DeepSeek-R1,
  o1/o3, …) stream a separate `delta.reasoning` field in the
  upstream SSE before the visible `delta.content`. The proxy forwards
  it verbatim; `streamReply` accumulates it into
  `accumulatedReasoning` and renders it as a
  `<details class="chat-message__reasoning">` pill at the **top**
  of the assistant bubble (above the markdown prose). The pill is
  fed **only** by the real `delta.reasoning` channel: since the
  turn-timeline UI, inter-tool narration stays a first-class visible
  text block and is never reflowed into the pill (the old
  narration→reasoning reflow is gone, live and persisted — the
  `chat_messages.reasoning` column keeps the trace only, and the
  persisted timeline leads with a `reasoning` block followed by the
  narration `text` blocks in order).
- **Dialect normalization** (Strata / vLLM / SGLang / DeepSeek-style
  OpenAI-compatible servers): the thinking trace sometimes arrives
  under a non-standard delta field — `reasoning_content` (vLLM /
  SGLang / DeepSeek dialects, Strata included) or `thinking`
  (Ollama-native style). The proxy rewrites those onto the OpenAI
  `reasoning` field before forwarding (standard field wins when both
  are present; the alias is dropped), so the client pill, the round
  accumulation and the persisted trace all see one shape. Frames
  without an alias are forwarded byte-for-byte as before.
- **One calm row, not a box.** The pill is a borderless inline row —
  sparkle icon, label, live counter, chevron. It starts collapsed,
  **auto-expands on the first live reasoning delta** so streamed
  thinking is actually visible, and collapses again at `settle()` —
  unless the user enabled *Keep the thinking trace expanded*
  (Chat settings → Reasoning, persisted as
  `nagent.chat.reasoningExpand` via `chat/reasoning-prefs.js`), in
  which case the trace stays open, including on committed bubbles
  (`ReasoningDetails` binds `:open` to the same preference). The DOM
  is built by `crates/nagent-server/src/static/chat/reasoning.js`
  for the live stream and by the `ReasoningDetails` component
  (`vue-components.js`) for committed bubbles; both emit the same
  markup, so the hand-over at stream end neither moves nor restyles
  it.
- **Per-turn effort selector** (plan `1797985400000` R2): the
  composer carries a **Think** select (`#chat-reasoning`, next to
  `#chat-model-wrap`) with Off / Auto / Low / Medium / High,
  persisted per browser (`nagent.chat.reasoningLevel`). Every turn
  sends the choice (unless `Auto`) as `body.reasoning = {"level": …}`;
  the proxy consumes and strips the field and maps it onto the
  provider's own knob, gated on the capability map — built-in
  families plus `[llm].reasoning_models` / `LLM_REASONING_MODELS`
  (models outside both fail open: the parameter is dropped, the
  provider default stands):
  - **OpenAI-compatible family, Ollama included**
    (`reasoning_effort` — the field Ollama documents for its
    `/v1/chat/completions` endpoint as well as OpenAI's own, so
    there is no Ollama-bound `think` knob): the built-in families
    (qwen3/qwen4, deepseek-r1, o1/o3/o4, gpt-5) plus whatever the
    capability map adds; `Off` maps to `"none"` on Ollama and to
    `minimal` on gpt-5 (dropped on the o-series, which always
    reason).
  - **Anthropic** (`thinking`): `{"type": "enabled",
    "budget_tokens": N}` with presets Low 2 048 / Medium 8 192 /
    High 16 384; `max_tokens` is raised above the budget (Anthropic
    requires `max_tokens > budget_tokens`) and `temperature`/`top_p`
    are dropped (forbidden with extended thinking). Claude models
    outside the known extended-thinking families (3.5/2.x) fail open
    like the others. Anthropic `thinking_delta` stream frames are
    translated to `delta.reasoning` on the way back, so the pill
    works unchanged for Anthropic extended thinking. Anthropic
    `signature_delta` frames are display-only in v1 (plan
    `1797985400000` R1): signed thinking blocks are not re-sent on
    follow-up turns yet.
- **Capability feedback** (plan `1797985400000` R1-e): model lists
  carry a per-model `reasoning: {"levels": […]}` hint —
  `GET /v1/models` entries and `llm_model_groups[].models[]` in
  `GET /api/features` (absent when the model sits outside every
  known family). The composer Think select filters its options to
  the selected model's levels (`chat/reasoning-caps.js`, pure
  module verified by `scripts/verify-reasoning-caps.ts`); when the
  saved level is not one the model honours, the level stays
  selected (fail-open is unchanged) but a `!` badge
  (`.chat-reasoning-warn`) explains it will be ignored for this
  turn. Settings → LLM shows the server-side default
  (`[llm].reasoning_default`) and the capability-map source
  (built-in families + `[llm].reasoning_models` entry count) from
  the new `llm_reasoning` features field.
- **Labels** (`reasoning.js`):
  - while the model thinks and no content has arrived:
    `Thinking…` plus the **live** counter (`6s`, `1m 04s`), and the
    sparkle breathes (`data-live="true"`, collapsed under
    `prefers-reduced-motion`). The label follows the latest thought
    line (`lastReasoningLine`, one trimmed line, ≤ 110 chars) so a
    long wait shows what the model is working on.
  - once the first `delta.content` arrives: `settle()` freezes the
    elapsed time and the label becomes `Thought for 9s`. A trace too
    short to be worth saying (< 1s) falls back to a bare `Reasoning`.
- `createLiveReasoningBlock` keeps the body text in a local handle and
  writes the DOM only while the pill is open, so per-token updates cost
  a single `textContent` on the label instead of rebuilding the pill.
  The element is tracked on `bubbleEl._reasoningEl` so `applyMarkdown`'s
  per-tick `innerHTML` reset re-mounts it at the top on every content
  token (`insertBefore(_reasoningEl, firstChild)` — the
  `chat-message--markdown` class lives on the bubble itself, not a
  child, so `querySelector` would never match it).
- While only reasoning is flowing, the stream-status pill shows
  "Reasoning…"; it switches to "Streaming…" on the first content
  token. TTS reads only `delta.content` — the chain-of-thought is
  never spoken aloud.
- During a tool run the reasoning pill stays visible (CSS
  exemption in `.chat-message--tool-pending`) and is force-collapsed
  so it does not dominate the bubble.
- **Persistence**: the tool loop splits a finished turn before
  persisting it (plan `1797985400000`): rounds that ended with a tool
  dispatch are narration — for chat templates without a think channel
  the model writes its thinking in the content channel — and the
  final round is the answer. `content` gets the answer only; the
  narration lands in `chat_messages.reasoning` (the column from
  the baseline migration), so after a reload the bubble renders a collapsed
  reasoning pill plus the clean answer instead of one concatenated
  wall. Reasoning-channel models (a real `delta.reasoning` stream)
  take the same path (plan `1797985400000` R1-c): every round's trace
  is accumulated and concatenated with the narration before the
  write, so the reload pill shows the real thinking, not just the
  narration. The live stream reflows the same way at finish: narration
  moves into a settled pill, the final round stays as visible
  content, and the tool trace stays collapsed behind its "N tools
  used" summary. `reasoningMs` (pill duration) stays in the per-page
  cache of `chat-sessions.js`; the `reasoning` field is omitted from
  the JSON when empty so older rows keep their shape.
- **Not re-sent to the LLM**: `toWireMessages` (chat-fork-core.js)
  projects history onto `{role, content, tool_calls?}` only — the
  reasoning trace is a display/export artifact, never part of the
  next turn's context (saves tokens and avoids upstreams that
  reject an unknown `reasoning` field in history).
- **Export**: `chat-export.js` folds the trace into a
  `<details><summary>Reasoning</summary>` block above the answer
  in Markdown and HTML exports; the JSON export passes the
  `reasoning` field through untouched.
- **Regression guard**:
  `static_assets.rs::reasoning_pill_auto_expands_while_live_and_collapses_on_settle`
  pins the two labels, the collapsed start, the auto-expand /
  collapse-on-settle contract and the duration round trip;
  `static_assets.rs::reasoning_selector_feeds_the_request_body` pins
  the composer selector + `body.reasoning` wiring;
  `llm_proxy.rs::reasoning_level_maps_to_ollama_think_and_is_stripped`
  and
  `llm_proxy.rs::anthropic_reasoning_level_becomes_a_thinking_block_upstream`
  pin the provider mapping end to end (including that the
  client-facing `reasoning` field never reaches the upstream);
  `chat_reasoning_persist_e2e.rs::reasoning_trace_survives_a_reload`
  drives a mock upstream emitting `delta.reasoning` through a bound
  chat session and asserts the persisted trace comes back on the
  reload read;
  `chat_reasoning_persist_e2e.rs::dialect_reasoning_content_is_normalized_to_the_openai_field`
  does the same for the vLLM / Strata `reasoning_content` dialect and
  asserts the wire + the store both carry the normalized field;
  `scripts/verify-reasoning-{prefs,caps,pill}.ts`
  (Deno) pin the preference keys, the selector state machine and the
  pill DOM transitions.

#### 4.6.7 Fork-from-here button (C5)

- Every **assistant** bubble carries a branch-icon button
  (`.chat-message-fork`, stacked under replay / copy on the
  bubble's right edge, hover-revealed like the other
  affordances, hidden while streaming or on widget-only
  bubbles). User bubbles do not carry it.
- **Click semantics** (chat.js `forkFromBubble` →
  `computeForkPrefix` in `chat-fork-core.js`): creates a new
  local session whose history is the parent's messages up to
  and including the bubble's message, titled
  `<parent title> (fork)`, and switches to it. The parent is
  untouched. When the fork-point bubble is an assistant turn with
  `tool_calls`, the `tool` result entries that answer those calls
  (the immediately following `role: "tool"` records) are copied
  too, so the forked prefix stays a valid `assistant(tool_calls) →
  tool…` sequence — cutting there would make strict upstreams
  (Mistral 400 code 3230) reject the next turn. Tool entries that
  were still awaiting approval keep their wait text but lose
  `needs_approval` / `prompt` (the server-side pending entry is
  keyed to the parent session id, so a card in the fork could
  never resolve).
- **Wire-shape repair**: `streamReply` projects the history
  through `toWireMessages` (same module), which strips any
  `tool_calls` not answered by the following `tool` records and
  drops orphan `tool` / empty-assistant entries. The server
  applies the same repair in `llm::provider::sanitize_messages`
  on every round, and `llm::permission::run_permission_intercept`
  appends a synthetic `user` nudge when stripping a decision
  sentinel would leave an `assistant` as the last message —
  Mistral requires the last message to be `user` or `tool`.
- **Server side**: when the `chat_messages` feature is on, the
  client first POSTs `/v1/chat/session/:sid/fork` with
  `{up_to_message_id}`. The server mints + binds a fresh
  session id, copies the prefix (`fork_into`: fresh ids,
  ordinals restart at 1, `version = 1`), and returns
  `201 {id, source_session_id, copied}`. The client adopts the
  returned id as the new UI session id (UI id == server id since
  plan 1796922474025 phase 2), seeds the in-memory cache with the
  forked prefix, and loads the server rows via
  `GET /v1/chat/session/:newSid/messages` on first open, so later
  edit / regenerate / fork calls hit the right rows. When the
  `chat_messages` feature is off, the fork stays in-memory only,
  so the button keeps working on auth-disabled builds.

#### 4.6.8 Link-preview cards on user bubbles (B5)

- When a user message contains a bare `http(s)://` URL and the
  server registers the `link_preview` agent
  (`/api/features` `agent_names`), chat.js POSTs
  `/api/chat/link-preview` (fire-and-forget, after the
  bubble is appended) and renders a one-line
  `.link-preview-card` anchor inside the user bubble:
  `site_name` (or host) + `title` + 2-line-clamped
  `description`, linking to the final URL.
- The card is stored on the history record (`linkPreview`) so a
  reload re-renders it without a second fetch. If the agent is
  absent, the call fails, or the host is sandbox-denied, no card
  is rendered — the plain-text URL in the bubble is enough.

### 4.7 Available widget renderers

The widget inset described in §4.6.3 is filled in by a per-tool
renderer keyed on the tool name. Renderable tools today:
`get_weather` (§4.7.1) and `shortcut_create_story` in preview mode
(§4.7.2); every other tool result — including `calculate`,
`web_fetch`, `wikipedia`, … — is surfaced through the generic tool
trace only, with no dedicated widget. Adding a new widget means
writing a renderer that appends a card under its `.chat-tool-bubble`
(mirroring the weather card below); the bubble layout itself does not
need to change.

#### 4.7.2 Shortcut story preview

- **Renderer**: `renderStoryPreviewCard(container, data)` in `chat.js`.
- **Triggered by**: a `shortcut_create_story` tool result whose
  `data.preview === true` (the tool's `preview: true` arg, plan
  1795894436143 §4.5 — resolves template/team/owner/epic/workflow and
  returns the exact POST payload without writing).
- **Layout**: badge "Preview — nothing published yet", story name,
  meta grid (type / template / team / workflow state / epic / labels),
  the description rendered as markdown, a `<details>` with the raw
  payload JSON, and two buttons:
  - **Publish to Shortcut** sends a chat turn telling the LLM to call
    `shortcut_create_story` with the echoed `data.args` but
    `preview: false` — the real call still goes through the normal
    write approval card, so the single write path stays gated.
  - **Refine…** prefills the composer with
    `Refine the pending story preview "<name>": ` so the user can ask
    for changes (the LLM may use `web_fetch`, the local-fs agent when
    plan 1795894436141 P2 lands, or the `github_*` tools) and then
    re-issues the preview. Loop until Publish.
- The PRs dashboard rows each carry **Analyze** and **Create Stories**
  buttons (`github-prs.js`); both switch to Discussion and send a
  prepared prompt through `chat.sendNew()` (fresh session) —
  Create Stories drafts follow-up stories with `preview: true` only.
  The view switches to chat immediately and the prompt follows once
  its inputs resolve: the registered tool names (`/v1/agents`), the
  resolved Shortcut defaults and the create tool's `parameters`
  schema (`/v1/agents/:name/schema`) are prefetched when the
  dashboard loads, and while a prompt is still being prepared the
  button reads "Preparing…" and stays disabled, so a second click
  cannot queue a duplicate turn. Argument names in the prompt come
  from that schema, never from a hardcoded guess: the MCP
  `create_story` tool spells the Shortcut group `team_id`, the native
  one spells it `team`, and a saved value the chosen tool has no
  argument for is reported as "omit it". The prompt embeds the row's
  PR context (title, branch, labels, CI, already-linked stories) and
  forbids every tool except at most one `shortcut_list_templates`
  plus one `shortcut_create_story` preview per draft, so the LLM
  never wanders through `github_*` reads; `story_type` is inferred
  (fix/bug → bug, docs/chore → chore, else feature), never asked.
- The PRs table has **CI** and **Story** columns fed by the "CI
  status" / "Stories" checkboxes. The **CI column itself is hidden
  unless the "CI status" checkbox is ticked** (a `prs-hide-ci` class
  on the table hides the header and row cells). Ticking either
  checkbox does **not** reload
  the table: each row is enriched progressively through the per-PR
  endpoints (`…/prs/:owner/:repo/:number/ci` and
  `…/shortcut`, concurrency 4) and its badge swaps in place as the
  answer arrives, with a `CI 3/12`-style progress note in the status
  line. The Story badge (`sc-<id>`, green when the PR was verified
  inside the story via `branches[].pull_requests[]`, amber when only
  detected from the title/branch/app comment) links to the story's
  `app_url`.
- `chat` (the export of `static/chat.js`) exposes `prefill(text)`,
  `send(text)` (current session) and `sendNew(text)` (creates a fresh
  session via `newSession()` then sends — used by every "launch from
  outside the chat" flow: Tasks Run / Try, PR Analyze / Stories).

#### 4.7.1 Weather

- **Renderer**: `renderWeatherWidget(parentEl, data, mode)` in `chat.js`.
- **Triggered by**: the `get_weather` tool result. The mode
  (`current`, `daily`, or `hourly`) is auto-detected by
  `detectWeatherMode(data)` from the payload shape.
- **Layout**:
  - Header line: city · as-of timestamp · requested date (for
    forecast modes). Always present so the card is scannable even
    when the upstream forecast array is empty.
  - Hero block (`current` mode only): emoji condition icon,
    temperature, "feels like", wind (direction + cardinal + speed),
    humidity, UV index.
  - Forecast strip (`daily` / `hourly`): day / hour cells with
    labels (`formatDayShort`), mini icon, hi temperature, and
    precipitation probability chip.
- **Timezone handling**: every timestamp in the card uses
  `formatLocalTimestamp` against the location's IANA timezone, not
  the user's local clock.

### 4.8 Streaming reply

- `POST /v1/chat/completions` with `stream: true`. The body includes
  the earlier history (filtered to user/assistant), the new user
  turn, and an **ephemeral location block** (see §5) at the head of
  the `messages` array when geolocation is enabled. The location
  block is never persisted to history.
- The stream is read with the `fetch` body reader and a
  `TextDecoder`. SSE events are routed by `event:` name: `tool_call`
  and `tool_result` go to the tool-bubble layer; default `data:`
  events are appended to the assistant bubble.
- **Round segmentation** (`static/chat/stream.js`): content deltas
  accumulate per upstream round; a round ends on the frame carrying
  a non-empty `finish_reason` **without** delta content (a finish
  frame that still carries content belongs to the current round), and
  a safety push at stream end covers rounds whose finish frame
  carried content. This mirrors the server-side `round_texts` split
  (`split_persisted_turn`): the narration fold moves all but the last
  round into the reasoning pill, so the live bubble, the persisted
  message and the reloaded view always agree. Pushing on `tool_call`
  frames instead (the old behaviour) split sentences at argument-
  fragment boundaries — the head of a sentence landed in the pill and
  its tail in the answer bubble.
- `temperature` and `model` are added to the body when finite / set.
- The status pill transitions from "Loading model…" (during the
  Ollama cold start) to "Streaming…" / "Working…" on first delta
  or first tool call.
- On a clean stream the persisted source is the raw markdown; on an
  abort with no tokens or a non-abort error the source is overwritten
  to match the rendered DOM so a page reload reproduces what the
  user saw.

### 4.9 TTS playback

Implemented primarily by `crates/nagent-server/src/static/tts.js` with
controls in `chat.js`:

- Settings helpers: `getTtsSettings`, `resolveTtsVoice`,
  `lsGet/lsSet/lsGetBool/lsGetNum` for persistence.
- `sanitizeForTts`: strips markdown, code fences, links, and emoji
  before sending text to Piper; falls back to the raw reply if the
  sanitised body is empty.
- `splitSentence` / `phraseForTts`: phrase-level chunking so a
  long reply starts playing before the LLM finishes streaming.
- `findBoundary`: WAV boundary detection for streamed audio chunks.
- `getOrCreateTtsPlayer`: lazily creates the `AudioContext` (user
  gesture required); `feed` queues new chunks; `stopAll` honours
  `stopOnSend` and aborts.
- `replayMessage(div, btn)`: replays a single historical bubble
  through the same audio queue.
- `refreshReplayButtonVisibility`: hides / shows the per-bubble
  replay button as bubbles transition between streaming, pending,
  and finalised states.

### 4.10 Inline voice waveform widget (Discussion)

In Discussion mode the voice oscilloscope (§1.3) is not mounted at the
top of the page — it is rendered **inline as a voice bubble inside
`#chat-messages`**, so the live waveform sits in the same scroll
context as the user / assistant turns.

- **DOM anchor**: a dedicated voice-bubble element appended to
  `#chat-messages`. The DOM tree for the widget itself is built by
  the same `createScope` factory used by Transcript mode — only the
  mount point differs.
- **Lifecycle**:
  - Hidden by default (`class="voice-graph is-hidden"`-equivalent on
    the inline wrapper).
  - Inserted / revealed on Record (`AudioCapture._setGraphVisible` or
    the chat-mode equivalent) and removed / re-hidden on stop.
  - During recording it scrolls with the conversation so the user
    can keep typing in `#chat-input` while watching the waveform.
- **Per-mode placement contract**: this is the Discussion-mode
  instance of the shared voice oscilloscope widget. Transcript mode
  still mounts its instance at the top of the transcript view
  (§1.3, §3). The shared-code contract means a future mode can mount
  a third instance without touching `createScope` or `AudioCapture`.
- **Why inline**: anchoring the widget in the conversation makes the
  recording session feel like a chat-native action (the user's voice
  is part of the transcript) rather than a toolbar overlay. It also
  keeps the visible scope close to the user's gaze point — typically
  the chat input — when the chat view has scrolled down.

### 4.11 Composer file attachments (Discussion)

The Discussion composer offers a paperclip / drag-and-drop affordance
that uploads PDF / TXT / MD / LOG files to the existing
`POST /v1/documents` endpoint and surfaces them as inline chips on
the user bubble. Both the documents drawer (§4.2b) and the
composer share the same per-session document store, so a doc uploaded
from either surface appears in both.

Implementation: `crates/nagent-server/src/static/composer-attachments.js`
+ `chat.js#submitUserTurn` / `#appendBubble` / `#streamReply`.

- **Trigger surfaces**:
  - `#chat-attach-btn` (paperclip) opens the OS file picker
    (multi-select, `accept=".pdf,.txt,.md,.log"`).
  - `#chat-form` and `#chat-attach-chips` are both drag-and-drop
    targets; the dashed `--accent` outline highlights the active
    region (`#chat-form.is-dragover`,
    `.chat-attach-chips.is-dragover`).
- **Staging flow**: each picked/dropped file lands in the
  `pending` array as a slot. The chip tray (`#chat-attach-chips`)
  renders immediately, so the user can keep typing while the
  upload happens in the background. Each slot transitions
  `uploading → done` (server-returned id stamped on the chip) or
  `uploading → error` (red border, server message in the meta
  span, `×` to remove).
- **Send flow**:
  1. `submitUserTurn` calls `consumeOnSend()` (the `chat.js`-side
     export of `static/composer-attachments.js`),
     which returns `(hint, summaries)`. Only `done` slots ride
     along; in-flight and errored slots stay in the tray for the
     user to retry or remove.
  2. `appendBubble("user", …, { attachments: summaries })` renders
     the chip row inside the user bubble. The chips are persisted
     on the message record so history hydration re-renders them
     on reload (`renderHistory` passes `msg.attachments` through).
  3. `streamReply` prepends an ephemeral system block to the LLM
     request — same ephemerality rule as the location / timezone
     blocks — telling the model "the user just uploaded X, Y, Z;
     call `read_document` to read them". The block is not written
     back to `loadHistory`; the persisted `attachments` array is
     what survives a reload.
- **Feature gate**: `applyFeatureGates()` in `chat.js`
  toggles `#chat-attach-btn` and `#chat-attach-chips` on every
  `subscribeFeatures` emit (from `static/chat/features.js`). The
  composer module also re-applies the gate (it imports `feature`
  directly); handlers bail at
  `if (!isEnabled()) return;` when the feature is off. Default-
  deny on `/api/features` failure.
- **Streaming guard**: `setStreamingUi(true|false)` dispatches a
  sibling `chat-stream-state` `CustomEvent`; the composer greys
  the paperclip + tray (`is-locked`) so a mid-stream drop can't
  queue a chip against a stale turn.
- **Cross-surface parity**: every successful composer upload calls
  `Documents.refresh?.()` so the sidebar list reflects the new
  row. The chip tray and the sidebar share the per-session
  document store on the server side.
- **CSRF fix bundled in**: the shared `uploadFileInBackground`
  helper (extracted from the sidebar's `uploadFile`) sends
  `x-csrf-token` for cookie-authenticated callers, fixing a
  latent bug in the sidebar upload that previously only worked
  under `auth.enabled = false` or bearer auth. Bearer / no-auth
  callers are unaffected (the spread silently drops the absent
  key).
- **Out of scope**: composer paste-to-upload (the sidebar already
  supports it; defer until a unified clipboard surface ships),
  image previews, chip click → preview pane, auto-injection of
  past-turn attachments. `read_document` covers re-reads.
- **Cross-mode exclusivity is preserved**: clicking Record in either
  mode tears down the other mode's `AudioCapture` first (§2), so the
  inline voice widget in Discussion and the top-mounted widget in
  Transcript never animate at the same time.

## 5. Geolocation (Discussion)

Implemented by `crates/nagent-server/src/static/geolocation.js` and
consumed by `chat.js` / `index.html`. Storage layout:

- `nagent.chat.location` → JSON `{ lat, lon, accuracy, timestamp }`
- `nagent.chat.locationEnabled` → `"true"` / `"false"`

Behaviour:

- **No TTL** on the cached position. Browser permission covers every
  `getCurrentPosition` after opt-in; `refreshLocationOnBoot`
  silently re-fetches on every page load.
- `getLocation()` uses `enableHighAccuracy: false`,
  `maximumAge: 60_000`, `timeout: 10_000`.
- `formatLocationMessage` rounds lat/lon to 4 decimals (~11 m) and
  emits a fixed marker prefix `User's approximate location: …` mirrored
  on the server as `USER_LOCATION_MARKER` so the admin kill-switch
  (`LLM_ALLOW_USER_LOCATION=false`) can strip the block before it
  reaches the upstream model.
- `formatRelativeTime` caps at "1d+" so a multi-day-stale value stays
  short.
- The initial opt-in path is the `#chat-location-pill` in the
  composer action row (next to the model picker); once granted, the
  same icon-only pill exposes the cached accuracy / age in its hover
  tooltip and the Settings-tab Privacy controls (see §4.4a) expose
  toggle / refresh / forget.

## 6. Vendored assets

All third-party assets are vendored under
`crates/nagent-server/src/static/vendor/` so the server can serve them
with no network round-trip and no build step:

- `vad/` — `@ricky0123/vad-web@0.0.31` UMD bundle (depends on
  `window.ort`).
- `ort/` — `onnxruntime-web 1.22.0`.
- `marked/` — `marked` (Markdown parser).
- `sanitize/` — `DOMPurify` (HTML sanitiser).
- `katex/` — KaTeX (math), including `auto-render` and WOFF2 fonts
  under `katex/fonts/`.
- `highlight/` — `highlight.js 11.12.0` UMD bundle +
  `github-dark` theme + `LICENSE` (BSD-3-Clause). Applied to
  `<pre><code>` blocks in assistant bubbles by
  `chat.js::decorateCodeBlocks` (runs after DOMPurify in
  `applyMarkdown`): `language-*` class → `hljs.highlightElement`,
  no class → `hljs.highlightAuto`; every `<pre>` also gets a
  hover-revealed `.code-copy-btn` that copies the raw code text.
- `version.txt` — frontend build identifier polled for the update banner.

`index.html` documents inline why CDN loading was abandoned (jsdelivr
does not serve `ort-wasm-simd-threaded.mjs`, and the AudioWorklet +
worker URL need a same-origin path).

## 7. Cross-cutting concerns

### 7.1 Locale-aware preselection

`crates/nagent-server/src/static/lang-preselect.js` exports
`preselectFromBrowser(selectEl)`. It walks `navigator.languages`,
falls back to `navigator.language`, reduces each BCP-47 tag to its
primary language subtag (`fr-FR` → `fr`, `zh-Hans-CN` → `zh`), and
selects the first match in the dropdown. It is a no-op when the
select already has a non-empty value, so explicit persistence always
wins. A `change` event is dispatched after mutation so the audio
pipeline re-reads the new value. Called once from `app.js` and once
from `chat.js` on boot.

### 7.2 UI i18n (`static/i18n.js`)

- The UI ships a minimal dictionary layer: `static/i18n.js` exposes
  `t(key, vars?)` (`{var}` interpolation), `setLang` / `getLang`, and
  `applyI18n(root)`, which resolves `data-i18n` (text),
  `data-i18n-aria`, `data-i18n-title` and `data-i18n-placeholder`
  attributes. Dictionaries live at `static/i18n/<lang>.json`
  (served by the static handler, cache-busted with the frontend
  version); `en.json` is fetched at boot and is the fallback for every
  missing key, so a partial translation never shows raw key ids.
- Language resolution: `localStorage` `nagent.ui.lang` →
  `navigator.languages` primary subtag → `"en"`. The selector lives
  in Settings → Privacy next to the LLM-only "Reply language" select
  and stores the UI language per browser (localStorage only in v1).
- `applyI18n` runs at boot, on `app-shell-mounted` (the shell is
  cloned from `<template id="app-shell-template">` after auth) and on
  `nagent:i18n-changed`; Vue templates call `$t()` (exposed as a
  global property by `mountApp` in `vue-support.js`).
- v1 coverage: app-shell chrome, welcome view, settings nav + privacy
  section, and the PRs / Stories / Tasks / Sandboxes / Blueprints
  headers and primary actions. `tests/static_assets.rs`
  (`i18n_keys_used_in_index_html_exist_in_dictionaries`) asserts every
  `data-i18n*` key in `index.html` exists in both `en.json` and
  `fr.json`. Translated strings live only in the JSON dictionaries —
  code and markup stay English.

### 7.3 Persistence summary

| Key                                | Used by        | Purpose                          |
|------------------------------------|----------------|----------------------------------|
| `nagent.mode`                      | mode.js        | Active mode (no-hash fallback)   |
| `location.hash` (`#/mode`, `#/settings/<section>`) | router.js / mode.js | Shareable URL mirror of the active view (see §1.7) |
| `nagent.audio.inactivityEnabled`   | app.js         | Inactivity checkbox              |
| `nagent.chat.location`             | geolocation    | Cached position                  |
| `nagent.chat.locationEnabled`      | geolocation    | Geolocation opt-in flag          |
| `nagent.chat.model`                | chat-sessions  | Last picked model (pref only)    |
| `nagent.ui.lang`                   | i18n.js        | UI language (per browser, v1)    |
| `nagent.prs.filters`               | github-prs.js  | Persisted PRs tab filters + sort |
| `nagent.stories.filters`           | shortcut-stories.js | Persisted Stories tab filters/sort/group |
| TTS settings (keys defined in `chat.js`) | tts/chat  | Voice, speed, autoplay, stopOnSend |

Chat sessions, titles and message histories are **not** in
localStorage anymore (plan 1796922474025 phase 2): the server is the
source of truth (`chat_sessions.title`, the baseline migration;
`chat_messages`), and the browser keeps only an in-memory cache.

### 7.4 Accessibility

- `role="tablist"` / `role="tab"` on the mode toggle and
  `aria-selected` kept in sync on switch.
- `aria-live="polite"` on `#transcript-list` and `#chat-messages` so
  new lines / bubbles are announced.
- `aria-label` on the mic record buttons, send / stop buttons, and
  the live waveform (`aria-label="Live microphone waveform"`).
- `chat-loader` carries `role="status"` and
  `aria-label="Loading response"` so the bouncing-dots placeholder is
  announced.

### 7.5 Visual theme

- Theme defaults to `auto`: `prefers-color-scheme: light` resolves to the
  light palette, anything else to dark. `:root` defines the dark palette
  (`--bg`, `--fg`, `--accent`, `--accent-2`, `--error`, `--ok`,
  `--border`, plus mono and sans font stacks) in
  `crates/nagent-server/src/static/style.css`, overridden by the
  `[data-theme="light"]` palette (and highlight.js light overrides).
- `theme.js` supports `auto` / `light` / `dark` (persisted in
  `localStorage["nagent.theme"]`; `auto` follows
  `prefers-color-scheme`), and the sidebar theme button
  (`app-sidebar.js` `cycleTheme`) cycles the three modes.

## 8. Authentication (global portal)

When the operator sets `auth.enabled = true` on the server, the
UI is gated by a **global portal** with two layers of defence so
that an anonymous visitor never sees — and cannot inspect in
DevTools — the chat/voice controls. The portal is implemented as
a coordination between three files:

- `crates/nagent-server/src/static/index.html` — the HTML shell.
- `crates/nagent-server/src/static/auth.js` — the boot script loaded
  directly in the body, owns the probe + login form +
  template mount/unmount lifecycle.
- `crates/nagent-server/src/static/app.js` — runs *inside* the
  cloned template, renders the auth pill, dispatches the
  `nagent:logout` event.

The backend wiring is described in the README §"Authentication";
this section only covers the UI behaviour and the rationale for
the template split.

### 8.1 DOM absence (template split)

The page body hosts the login `<dialog>`, the empty `<div
id="app-root">` mount point, the `<template
id="app-shell-template">` carrying the whole app shell, plus a
few body-level hosts and support modules that must exist before
(or independently of) the clone:

```html
<body>
  <dialog id="login-modal">…</dialog>           <!-- always in DOM -->
  <div id="app-root"></div>                     <!-- empty mount point -->
  <template id="app-shell-template">
    <div id="app-shell">
      <aside id="app-sidebar">…</aside>          <!-- mode toggle, auth pill, versions -->
      <div id="app-main">
        <main id="view-welcome">…</main>
        <main id="view-transcript">…</main>
        <main id="view-discussion">…</main>
        … (tasks / blueprints / settings / stories / prs views) …
        <div id="shortcuts-modal">…</div>
      </div>
    </div>
    <script src="/static/router.js" defer></script>
    <script src="/static/mode.js" defer></script>
    <script type="module" src="/static/chat.js"></script>
    <script type="module" src="/static/app.js"></script>
    <script type="module" src="/static/shortcuts.js"></script>
    …
  </template>
  <div id="vue-dialog-host"></div>
  <div id="vue-picker-host"></div>
  <div id="integration-editor-host" hidden>…</div>
  <div id="settings-export-host"><dialog id="settings-export-dialog">…</dialog></div>
  <script type="module" src="/static/vue-components.js"></script>
  <script type="module" src="/static/auth.js"></script>
  <script type="module" src="/static/integrations.js"></script>
  … (settings / documents / composer support modules) …
</body>
```

The login `<dialog>` sits outside the template because
`auth.js` needs to show it *before* the rest of the UI exists.
The app shell itself — sidebar (auth pill, mode toggle, version
line), every `<main id="view-*">`, the shortcuts modal, and the
UI scripts that only make sense once the shell is mounted —
lives inside `<template id="app-shell-template">`; the body-level
modules are the shared dialog/picker hosts and the views that
`auth.js` and the shell mount into. While the template is
inert, its content is **not in the document tree**: a logged-out
visitor inspecting the page in DevTools sees only the empty
mount point, the login dialog, and the body-level hosts. The
chat controls, voice graph, transcript list, and chat input do
not exist in the DOM and cannot be queried, clicked, or leaked
via a screenshot tool.

The template is paired with a static-assets test
(`index_html_wraps_app_shell_in_template` in
`tests/static_assets.rs`) that asserts every UI element that
should be hidden from anonymous visitors is positioned *inside*
the template, while the login dialog and the `auth.js` script
tag are positioned *outside*.

### 8.2 Auth probe and mount lifecycle

`auth.js` is the first script to run on the page (it's the
last `<script>` tag in the body, so all preceding markup is
parsed). On module load it:

1. Fetches `GET /api/me` with `cache: "no-store"` and
   `credentials: "same-origin"`. The response status drives the
   rest of the boot:
   - `200` — server returns the `AuthUser` JSON. The user is
     authenticated. `auth.js` stores the user on a private
     `state` object, exposes it via
     `window.nagentAuth.getUser()`, and calls
     `mountShell()` to clone the template into `#app-root`.
   - `404` — auth subsystem not configured on the server (the
     default). The pill is hidden and the pre-PR1 single-user
     trust boundary holds. `auth.js` still clones the template
     so the chat UI is visible to anyone reaching the page.
   - `401` — auth enabled and the visitor is anonymous. `auth.js`
     does **not** clone the template. It opens the login modal
     in *forced* mode (see §8.3) so the user has to authenticate
     before the UI is created. The chat controls are genuinely
     absent from the DOM.
   - Any other status — logged to the console, no mount. (The
     server's `/healthz` endpoint stays reachable without auth
     so ops tooling can probe the server.)
2. Wires the login form (`#login-form`), the Cancel button
   (`#login-cancel`), and the modal's `cancel` event handler
   (§8.3) once, regardless of which boot branch ran.
3. Listens for the `nagent:logout` `CustomEvent` on
   `window`. When the cloned `app.js` dispatches it (because
   the user clicked the auth pill's **Sign out** button),
   `auth.js` clears the mount point with
   `appRoot.replaceChildren()`, marks the user as anonymous,
   and opens the forced modal again — re-creating the
   DOM-absence invariant after every logout.

The `mountShell()` helper is idempotent: if the template is
already cloned into `#app-root` (e.g. the user is already
authenticated and re-runs the probe for any reason), the second
call is a no-op. Conversely `unmountShell()` is unconditional:
it removes every cloned child so the next `mountShell()` call
re-runs the inline scripts cleanly (a fresh closure per clone).

### 8.3 Forced login modal

The login dialog uses the native `<dialog>` element. It is
shown with `dialog.showModal()` so it sits in the browser's
top layer and the rest of the page is inert while it is open.
Two cosmetic layers finish the lockdown:

- **Cancel hidden in forced mode.** When `auth.js` opens the
  modal with `force=true` (the only call site is the 401 boot
  branch and the `nagent:logout` handler), it adds the
  `login-modal--forced` class to the dialog and sets
  `#login-cancel[hidden]`. The CSS rule
  `.login-modal--forced .login-cancel { display: none; }` keeps
  the button out of the layout as well. The "Sign in" submit
  button remains visible and is the only way to dismiss the
  modal.
- **ESC re-opens the dialog.** The dialog's native `cancel`
  event fires when the user presses ESC or clicks the
  backdrop. A listener on `#login-modal` calls
  `e.preventDefault()` and re-opens the dialog with
  `showModal()` + `loginEmailInput.focus()` whenever both the
  `login-modal--forced` class is present *and* the user is
  still anonymous. After a successful login the class is
  removed (in `hideLoginModal()`) and the listener is a no-op.

The modal is hidden in non-forced mode as well — a non-forced
`showLoginModal(false)` call only happens when the user clicks
the auth pill's **Sign in** button (visible only when the
server returns 200 with no user, an edge case for a revoked
session). In that branch the user *can* dismiss the modal
with Cancel or ESC and continue using the app.

### 8.4 Inter-module coordination

The cloned `app.js` does not own authentication state. It reads
the current user from `window.nagentAuth` on boot, renders the
auth pill, and dispatches `nagent:logout` on Sign out. The
exposed object is frozen so the cloned app cannot mutate the
authoritative state:

```js
window.nagentAuth = Object.freeze({
  getUser: () => state.user,
  isProbed: () => state.probed,
  showLoginModal: (force = false) => showLoginModal(force),
  hideLoginModal: () => hideLoginModal(),
});
```

The auth pill is hidden entirely when `authState.probed` is
false (the 404 boot branch). When probed and the user is set,
the pill shows `Logged in as <email>` and a **Sign out**
button. When probed but the user is missing (an unusual
state — typically a 200 with a transient session), the pill
shows **Sign in** and a click delegates to
`window.nagentAuth.showLoginModal(false)`.

`app.js`'s **Sign out** click handler POSTs to
`/api/auth/logout` with the per-session `x-csrf-token` header
(unset on the server cookie name, configurable via
`auth.csrf_header`), then dispatches `nagent:logout` and
returns. The actual shell teardown happens in `auth.js` so
that `app.js` does not have to know about the template
machinery.

### 8.5 Cookie + CSRF model

Authenticated browser clients carry a `nagent_session` cookie
holding a UUID v4. API clients can pass the same id via
`Authorization: Bearer <session-id>`. State-changing browser
requests (POST/PUT/PATCH/DELETE) must also send an
`x-csrf-token` header (configurable via `auth.csrf_header`)
whose value matches the per-session `csrf_token` (32 bytes of
OS RNG, hex-encoded). Bearer requests skip the CSRF check
because the `Authorization` header proves the caller is the
API client itself, not a victim of a CSRF attack.

The cookie `Secure` flag is **auto-disabled on
`http://localhost`/`http://127.0.0.1`** so the dev experience
works out of the box; for every other origin the flag mirrors
the URL scheme. Sessions are absolute (NIST SP 800-63B):
`expires_at = now() + auth.session_ttl_days` and never extends
on activity.

## 9. Out of scope (today)

For clarity, these are **not** features of the current UI even if a
reasonable reader might assume they are:

- No streaming partial transcripts in the UI for the Transcript view:
  only `FinalTranscript` messages append a line; `PartialTranscript`
  tags are received but not surfaced.
- No drag-and-drop file upload for transcription.
- No custom system prompt presets library (saved chat prompts — the
  Tasks tab, §1.4 — exist, but they are user messages, not
  system-prompt presets).
- No multi-model concurrent comparison.

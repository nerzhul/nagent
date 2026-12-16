# Plan — P2-5 slice: `__nagent*` bridge removal (finish the frontend de-bridging)

> Status: proposed 2026-12-16 against HEAD `5a42398`. Deferred out of
> P2-5 by operator decision 2026-12-16 ("quick wins now, heavy items
> get their own plans"). Consolidated plan §4.3 ("finish the
> `__nagent*` bridge removal (51 files)") — the inventory below found
> **65 files**, not 51; the count grew.
>
> **H-risk, L-effort: sequenced AFTER (or with) the frontend TS
> migration phases 1–2, never one-pass.**

## 0. Inventory (verified 2026-12-16)

65 files reference `__nagent*`: 62 served JS + `build.rs` +
`tests/static_assets.rs` + docs. ~70 distinct globals; the hot ones:

| Global | Files | Role |
| --- | --- | --- |
| `__nagentMode` | 33 | chat mode / session state bridge |
| `__nagentPrs` | 23 | PR dashboard bridge |
| `__nagentRouter` | 20 | view router bridge |
| `__nagentWired` | 19 | mount-completion flag |
| `__nagentBlueprints` | 19 | blueprint editor bridge |
| `__nagentChat` | 14 | chat controller bridge |
| `__nagentTheme` | 4 | theme mirror (double-tracked with `store.ui.theme` — housekeeping item §3.1) |
| …plus | | `__nagentSidebar*`, `__nagentTasks*`, `__nagentTranscript*`, `__nagentExportTranscript`, … |

**Out of scope**: `__nagentSelfFrontendVersion` is a build-time
constant emitted by `build.rs:288` (consumed by 4 files for cache
busting) — it is NOT part of the runtime bridge; leave it.

**The contract tests**: `tests/static_assets.rs` asserts on bridge
hooks (e.g. `__nagentChatMessages`, `__nagentWired`,
`__nagentExportTranscript` — source-grep assertions). Per consolidated
§4.2 phase 3, source-grep assertions migrate to behavioral tests only
with explicit user agreement — each cluster removal below carries an
explicit agreement checkpoint.

## 1. Why this is hard (the risk model)

- **No type checker** (until TS phase 2): a missed rewire is a runtime
  `undefined` at best, a silently dead panel at worst.
- **No bundler**: there is no build step that would catch a stale
  import; the served files ARE the sources.
- **Contract tests are grep-based**: removing a global breaks
  `static_assets.rs` assertions that were written to PREVENT its
  removal in ad-hoc refactors — they must be migrated deliberately,
  per cluster, with the user's agreement (§4.2 phase 3 rule).
- 65 files means the bridge is load-bearing for cross-view
  communication (chat ↔ router ↔ panels); the removal needs a
  replacement mechanism, not just deletion.

## 2. Replacement mechanism (decide first, then execute)

The bridge exists because the static modules have no shared DI. The
replacement is the `store.js` pattern generalized:

1. **A tiny module-level store/DI layer** (`static/store.js` already
   exists for UI state — extend it, do not invent a framework):
   per-cluster state objects exported as ES modules
   (`modeStore`, `prsStore`, `routerBridge`, …). Views import what
   they need; no `window.*` globals.
2. **Mount-completion (`__nagentWired`)**: replace the global flag
   with an event or a promise exported by the view module
   (`whenWired()`); the 19 dependents become `await whenWired()`
   call sites.
3. **Theme double-tracking**: pick ONE source (recommend
   `store.ui.theme`; `window.__nagentTheme` goes) — this is the
   §3.1 housekeeping item, and it rides along because the theme bridge
   is the smallest cluster (4 files) and proves the pattern.

## 3. Cluster sequence (each cluster = one PR-sized slice)

Order: smallest/safest first, each slice independently shippable:

1. **Theme** (4 files) — pattern proof + housekeeping win.
2. **Tasks / transcript / export** (small, leaf clusters).
3. **PRs** (23 files — the biggest leaf; mostly one consumer family).
4. **Blueprints** (19 files — editor + run views).
5. **Router** (20 files — cross-cutting; needs the store layer in
   place first).
6. **Mode + chat** (33 + 14 files — the core; last, once every leaf
   consumer has moved off the bridge).

Per cluster: (a) replace globals with store imports; (b) migrate the
`static_assets.rs` assertions for that cluster (grep → behavioral test
where the user agreed, else keep a minimal grep on the NEW surface);
(c) manual smoke pass of the affected panel (no type checker — the
smoke pass IS the type checker); (d) zero-warning build + full test
suite.

## 4. Sequencing vs the TS migration (§4.2)

- **Before TS phase 1**: not recommended — the bridge removal without
  a type checker is the riskiest configuration.
- **Recommended**: TS phase 1 (toolchain + `ui:check` CI gate) lands
  first, then clusters 1–3 (plain JS, store pattern); TS phase 2
  (new components in TS) then makes clusters 4–6 typed as they convert.
- The two plans share the `ui:check` gate: every cluster's converted
  files get `// @ts-check` per §4.2 phase 2.

## 5. Effort + exit criteria

- Effort: L (6 clusters; S–M each after the theme proof).
- Exit: zero `__nagent*` runtime globals in served JS (the build-time
  version constant excepted); `static_assets.rs` carries no bridge
  assertions; `docs/architecture.md`'s frontend section updated in the
  final slice; every cluster's smoke pass recorded in the PR body.
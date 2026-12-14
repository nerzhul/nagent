# Frontend: author the Vue UI in TypeScript (Deno-only toolchain, no node/npm)

Status: written 2026-12-07 against HEAD `0154734`; re-audited
2026-12-14 against HEAD `7d9d2eb` — **phase 0 still not started** (no
`deno.json`/`deno.lock`, no `ui/src/`, no `vendor/MANIFEST.json`, no
`make ui-*` targets, no CI Deno job). Companion to
`architecture-restructure.md` package H (frontend); where the two
differ, the newer commit history wins — the chat UI has since adopted
vendored Vue 3 (commits `c6fb7fb`..`ccf121c`), which package H's
"no framework" wording predates.

Purpose: answer "should the Vue front move to TypeScript, is that a
newer Vue, what binaries are needed, how does it fit this repo" as an
executable plan. Short answers up front:

- **Not a newer Vue.** "Vue in TypeScript" is the same Vue 3.5.47
  runtime; TS is compile-time only. The browser keeps receiving plain
  JS ESM. Nothing changes at runtime, in the Docker image, or in the
  serving contract.
- **Binaries:** Deno only (already the project's JS toolchain,
  `/usr/bin/deno` 2.9.8; node/npm are not installed here). Transpilation
  uses esbuild invoked *through* Deno (`npm:esbuild` specifier, pinned
  in `deno.json` + `deno.lock`, cached in `DENO_DIR`). No node, no npm,
  nothing new in the runtime image.
- **Fit:** TS sources live outside `src/static/`, are transpiled to
  committed `.js` inside `src/static/`, so `rust_embed` and
  `cargo build` stay Deno-free and the ETag/serving tests are untouched.

## 1. Where the frontend stands (verified in the tree)

- Static assets are embedded at compile time:
  `crates/nagent-server/src/http/static_assets.rs` (`#[derive(Embed)]
  #[folder = "src/static/"]`), per-file SHA-256 ETag + `no-cache`
  revalidation for first-party files. There is **no `package.json`, no
  bundler, no build step** anywhere in the repo.
- Vue 3.5.47 is vendored as one ESM browser bundle,
  `src/static/vendor/vue/vue.esm-browser.prod.js`, imported by absolute
  URL (`import { createApp, ref, watch } from
  "/static/vendor/vue/vue.esm-browser.prod.js"` in `vue-support.js`).
- Components are plain JS objects (`vue-components.js`,
  `*-view.js`), mounted via `mountApp()` in `vue-support.js`. No SFC
  `.vue` files, no Vite.
- `scripts/verify-*.ts` are Deno tests (`jsr:@std/assert`) importing
  the static JS modules directly — proof that Deno already runs TS
  against the frontend sources.
- House rule (`architecture-restructure.md`, package H goal + open
  decision 8): **toolchain-free front, single binaries (Deno), no
  runtime npm**. This plan stays inside that rule.
- `AGENTS.md` constraints that apply: English only (§1); zero comments
  in HTML/CSS/JS files (§4 — generated JS is treated as a build
  artifact, same category as the vendored minified blobs; authored
  comments live in the `.ts` sources and are stripped at emit);
  documentation sync for build/runtime changes (§5 —
  `docs/architecture.md`, `docs/ui_features.md`, README, and the new
  `docs/frontend.md` from package H phase 6 must describe this
  pipeline in the same commit).

## 2. Constraints that shape the design

1. `rust_embed` embeds `src/static/` at `cargo build` time → every byte
   the browser loads must exist as a committed file on a fresh
   checkout. Therefore the transpiled output is **committed**, and the
   transpile runs only on dev machines / CI, never in `build.rs` and
   never in the Docker image.
2. Browsers cannot execute TS → every `.ts` served to the client must
   be transpiled to `.js` first. No runtime type-stripping.
3. No node/npm on dev machines → typecheck, lint, fmt, test and
   transpile all run under Deno 2 (`npm:` specifiers allowed).
4. The serving contract (ETag, cache headers, MIME table in
   `static_assets.rs`, guarded by `tests/static_assets.rs`), the CSP in
   `http/security_headers.rs`, and the transfer budgets from package H
   phase 0 all stay valid unchanged.

## 3. Target setup

```
crates/nagent-server/
  ui/
    src/                 # NEW: TypeScript sources (never served, never embedded)
      types.ts           #   wire contract: SSE events, /api/me, /api/features, tool results
      components/…       #   new components, defineComponent with typed props
      views/…            #   migrated *-view files, one per PR
    deno tasks live in the root deno.json
  src/static/            # served + embedded, unchanged mechanism
    vendor/vue/vue.esm-browser.prod.js   # unchanged
    vendor/vue/vue.d.ts                  # NEW: types for the vendored bundle (+ MANIFEST entry)
    *.js                 # existing first-party JS, served as today; generated .js lands here too
```

- Root `deno.json`: import map `"vue" -> "./crates/nagent-server/src/static/vendor/vue/vue.d.ts"`
  (types only), `compilerOptions` strict + `erasableSyntaxOnly` (so the
  emitted JS is identical to Deno's own type-stripping — the same bytes
  the `verify-*.ts` tests exercise), and tasks `ui:build`, `ui:check`,
  `ui:lint`, `ui:fmt`, `test-ui`.
- `deno task ui:build` = `deno run -A npm:esbuild@<pinned>` over
  `ui/src/**/*.ts`, outdir `src/static/`, `--format=esm
  --target=es2022`, `--alias:vue=/static/vendor/vue/vue.esm-browser.prod.js`
  (bare `vue` imports in sources become the absolute vendored URL in
  emitted JS, exactly like today's hand-written imports),
  `--external:/static/*` (vendored and cross-file absolute imports stay
  untouched), comments stripped (artifact rule above), no sourcemaps
  (budget first; open decision 2).
- Emitted files keep the **same path/name** as the hand-written JS they
  replace (`ui/src/chat-model-combo.ts` →
  `src/static/chat-model-combo.js`), so `index.html` script tags and
  `tests/static_assets.rs` need no change.
- `vendor/vue/vue.d.ts`: the type declarations shipped by
  `vue@3.5.47` (same version as the vendored bundle), recorded in
  `vendor/MANIFEST.json` with upstream URL + sha256 (package H phase 0
  already plans that manifest).

## 4. Phases

### Phase 0 — foundations, zero transpile, zero served-byte change
1. Root `deno.json` + committed `deno.lock`.
2. `vendor/vue/vue.d.ts` + `vendor/MANIFEST.json` entry.
3. `deno task ui:check` — `deno check` over `ui/src/**` (empty at first)
   plus static JS files that opt in with `// @ts-check`.
4. `deno task ui:lint` / `ui:fmt` — `deno lint` / `deno fmt --check` on
   first-party JS + TS (package H phase 0 already asks for this).
5. Makefile targets: `ui-check`, `ui-build`, `test-ui` (the `make
   test-ui` hook package H phase 0 expects).
6. CI job in `.github/workflows/ci.yml`: install the single Deno
   binary, run `ui:check`, `ui:lint`, `ui:fmt --check`, `test-ui`, and
   the build-freshness gate (`ui:build` then `git diff --exit-code`).
7. Doc sync per AGENTS.md §5: `docs/architecture.md` (frontend
   paragraph), `docs/frontend.md` (new, package H phase 6), README if
   it mentions UI tooling.
Acceptance: CI green; `git diff` on `src/static/` is empty.

### Phase 1 — transpile pipeline + one pilot component
1. Add the esbuild-via-Deno `ui:build` task (pinned `npm:esbuild`
   version in `deno.json`, locked).
2. Migrate one small, leaf component to TS — pilot candidate:
    `chat-model-combo.js` or `record-button-view.js`
    (`chat-model-combo-view.js` was split/renamed since this plan was
    written; the composer shell is `chat-composer-view.js`). Source in
    `ui/src/`, typed `defineComponent` props, emitted JS committed over
    the old path.
3. Extend `scripts/ui-layering.ts` (package H phase 0) to forbid:
   served files importing from `ui/src/`, and `ui/src/` importing
   anything except `vue` and relative modules.
Acceptance: `make run` smoke (login, chat send, streamed reply,
fork button — the `verify-chat-fork.ts` behaviors), `ui:build` +
`git diff --exit-code` clean, `cargo test -p nagent-server` green.

### Phase 2 — incremental migration (no big bang)
- All **new** components and views are written in TS under `ui/src/`.
- Existing files convert one per PR, each PR adding `// @ts-check` to
  the JS it touches; `vue-components.js` becomes a `.ts` module whose
  components declare typed props via `defineComponent`.
- Rule: a PR either adds TS or converts a file, never rewrites the front.

### Phase 3 — shared wire types + behavioral tests
- `ui/src/types.ts` holds the API contract (SSE event shapes,
  `/api/me`, `/api/features`, tool call/result payloads) — the
  "generated `.d.ts`" package H phase 0 wants — consumed by both the
  components and `scripts/verify-*.ts` (Deno runs TS natively, so the
  tests import the `.ts` sources directly and need no build).
- Only after that, migrate source-grep assertions in
  `tests/static_assets.rs` to behavioral tests, following package H
  phase 5's rule (no test removed without the user's explicit
  agreement).

## 5. Binary prerequisites

| Need | Binary | Installed where | Notes |
|---|---|---|---|
| Typecheck / lint / fmt / test TS and JS | Deno >= 2.5 (2.9.8 present) | dev machine + CI job | already the project's JS toolchain for `scripts/verify-*.ts` |
| Transpile `.ts` -> served `.js` | esbuild, run as `deno run -A npm:esbuild@<pinned>` | DENO_DIR cache (~10 MB, one-time, network at first run) | no node/npm involved; version pinned in `deno.json`, integrity in `deno.lock`, DENO_DIR cached in CI |
| Runtime: browser, server, Docker image | none | — | unchanged: plain JS ESM + vendored Vue 3.5.47 |

## 6. What we explicitly do NOT do, and why

- **No Vite/webpack, no SFC `.vue` files.** They pull a node-shaped
  toolchain and content-hashed asset URLs that conflict with the
  `rust_embed` + ETag serving contract and the committed-vendor model.
  Revisit only if the component count or template complexity demands it
  (open decision 3).
- **No vue-tsc.** Components stay plain objects in `.ts`;
  `defineComponent` + the vendored `vue.d.ts` give typed props under
  plain `deno check`. vue-tsc only earns its keep with SFC templates.
- **No serving `.ts` to the browser, no runtime type-stripping, no
  `build.rs` invocation of Deno.** `cargo build` must work on a fresh
  checkout with only the Rust toolchain → transpiled output is
  committed.

## 7. Risks and mitigations

- **Committed-output drift** (someone edits emitted `.js` by hand, or
  forgets to rebuild) → CI freshness gate: `deno task ui:build && git
  diff --exit-code`. Layering script forbids editing rules.
- **`npm:esbuild` fetch in CI needs network** → pinned version +
  `deno.lock` + `DENO_DIR` cache in the CI job; dev machines hit the
  same DENO_DIR cache after first run.
- **Two-file confusion** (`.ts` source vs `.js` output) → sources only
  under `ui/src/`, output only under `src/static/`; `deno lint` rule +
  layering script enforce the direction of imports.
- **AGENTS.md "zero comments in JS"** → generated files are build
  artifacts (like `vendor/` blobs); esbuild emits them comment-free,
  authored comments stay in `.ts`.
- **Serving-contract regressions** → `tests/static_assets.rs` runs
  untouched in `cargo test`; MIME table needs `.ts` *never* served
  (sources live outside `src/static/`, so this holds by construction).

## 8. Open decisions

1. Emit path: same filename in `src/static/` (chosen — `index.html`
   and tests unchanged) vs a `src/static/gen/` subdir with rewritten
   script tags.
2. Sourcemaps: off (transfer budget) vs inline (debuggability of the
   emitted JS). Recommend off until budgets have headroom.
3. Trigger to revisit Vite + SFC: e.g. >40 components or template
   logic that `h()` makes unreadable. Not now.
4. `deno.lock` committed: yes (reproducible `npm:esbuild` fetch).

## 9. What TS does and does not buy: code volume and testing

Code volume — roughly neutral in source, less boilerplate in components:

- Vue prop declarations shrink: `props: { open: { type: Boolean, default:
  false } }` (10+ components in `vue-components.js`) becomes a typed props
  interface where the type replaces the runtime `type:` validator.
  `defineComponent` + the vendored `vue.d.ts` make `deno check` enforce
  props at compile time.
- Hand-written guards (`typeof x === "string"`, `Array.isArray`, `?? ""`)
  disappear where the value is already typed; they stay at trust
  boundaries (parsed fetch/SSE payloads) — deliberately, see `ui/src/types.ts`.
- TS annotations themselves add lines, so source LOC is not the win. The
  win is that types replace documentation: AGENTS.md §4 forbids comments
  in JS files, so types are the only way to make props and wire shapes
  self-describing.
- Emitted JS strips types and comments, so served bytes are slightly
  smaller; the phase-0 budgets still gate this.

Testing — yes, simpler, via three concrete mechanisms:

1. Tests import `.ts` sources directly under Deno (the existing
   `scripts/verify-*.ts` pattern). With `erasableSyntaxOnly` the esbuild
   emit is byte-equivalent to type-stripping, so testing the source IS
   testing the served artifact — no separate "test the build output"
   step, and no need to extract a module just to make it testable (the
   `chat-fork-core.js` extraction exists today precisely because plain
   `chat.js` was untestable).
2. Fixtures become compile-checked: the `history` fixture in
   `verify-chat-fork.ts` is validated against `ChatMessage[]` by
   `deno task ui:check`; a malformed fixture is a compile error, not a
   runtime test failure. Same for SSE / `/api/me` mocks once `types.ts`
   lands.
3. Refactors break every consumer at once: renaming a wire field fails
   `deno check` across components AND tests, so the UI and the tests
   cannot drift apart silently.

Caveats: TS moves failures from runtime to compile time; it does not
reduce the number of behavioral tests needed. The benefit only
materializes if `deno task ui:check` runs in CI (phase 0 item 6).
Untrusted server payloads still get a runtime parse/validate at the
boundary (`types.ts` + a small `parse*` function), never a blind `as` cast.

## 10. Validation checklist

- `deno task ui:check`, `ui:lint`, `ui:fmt --check` green.
- `deno task ui:build` then `git diff --exit-code` clean (the CI gate).
- `deno test scripts/` green — existing `verify-*.ts` keep passing;
  new tests import `ui/src/*.ts` directly.
- `cargo build --workspace --all-targets` with zero warnings;
  `cargo test -p nagent-server` green (serving contract unchanged);
  `cargo clippy` / `cargo fmt` per AGENTS.md §2 before any commit.
- `make ui-budget` (package H phase 0) still within budgets — the
  transpiled output must not grow the first-party transfer.
- Manual smoke via `make run`: login, send a chat message, streamed
  reply renders through the migrated component, fork button behaves per
  `verify-chat-fork.ts`.

# Frontend: author the Vue UI in TypeScript (Deno-only toolchain, no node/npm)

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §4.2 (2026-12-14) — purpose, constraints, phases 0–3, exclusions and
> open decisions live there. This annex retains the design detail not
> carried into the consolidated plan: target layout, binary
> prerequisites, and the code-volume/testing analysis. The full original
> is in the git history.

## Target setup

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
  untouched), comments stripped (artifact rule), no sourcemaps (budget
  first; open decision 2).
- Emitted files keep the **same path/name** as the hand-written JS they
  replace (`ui/src/chat-model-combo.ts` →
  `src/static/chat-model-combo.js`), so `index.html` script tags and
  `tests/static_assets.rs` need no change.
- `vendor/vue/vue.d.ts`: the type declarations shipped by
  `vue@3.5.47` (same version as the vendored bundle), recorded in
  `vendor/MANIFEST.json` with upstream URL + sha256.

## Binary prerequisites

| Need | Binary | Installed where | Notes |
|---|---|---|---|
| Typecheck / lint / fmt / test TS and JS | Deno >= 2.5 (2.9.8 present) | dev machine + CI job | already the project's JS toolchain for `scripts/verify-*.ts` |
| Transpile `.ts` -> served `.js` | esbuild, run as `deno run -A npm:esbuild@<pinned>` | DENO_DIR cache (~10 MB, one-time, network at first run) | no node/npm involved; version pinned in `deno.json`, integrity in `deno.lock`, DENO_DIR cached in CI |
| Runtime: browser, server, Docker image | none | — | unchanged: plain JS ESM + vendored Vue 3.5.47 |

## What TS does and does not buy: code volume and testing

Code volume — roughly neutral in source, less boilerplate in components:

- Vue prop declarations shrink: `props: { open: { type: Boolean, default:
  false } }` (10+ components in `vue-components.js`) becomes a typed props
  interface where the type replaces the runtime `type:` validator.
  `defineComponent` + the vendored `vue.d.ts` make `deno check` enforce
  props at compile time.
- Hand-written guards (`typeof x === "string"`, `Array.isArray`, `?? ""`)
  disappear where the value is already typed; they stay at trust
  boundaries (parsed fetch/SSE payloads) — deliberately, see
  `ui/src/types.ts`.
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
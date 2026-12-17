# Plan — per-provider wire rules: a `mistral.rs` module that owns its rules (abstraction over `provider.rs`)

> Status: **P0–P6 landed 2026-12-17** (P1–P4 committed as `2ea126c` +
> `ceed996`; P5, P6, §4.4 and the P3 send-helper consolidation in the
> uncommitted working tree, awaiting operator review — no commit
> without the operator's word). All §4 open decisions resolved:
> (1) temperature lock scoped to the Mistral dispatch; (2) Mistral 5
> reasoning families; (3) module-per-provider + exhaustive `match`
> dispatch; (4) error 3051 surfaced as the typed
> `temperature_controlled_by_reasoning` error + UI card; (5)
> temperature lock derived discovered-first from the card's
> `capabilities.reasoning`, families as fallback; (6) **in-memory TTL
> registry (operator choice, deviating from the table
> recommendation)** — keyed by normalized `base_url` so config changes
> move namespace naturally and no dangling data survives; 24 h TTL,
> re-populated by every listing fetch; (7) preview badge derived from
> the card's `released_at` recency (90-day window); (8) reasoning
> **submenu only** — the composer's `#chat-reasoning` select is
> deleted, no fallback select (operator choice, deviating from the
> submenu-first-with-fallback recommendation). P6 landed as: per-model
> reasoning submenu in the model dropdown (chevron on capable rows
> only, levels filtered by the capability hint, « default » badge on
> `[llm].reasoning_default`), per-model prefs
> (`nagent.chat.reasoningLevel.<fullId>`, legacy global key read as
> fallback), display names + preview badge from the discovered cards,
> « More models… » → Settings → LLM, « Managed by <provider> »
> footer, i18n labels (en/fr). The P3 send-helper landed as
> `nagent-server/src/llm/send.rs` (`translate` + `chat_request`),
> migrated onto adjudication, blueprint `llm` nodes, the compaction
> summarizer, the subtask runner and the tool-loop rounds; the proxy
> round 0 keeps its client-header forwarding. Operator review during
> P5: the context-window probes moved out of `context_window.rs` into
> the provider modules (`probe_context_window` on each of
> `ollama`/`openai`/`mistral`/`anthropic`, dispatched exhaustively) —
> same ownership rule as the wire rules. Verified: fmt, clippy zero
> warnings, `nagent-llm` 188 tests, `llm_proxy` 38, `features` 10,
> `static_assets` 66 (incl. the submenu + typed-error guards),
> `blueprints_e2e` 25, `chat_compaction_e2e` 2,
> `chat_context_rebuild_e2e` 7, `chat_reasoning_persist_e2e` 2,
> `llm_providers_e2e` 6, `nagent-server --lib` 620.
>
> Previous status: **P0–P4 landed 2026-12-17** (uncommitted working
> tree at the time).
>
> Original proposal: proposed 2026-12-17 against HEAD `4d72a80`, on top of the
> uncommitted working-tree fixes (temperature lock for the Mistral 5
> family, `stream_options` gated on `stream: true`, readable blueprint
> run errors, chat error-path hardening). Those fixes stay as they are;
> this plan reorganizes *where the rules live* so the next one cannot
> drift per call site again.
>
> Goal: every wire rule (request-body adaptation, URL, auth headers,
> response/error detection, per-model capability families) is **owned by
> the provider module** that needs it — Mistral gets its own
> `crates/nagent-llm/src/mistral.rs` the way `anthropic.rs` already owns
> the Anthropic wire — and the dispatch from `LlmProvider` to the rule
> set is **exhaustive**, so "the chosen provider's rules are the ones
> applied" is enforced by the type system, not by convention.

## 0. Current state (verified 2026-12-17)

- `crates/nagent-llm/src/provider.rs` holds **all** OpenAI-compatible
  adaptation in one `match cfg.provider` with two arms: `Ollama` and
  "everything else" (`OpenAiCompatible | Mistral | Anthropic`). The
  Mistral-specific rules added this session live there, mixed with the
  generic ones:
  - `TEMPERATURE_LOCKED_FAMILIES` (`mistral-5*` / `mistral5*`) + drop
    logic — Mistral-only, but applied for **every** provider today
    (model-id-based, so a gateway serving the same id is covered; that
    property must be preserved or explicitly re-decided).
  - `stream_options` gating on `stream == true` — generic strict-API
    hygiene, currently in the shared arm.
- `crates/nagent-llm/src/anthropic.rs` (728 lines) is the precedent the
  user wants replicated: it owns `wire_format`, `request_url`,
  `auth_headers`, `ANTHROPIC_REASONING_FAMILIES`, `to_anthropic_body`,
  `wrap_stream` (response translation). Mistral has **no** equivalent
  module today.
- Call sites that build an upstream chat body:
  `llm/proxy/mod.rs` (round 0), `llm/tool_loop.rs:679` (rounds 1+),
  `llm/subtask.rs:85`, `blueprints/runtime.rs:775` — all call
  `adapt_request_body`; **bypasses**: `llm/tool_loop.rs:330`
  (compaction summary) and `consolidation/adjudication.rs:120` build
  their own body and never call the adapter (they also each duplicate
  the `wire_format`/`auth_headers`/`request_url` dance).
- Per-model knowledge already exists as family-pattern lists
  (`OPENAI_REASONING_FAMILIES`, `ANTHROPIC_REASONING_FAMILIES`,
  operator `[llm].reasoning_models` map, `model_matches_pattern`
  glob). Mistral 5 is **not** in any reasoning family today, so a
  `reasoning.level` request for `mistral-5` fails open even though the
  upstream clearly speaks `reasoning_effort` (error 3051 says
  temperature "is controlled by reasoning_effort for this model").
- Error detection (`client.rs::detect_model_not_found`,
  `detect_context_exceeded`) is generic and shared; Mistral's own error
  codes (3051 temperature-locked, 3230 message-order) are only known
  implicitly via `sanitize_messages` comments.
- Layering constraint (machine-checked by
  `crates/nagent-server/tests/layering.rs`): `nagent-llm` may depend on
  `nagent-support` only among internal crates. Any new module must
  respect that.

## 1. Target shape

### 1.1 One module per provider, rules owned by the provider

```
crates/nagent-llm/src/
  provider.rs      — shared helpers ONLY: ReasoningLevel, glob matcher,
                     sanitize_messages (default), upstream_url,
                     the dispatch entry points
  openai.rs        — NEW: the generic OpenAI-compatible wire (default)
  ollama.rs        — NEW: options.num_predict/num_ctx, no stream_options,
                     reasoning_effort "none" off-dialect, num_ctx nudge
  mistral.rs       — NEW: owns every Mistral rule (see §1.2)
  anthropic.rs     — existing; becomes the Anthropic impl of the same
                     abstraction (no behavior change)
```

### 1.2 What `mistral.rs` owns (moved from `provider.rs`, plus new)

- `MISTRAL_TEMPERATURE_LOCKED_FAMILIES` (`mistral-5*`, `mistral5*`) and
  the drop rule — **scoped to the Mistral provider dispatch** (see the
  open decision in §4 about gateway-served ids).
- `MISTRAL_REASONING_FAMILIES` (`mistral-5*`, `mistral5*`) — NEW: so
  `reasoning.level` maps to `reasoning_effort` for Mistral 5 instead of
  failing open. **Behavior change — human gate.**
- `stream_options` policy for Mistral: inject `include_usage` only when
  `stream == true`, strip otherwise (the rule that broke blueprints).
- `max_tokens` injection + `options` strip (Mistral arm of today's
  shared arm).
- Mistral error-code knowledge: `detect_error(status, body)` hook
  recognizing 3051 (temperature locked — surface as a first-class,
  actionable error instead of a raw 400) and 3230 (message order —
  already prevented by `sanitize_messages`; the detector documents the
  pairing), delegating model-not-found / context-exceeded to the shared
  detectors in `client.rs`.
- Mistral strictness notes currently buried in `sanitize_messages`
  doc comments (assistant content/tool_calls, tool pairing) — the
  sanitizer stays shared by default, but the Mistral module owns the
  decision to apply it.

### 1.3 The abstraction

A trait with **default methods = today's generic behavior**, so a
provider only overrides what differs:

```rust
pub trait ProviderWire {
    fn adapt_request_body(&self, body: &mut Value, cfg: &LlmConfig) { /* generic */ }
    fn request_url(&self, cfg: &LlmConfig) -> String { /* upstream_url */ }
    fn auth_headers(&self, cfg: &LlmConfig) -> Vec<(HeaderName, HeaderValue)> { /* bearer */ }
    fn reasoning_families(&self) -> &[&str] { &[] }
    fn detect_error(&self, status: StatusCode, body: &str) -> Option<WireError> { /* generic detectors */ }
    // ...
}
```

Dispatch is an **exhaustive match on `LlmProvider`** at the single
entry point (`provider::wire(cfg) -> impl ProviderWire` or an enum):
adding a `LlmProvider` variant without wiring its rule set is a
compile error — that is the "on s'assure que les bonnes règles sont
appliquées" guarantee. `reasoning_capability_hint` and the operator
`[llm].reasoning_models` map stay additive on top of each provider's
own families, exactly as today.

Non-goal: no `dyn` at hot call sites if an enum dispatch is cleaner —
pick whichever matches the codebase style; the exhaustiveness
guarantee is the requirement, not the mechanism.

## 2. Phases (each = one commit, human gate between)

- **P0 — Ratify this plan.** Human gate: approve the target shape, the
  Mistral 5 reasoning-family behavior change (§1.2), and the
  temperature-lock scoping decision (§4).
- **P1 — `mistral.rs` extraction, zero behavior change.** Move the
  Mistral rules out of `provider.rs` into `mistral.rs` behind the same
  `adapt_request_body` signature; all 161 `nagent-llm` tests +
  `llm_proxy` / `blueprints_e2e` stay green. Pure move.
- **P2 — The abstraction + exhaustive dispatch.** Introduce
  `ProviderWire` (defaults = generic), `openai.rs` / `ollama.rs` /
  `mistral.rs` impls, `anthropic.rs` adapted to the trait; dispatch
  match exhaustive over `LlmProvider`. Call sites unchanged
  (they still call `adapt_request_body`, which now delegates).
- **P3 — Close the bypasses.** Route compaction (`tool_loop.rs:330`)
  and adjudication (`consolidation/adjudication.rs`) through the same
  adapter + a single send helper (url/headers/translation in one
  place), so no call site can skip the provider's rules again.
- **P4 — The invariant matrix + docs.** Cross-provider test matrix
  (see §3) and doc sync: `docs/llm-configuration.md`,
  `docs/architecture.md` (the `nagent-llm` row), and the module map.
- **P5 — Capability registry** (§6): discover per-model capabilities
  from the providers' listing APIs where they expose them (Mistral
  does), persist them per (provider, model), and let the wire rules
  and the UI consume the registry instead of hardcoded families only.
- **P6 — Model selector UI redesign** (§7): modern dropdown with
  provider subsections and a per-model reasoning-level submenu driven
  by the registry.

## 3. The regression net (P4, but written first in P1/P2)

One matrix test over `provider × {stream:true,false} × model
{mistral-5, mistral-5-nano, mistral-small-latest, gpt-4o, qwen3:32b,
claude-sonnet-4-5} × {temperature set/unset}` asserting the wire
contract, per provider module:

- `stream_options` present ⟺ `stream == true` (and only for providers
  that want usage);
- `temperature` absent for locked families, preserved otherwise;
- `options` absent outside Ollama; `max_tokens` per provider knob;
- `reasoning` never on a non-Anthropic wire; `reasoning_effort` only
  for mapped families (including Mistral 5 after P0 ratification);
- messages sanitized (no empty assistant, no orphan tool rows).

Each provider module also keeps its own unit tests next to its rules
(the `anthropic.rs` pattern), so a rule and its test live in the same
file.

## 4. Open decisions for the human gate (P0)

1. **Temperature-lock scoping.** Today the drop is model-id-based and
   applies for every provider (covers Mistral-compatible gateways).
   Scoping it to the Mistral dispatch is cleaner ownership but loses
   the gateway case unless the gateway declares `provider = "mistral"`.
   Recommendation: scope to the Mistral provider **and** keep an
   operator escape hatch (`[llm].reasoning_models`-style map or a
   dedicated `[llm].temperature_locked_models` list) for gateways.
2. **Mistral 5 reasoning families** (§1.2): adding `mistral-5*` to the
   Mistral reasoning map changes behavior (reasoning levels now reach
   the upstream as `reasoning_effort`). Recommend yes — the upstream
   documents the knob — but it is a ratified behavior change.
3. **Trait vs enum dispatch** (§1.3): recommend trait with defaults +
   exhaustive enum at the boundary; confirm style preference.
4. **Error 3051 surfacing**: turn the temperature-locked 400 into a
   structured, actionable error (like `model_not_found` gets the picker
   treatment) — recommend yes, in P2/P3.
5. **Temperature-lock derivation** (§6): derive the lock from the
   discovered Mistral model card (`capabilities.reasoning` /
   `default_model_temperature`) instead of hardcoded families, with the
   families as fallback for gateways that return bare ids — recommend
   yes, discovered-first.
6. **Registry storage** (§6): new `llm_model_capabilities` table vs
   in-memory TTL cache — recommend the table (the requirement is to
   *record* the right parameters per provider and model, surviving
   restarts), cache acceptable as a v1 step.
7. **"Aperçu"/Preview badge source** (§7): Mistral model cards carry
   no explicit preview flag — derive from `released_at` recency, an
   operator list, or drop the badge in v1 — open.
8. **Reasoning submenu vs composer select** (§7): replace the separate
   `#chat-reasoning` composer select with the per-model submenu, or
   keep the select as fallback for models whose capabilities are
   unknown — recommend submenu-first with select fallback.

## 5. Risks / notes

- `provider.rs` is imported by 5+ call sites in `nagent-server`
  (`adapt_request_body`, `upstream_url`, `reasoning_capability_hint`,
  `inject_ollama_num_*`); P1/P2 must keep those signatures stable or
  migrate them in the same commit.
- The uncommitted working-tree fixes are the baseline; P1 starts from
  them, not from HEAD.
- AGENTS.md §5: any user-visible knob change lands with doc updates in
  the same commit; §2: zero warnings, fmt, clippy, tests before each
  phase commit; §7: no commit/push without explicit instruction.

## 6. Capability discovery — what the listing APIs actually expose (researched 2026-12-17)

Question asked: *can we know which model thinks what (and its
temperature policy) from the model-listing APIs, so the right
parameters get recorded per provider and model?*

| Provider | Listing endpoint | Reasoning exposed? | Temperature exposed? | Context window? |
| --- | --- | --- | --- | --- |
| **Mistral** | `GET /v1/models` → `data[]` of `BaseModelCard` | **YES** — `capabilities.reasoning` (bool), plus `function_calling`, `vision`, `ocr`, `completion_chat`, `embedding`, `classification`, `moderation`, `audio*` | **YES** — `default_model_temperature` (number \| null); reasoning models lock temperature (error 3051: "controlled by reasoning_effort") | **YES** — `max_context_length` (int, default 32768) |
| OpenAI | `GET /v1/models` | NO — `id`/`object`/`created`/`owned_by` only | NO | NO |
| Anthropic | `GET /v1/models` | NO — `id`/`type`/`display_name`/`created_at` only (extended thinking is per-family knowledge) | NO | NO |
| Ollama | `GET /api/tags` / `/v1/models` | NO reliable field — capability exposure is an open feature request (ollama/ollama#14964; PR #18473 "expose supported thinking levels" is recent); `think` is a per-request knob for capable models | NO | partial (`/api/show` details) |

Also on the Mistral card, useful for the UI and the wire: `name`,
`description`, `aliases`, `released_at`, `deprecation` +
`deprecation_replacement_model`, `owned_by`.

**Consequence**: Mistral is the one provider where "which model thinks
what" is *discoverable*; for the others the built-in family maps (owned
by each provider module per §1) + the operator map remain the source.
Today `fetch_upstream_model_list` (`llm/proxy/mod.rs:825`) reduces the
upstream response to `Vec<String>` (ids only) — all card fields are
discarded.

### 6.1 Proposal: a per-(provider, model) capability registry

```rust
pub struct ModelCapabilities {
    pub reasoning: Option<ReasoningSupport>, // levels + default level
    pub temperature: TemperaturePolicy,     // allowed / locked / default value
    pub max_context_length: Option<u32>,
    pub function_calling: bool,
    pub vision: bool,
    pub source: CapabilitySource,           // Discovered | Operator | Builtin
    pub fetched_at: Option<DateTime<Utc>>,
}
```

- **Storage**: new `llm_model_capabilities` table (migration), keyed
  `(provider_id, model_id)`, JSON capabilities column + `fetched_at`;
  refreshed with a TTL (e.g. 24 h) from the features fetch (already
  bounded by `UPSTREAM_MODELS_TIMEOUT = 3 s`). Per-user providers keyed
  by provider name. This is the "enregistre les bons paramètres par
  fournisseur et modèle" requirement.
- **Resolution order**: Discovered (fresh card) > operator map
  (`[llm].reasoning_models` + a new temperature-lock list) > built-in
  families (provider modules, §1) > unknown → fail open (current
  behavior, UI shows every level with no badge).
- **Wire rules consume the registry** (P5): the temperature lock becomes
  `registry.temperature.locked` — for Mistral derived from the
  discovered card (`capabilities.reasoning == true` ⇒ temperature
  controlled by `reasoning_effort`, cf. error 3051; `default_model_temperature`
  gives the model's default) with the hardcoded families as fallback;
  `context_window.rs` can consume `max_context_length` instead of
  guessing; `reasoning_capability_hint` reads the registry first.
- **Fetch change**: `fetch_upstream_model_list` returns full cards
  (`Vec<ModelCard>`), not ids; `features.rs` annotates each
  `ModelEntry` from the registry (see §7).

## 7. Model selector UI redesign (reference: the Mistral Le Chat picker photo)

Current state: `static/chat-model-combo.js` (162 lines) — a button +
dropdown with a filter input, provider group headers and plain option
rows; the reasoning level is chosen in a **separate** `#chat-reasoning`
select in the composer (`chat-composer-view.js`), fed by
`chat/reasoning-caps.js` from the `reasoning.levels` hint the server
already annotates in `GET /api/features` (`ModelEntry.reasoning`).

Target (photo): one modern dropdown —

- **Provider subsections** kept (today's `llm_model_groups` headers).
- **Model rows**: icon, display name (`name` from the Mistral card when
  available, else id), an optional badge (e.g. "Aperçu" — see open
  decision 7), and a **chevron `>` on reasoning-capable rows only**.
- **Reasoning submenu**: clicking the chevron opens a nested menu with
  the levels the registry knows for that model (photo: Faible /
  Élevé "par défaut" / Max → map to wire `low`/`medium`/`high`, plus
  `off`/`auto`; the "par défaut" badge marks `[llm].reasoning_default`).
  Rows whose model has no known reasoning support get no chevron and no
  submenu — the selector adapts to what is known, per the requirement.
- **"Plus de modèles" row** → opens the full list (expanded dropdown or
  Settings → LLM).
- **Footer** "Géré par \<provider\>".
- Labels go through the existing `i18n/` layer (the photo is French;
  the repo ships `i18n.js` + `i18n/` dictionaries).
- Data flow: `features.rs::ModelEntry` gains a `capabilities` object
  (reasoning levels + default, temperature policy, badges,
  `max_context_length`) filled from the registry (§6); `reasoning-caps.js`
  consumes it; the composer's separate reasoning select becomes the
  fallback for unknown-capability models (open decision 8).
- Zero comments in JS (repo rule); component tests where the harness
  allows, plus the `static_assets.rs` guard style for the wiring.

## 8. Context-fill % in the chat header (user request, 2026-12-17)

Request: *if we know the max context sizes, display the % of context
filled in the chat, at the top with the other statuses.*

**Current state (verified 2026-12-17) — the indicator already exists**:

- `index.html:816` — `#chat-context-pill` sits in the chat header next
  to the model picker; `chat/context-pill.js` renders
  `ctx 12.4k / 32k · 38%` plus a thin fill bar, tones neutral (<80 %) /
  warn (80–95 %) / critical (≥95 %), a `~` prefix when the token count
  is estimated (upstream reported no `usage` → chars/4 fallback), and
  click-to-compact when the event carries `suggest_compact`.
- Fed by the `context_usage` SSE event (stream.js handles it); gated by
  `[llm].context_usage_in_ui` (env `LLM_CONTEXT_USAGE_IN_UI`,
  **default `true`** per `docs/llm-configuration.md`).
- The **window denominator** comes from
  `context_window.rs::resolve_context_window`: config map
  `[llm].model_context_lengths` > probe > configured fallback, TTL
  cached. It does **not** use the upstream model card — when the window
  is unknown the pill shows no `/ window` and no `%`.

**Proposal (fold into P5/P6, no new phase)**:

1. Registry `max_context_length` (§6, exact on Mistral cards) becomes a
   first-class source in `resolve_context_window`, ahead of the config
   map: Discovered > config map > probe > fallback. The `context_usage`
   event already carries `window`/`pct`, so the pill needs no change —
   the % simply becomes exact per model instead of estimated.
2. Keep the header pill as the always-visible status (it is already
   "en haut avec les autres status"); optionally mirror the same % on
   the model row in the redesigned dropdown (P6) so the user sees it
   while picking a model.
3. If the pill is not visible in a given setup, the causes to check
   are: `LLM_CONTEXT_USAGE_IN_UI=false`, or an upstream that reports no
   `usage` object (the `stream_options.include_usage` ask — kept for
   `stream: true` by the P1–P4 work — is what makes hosted APIs emit
   it); in that case the pill falls back to the `~` estimated mode.

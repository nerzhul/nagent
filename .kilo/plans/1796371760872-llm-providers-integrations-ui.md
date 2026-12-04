# Plan — LLM providers: integrations-style UI with featured providers + custom OpenAI-compatible entries

Status: **ready to implement — decisions locked** (defaults confirmed: featured =
OpenAI / Anthropic / Mistral; custom kind = new `openai_compatible` registry kind;
placement = settings LLM tab only, no chat-drawer mirror).

Execute phases in order. Each item lists the file, the anchor, and the exact
change so implementation is mechanical.

## 0. Ground truth (read at planning, HEAD 2026-12-02)

- Per-user provider registry: `crates/nagent-server/src/llm/providers.rs`.
  `PROVIDER_KINDS: [&str; 4] = ["openai", "anthropic", "mistral", "ollama"]`
  (`:46`), `validate_body` (`:252`), `update_provider` (`:412`), slug rule
  `is_valid_provider_name` (`:49`). CRUD routes `/api/llm/providers*` already
  complete: list/create/patch/delete/probe-models/internal-models.
- **Key discovery**: `llm/resolve.rs:62` `kind_to_provider` maps *any* unknown
  kind to `LlmProvider::OpenAiCompatible` via the `_ =>` arm — a new
  `openai_compatible` kind works in the proxy with **zero** resolve changes.
  `config/llm.rs:83` `LlmProvider` enum already has `OpenAiCompatible`
  (`parse` accepts `openai-compatible`/`openai_compatible`, `:101`).
- The proxy body-tuning match (`llm/provider.rs:38`) keys off
  `cfg.provider`: `Ollama` gets the two injections, everything else shares
  the generic arm — the new kind must land on that generic arm (it does,
  via `OpenAiCompatible`).
- UI today: `static/llm-providers-settings.js` (359 lines): flat
  `#llm-providers-list` + one always-visible add form
  (`#llm-provider-add-form`), `KIND_BASE_URL` map (`:6`),
  `applyKindDefaults()` locks base_url except ollama, `editProvider()`,
  `submitForm()`, probe flow `POST /api/llm/providers/probe-models`.
  Mounted in `index.html` inside `#settings-llm` at the
  `settings-row llm-providers-block` div (`:940`-ish block, list at
  `:949`, form + status `:950-960`).
- Visual to clone: `static/integrations.js` `renderIntegrationRow`
  (`:140`) / `renderSettingsIntegrationRow` (`:183`), card classes
  `chat-integration*` / `settings-*`, per-field `filled` state,
  edit-modal refetch pattern, empty-state `chat-integrations-empty`.

## 1. Server — `openai_compatible` kind + provider catalog (small)

### 1.1 `crates/nagent-server/src/llm/providers.rs`

- `PROVIDER_KINDS` → `[&str; 5]`, append `"openai_compatible"`. Update the
  doc comment on the const: `openai_compatible` = user-supplied base_url
  speaking the OpenAI wire protocol (OpenRouter, Groq, vLLM, LiteLLM, …);
  `api_key` optional (self-hosted endpoints may have none).
- `llm/resolve.rs:62` `kind_to_provider`: add an explicit
  `"openai_compatible" => LlmProvider::OpenAiCompatible,` arm above the
  catch-all (the catch-all already handles it; the explicit arm is
  documentation and survives future arm reorderings).
- **No** change to `validate_body` / `update_provider`: `base_url` is
  already mandatory + length-checked for every kind; `api_key` is already
  optional (`store_api_key` no-ops on `None`). Hosted kinds keep their
  fixed base_url only through the UI, not the API — document that in the
  `PROVIDER_KINDS` comment, do not add per-kind API validation.

### 1.2 Provider catalog — `crates/nagent-server/src/llm/providers.rs`

Add a serde-serializable const served to the UI so kind / base_url /
labels never drift between server and JS:

```rust
/// Catalog entry behind the featured cards + the "Add custom" flow.
#[derive(Serialize)]
pub struct ProviderCatalogEntry {
    pub id: &'static str,        // featured card id / form prefill kind
    pub label: &'static str,
    pub base_url: &'static str,  // empty for openai_compatible (user supplies)
    pub editable_base_url: bool,
    pub key_hint: &'static str,  // placeholder text for the key field
    pub docs_url: &'static str,
}

pub const PROVIDER_CATALOG: [ProviderCatalogEntry; 4] = [
    /* openai */             base_url "https://api.openai.com/v1",     editable false, key_hint "sk-…",
    /* anthropic */          base_url "https://api.anthropic.com",     editable false, key_hint "sk-ant-…",
    /* mistral */            base_url "https://api.mistral.ai/v1",     editable false, key_hint "…",
    /* openai_compatible */  base_url "",                              editable true,  key_hint "API key (optional for self-hosted)",
];
```

Ollama stays **out** of the featured row (it is a local endpoint, not a
hosted provider); it remains selectable in the existing kind dropdown of
the custom form.

### 1.3 Route

- `GET /api/llm/providers/catalog` → `Json(json!(PROVIDER_CATALOG))`,
  auth-inherited like `list_providers`, no CSRF (read-only). Wire it in
  the existing router at the bottom of `providers.rs` (follow the
  `get(list_providers)` pattern).

### 1.4 Tests (`providers.rs` `#[cfg(test)]` mod, or `testing.rs` harness where the existing provider tests live)

- create with `kind: "openai_compatible"`, custom base_url, no api_key →
  201, `has_api_key: false`;
- create with `kind: "openai_compatible"` and empty base_url → 400;
- 409 duplicate name unchanged for the new kind;
- `resolve_upstream("my-vllm/model-x")` resolves a row of the new kind
  with `cfg.provider == LlmProvider::OpenAiCompatible` and the row's
  base_url;
- catalog route: 200 + 4 entries, no key material in the payload.

## 2. UI — integrations-style providers panel

Rewrite the **render** half of `static/llm-providers-settings.js`; keep
`api()`, `csrfHeaders`, `parseVisible`, `fillModelChoices`,
`collectVisibleModels`, `listModels`, `submitForm`, `editProvider`
logic intact — only `renderProviders` and the surrounding HTML change.

### 2.1 `static/index.html` (inside `#settings-llm`, `llm-providers-block`)

Replace the block's contents with:

```html
<div class="settings-row llm-providers-block">
  <h4 class="settings-subtitle">LLM providers</h4>
  <p class="settings-section-help"> …keep current copy… </p>
  <ul id="llm-providers-featured" class="llm-providers-featured settings-integrations-list"></ul>
  <div class="llm-providers-custom-head">
    <h4 class="settings-subtitle">OpenAI-compatible providers</h4>
    <button id="llm-provider-add-custom" type="button" class="ghost">Add custom</button>
  </div>
  <ul id="llm-providers-list" class="llm-providers-list"></ul>
  <!-- existing add form + status, unchanged ids, initially hidden -->
</div>
```

- The existing form (`#llm-provider-add-form`) and
  `#llm-providers-status` stay, but the form gets `hidden` and is
  shown by the featured/custom buttons (modal-less inline reveal, same
  pattern as the integrations edit flow). All existing ids preserved —
  `formEls()` and every handler keep working.
- Reuse existing classes (`settings-integrations-list`,
  `chat-integrations-empty`, `settings-subtitle`, `ghost`, `danger`);
  add CSS **only** for `.llm-providers-featured` /
  `.llm-providers-custom-head` if a quick check against `style.css`
  shows no suitable class — prefer zero new CSS.
- Zero comments in the HTML/JS edit (AGENTS.md §4) — delete, don't
  carry over, any comment the rewrite touches.

### 2.2 `static/llm-providers-settings.js`

- Delete the local `KIND_BASE_URL` map; fetch the catalog once:

```js
const CATALOG = [
  { id: "openai", label: "OpenAI", base_url: "https://api.openai.com/v1", editable: false, key_hint: "sk-…", docs_url: "…" },
  { id: "anthropic", label: "Anthropic", base_url: "https://api.anthropic.com", editable: false, key_hint: "sk-ant-…", docs_url: "…" },
  { id: "mistral", label: "Mistral", base_url: "https://api.mistral.ai/v1", editable: false, key_hint: "…", docs_url: "…" },
  { id: "openai_compatible", label: "OpenAI-compatible", base_url: "", editable: true, key_hint: "API key (optional for self-hosted)", docs_url: "…" },
];
```
  (Embedded copy keeps the JS simple; §1.2's route exists so a later
  change can switch to fetch without re-touching the UI layout. Note
  the fallback const must mirror `PROVIDER_CATALOG` — comment states
  that.)

- New `renderFeatured(providers)`: one `<li>` per catalog entry,
  integrations-row classes, showing label + state derived from
  `providersCache`:
  - matching row by `kind` (+ hosted base_url): `key saved` /
    `not configured` / `disabled` badge;
  - button: `Edit` when a matching user or internal row exists
    (delegates to the existing `editProvider(id)`),
    `Add` otherwise → `openFormForKind(entry.id)` prefills kind +
    base_url (locked read-only via `applyKindDefaults`) and focuses
    `#llm-provider-api-key`.
- `renderProviders` splits:
  - rows with `kind === "openai_compatible"` (any scope) render into
    `#llm-providers-list` in the `renderIntegrationRow` card style:
    `name · base_url · default_model · N models visible · key/no key`,
    Edit + Delete (`scope === "user"` only — rule unchanged);
  - `internal` and boot-scope rows of hosted kinds are represented by
    their featured card state, **not** as separate rows;
  - custom empty state: `chat-integrations-empty` li + the `Add custom`
    CTA is the primary action ("first provider" is just the standard
    add flow — no special case).
- `openFormForKind(kind)`: unhide the form, set `#llm-provider-kind`,
  call `applyKindDefaults()`, for `openai_compatible` also unlock
  `baseUrl` (same branch ollama uses today) and focus the key field.
- Redaction (AGENTS.md §6): key field stays `type=password`,
  `has_api_key` remains the only signal, `editProvider` keeps clearing
  the key input — no key value is ever re-rendered. Assert the rendered
  list HTML never contains the key in the new tests below.

### 2.3 No other JS touched

`chat.js` reads grouped `llm_models` from `/api/features` — unaffected.
`resolve.rs` mapping unchanged (§1.1).

## 3. Tests, checks, doc sync

- `cargo fmt`; `cargo build --all-targets --all-features` zero warnings;
  `cargo clippy` clean; `cargo test --workspace`; `cargo audit`.
- New backend tests listed in §1.4. If the repo has a JS test harness,
  add a render snapshot test asserting: featured section has 3 cards
  (OpenAI / Anthropic / Mistral), custom list renders an
  `openai_compatible` row, and no `api_key` value appears in the
  rendered HTML; otherwise verify manually and say so.
- Doc sync (AGENTS.md §5) in the same change:
  - `README.md` / docs section on per-user LLM providers: document the
    `openai_compatible` kind, free-form base_url, optional api_key;
  - `docs/architecture.md` if it enumerates the provider kinds;
  - `examples/*.toml` only if user-provider kinds appear there
    (boot `[llm]` already documents `openai-compatible` — unchanged).

## 4. Not in scope

- No chat-drawer mirror of the panel; no new `google` kind; no
  change to the internal-override surface; no per-kind API-side
  base_url locking (UI-only concern); no commit without an explicit
  user instruction (AGENTS.md §7).

## 5. Risks

- `kind_to_provider` catch-all means a typo'd kind silently becomes
  OpenAiCompatible — acceptable (pre-existing), the new explicit arm
  only documents the intended mapping.
- The embedded `CATALOG` const in JS must stay in sync with
  `PROVIDER_CATALOG`; the catalog route is the escape hatch, noted in
  a comment on the const.
- Ollama body injections (`inject_ollama_num_predict/ctx`) key off
  `LlmProvider::Ollama` — untouched by this change; the
  `openai_compatible` kind lands on the generic arm by construction.

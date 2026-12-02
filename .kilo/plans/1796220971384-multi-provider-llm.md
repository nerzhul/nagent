# Plan — multi-provider LLM: `internal` default + per-user providers, filterable model list

Status: proposed, not started (2026-12-02, HEAD `3c47f9c`).

Decisions locked with the user on 2026-12-02:
- The instance-global provider is named **`internal`**; per-user
  providers are user-named. Both share one generic config type and
  both are visible in the chat model list.
- `visible_models` (all | list) is a **display filter only**: hidden
  models stay callable through the API via their `provider/model`
  full id — the filter never blocks a request.
- The chat model selector is a **filterable list** (text field) whose
  filter matches both the model name and the provider name.
- Builds become generic: the `*-mistral` Makefile targets / k8s
  overlay lose their meaning and are removed. Only TTS/STT variants
  (`BACKEND=mock|whisper`, agent features) remain as build knobs.

## 1. Goal

Keep the boot-time default provider (renamed `internal` in the UI/API
vocabulary) and let each user register additional LLM providers
(OpenAI/ChatGPT, Anthropic, Mistral, or any OpenAI-compatible local
server such as Ollama/vLLM/llama.cpp). The chat UI shows all visible
providers in one filterable, provider-grouped model list; each chat
session remembers the provider it was started with.

Non-goals: per-request fallback chains between providers; changing the
exposed wire protocol (still OpenAI-shaped `/v1/chat/completions`).

## 2. Data model

One generic type for both scopes:

```
LlmProviderConfig {
    id: String,                    // "internal" | user-chosen name
    scope: "internal" | "user",
    label: String,                 // shown in the UI, e.g. "Internal (Mistral)"
    kind: openai | anthropic | mistral | ollama,
    base_url: String,
    default_model: String,
    visible_models: All | List([model_id]),   // display filter, see §5
    api_key: vault reference,      // never plaintext, never logged (AGENTS.md §6)
}
```

- `internal`: derived from the existing `[llm]` / `LLM_*` boot config
  (`crates/nagent-server/src/config/llm.rs`). Fixed id `internal`,
  not deletable, not user-editable through the API. `visible_models`
  for `internal` lives in TOML: `[llm].visible_models = "all" | [...]`.
- `user`: new table `llm_providers (id, user_id, name, kind, base_url,
  default_model, visible_models, enabled, created_at)`; the API key
  goes to the credentials vault (`EncryptedSecret`) under a
  `CredentialsKey::LlmProvider(user_id, name)`.

## 3. Proxy routing

- Introduce `trait LlmBackend { chat_completions(...); list_models(); }`
  in `crates/nagent-server/src/llm/`. Implementations:
  - `OpenAiLike` (kinds `openai`, `mistral`, `ollama`): today's
    verbatim forward + `provider::adapt_request_body`, generalized.
  - `Anthropic`: translates the inbound OpenAI-shaped request to
    `/v1/messages` (`system` split out, `max_tokens` required,
    `x-api-key` auth) and re-emits Anthropic SSE events as
    OpenAI-shaped chunks, so the frontend and `tool_loop.rs` stay
    unchanged.
- Provider selection per request on `/v1/chat/completions`:
  header `x-llm-provider: <id>` **or** `model: "<provider>/<model>"`
  full id; absent → `internal`. `chat_sessions.llm_provider`
  (nullable, NULL = internal) persists the chat's provider.
- `GET /v1/models` and the `llm_models` field of `/api/features`
  aggregate all of the caller's providers (internal + enabled user
  providers), grouped (see §5).

## 4. API surface

```
GET    /api/llm/providers            → list (internal first, then user's), api_key as "<redacted>"/set flag
POST   /api/llm/providers            → create user provider (api_key write-only)
PATCH  /api/llm/providers/:id        → update (incl. visible_models all|list)
DELETE /api/llm/providers/:id        → delete (refused for "internal")
```

## 5. Model list & UI filter semantics

`/api/features` `llm_models` becomes grouped:

```json
"llm_models": [
  { "provider": "internal", "scope": "internal", "label": "Internal (Mistral)", "kind": "mistral",
    "models": [ { "id": "mistral-small-latest", "full_id": "internal/mistral-small-latest" } ] },
  { "provider": "perso-openai", "scope": "user", "label": "perso-openai", "kind": "openai",
    "models": [ { "id": "gpt-4o", "full_id": "perso-openai/gpt-4o" } ] }
]
```

- `visible_models` is applied when building this list (per provider),
  so the chat selector only shows allowed models. It is a **display
  filter only**: `/v1/chat/completions` still accepts any
  `full_id`/`x-llm-provider` combination the provider can serve.
- Chat UI (`static/chat.js`, replaces `<select id="chat-model">`
  painted at `chat.js` `loadModels`): a combobox with a **text filter
  field**; the filter matches model name *and* provider name (typing
  `mistral` shows the whole internal group). Entries carry a visible
  provider badge (distinct styling for `internal` vs user providers),
  list grouped by provider with group headers. The selected
  `full_id` is what the request sends.
- Settings UI: provider CRUD + `visible_models` editor (`all` or an
  explicit multi-select fed by the upstream `/v1/models`).

## 6. Build / deploy cleanup

- `Makefile`: delete `run-mistral`, `docker-build-mistral`,
  `docker-buildx-mistral`, `docker-push-mistral`,
  `kustomize-build-mistral`, `kustomize-dry-mistral`, `apply-mistral`
  and the `K8S_MISTRAL` variable; delete `deploy/k8s/overlays/mistral`.
- `Dockerfile`: no LLM-related change (proxy already in every build).
- The provider is purely runtime config from now on; docs
  (`README.md`, `docs/`, `AGENTS.md` §5 surfaces) updated in the same
  commit as the code that changes the surface.

## 7. Phases

| Phase | Work | Risk |
| --- | --- | --- |
| 1 | `llm_providers` table + vault key + CRUD routes + tests (key never logged/echoed, assert `<redacted>`) | low |
| 2 | `trait LlmBackend` + `OpenAiLike` (pure refactor of current forward) + per-request selection (header / full_id / session column) + grouped `llm_models` | medium — covered by existing `tests/llm_proxy.rs` |
| 3 | `Anthropic` backend (request translation + SSE re-emission), fixture-based tests | medium — new code |
| 4 | UI: filterable provider-grouped combobox in chat; provider settings with `visible_models` | low |
| 5 | Makefile/k8s mistral cleanup + doc sync (README, docs/, examples) | low |

## 8. Safety rules (same as repo standard)

1. AGENTS.md §6: no API key in logs, error strings, UI lines, audit
   rows or test fixtures — assert against `<redacted>`.
2. Per phase: `cargo fmt`, `cargo build --all-targets --all-features`
   zero-warning, `cargo clippy`, `cargo test --workspace`,
   `cargo audit` (AGENTS.md §2/§3).
3. Existing deployments keep working: `[llm].provider=mistral` /
   `LLM_PROVIDER=mistral` map onto the `internal` provider unchanged.
4. Doc sync in the same commit for every config/route surface that
   moves (AGENTS.md §5).
5. No commit without an explicit user instruction (AGENTS.md §7).

## 9. Out of scope

- Fallback/chaining across providers on error.
- Per-message provider switching inside one session (session keeps
  its provider; a new chat picks a new one).
- Changes to the JS/CSS/HTML beyond the chat model selector and the
  provider settings panel.

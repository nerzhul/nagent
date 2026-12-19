# Plan — P1-5 privacy tiers + provider routing (B6)

> Status: proposed 2026-12-16 against HEAD `5a42398`. Backlog ID
> **P1-5** (consolidated plan §3.5 B6, §5 backlog). Answers open
> decision §7-10 (strict default vs opt-in) in §2.4 with a
> recommendation — the operator still ratifies.
>
> Goal (consolidated §6 invariant, verbatim): *with
> `privacy_mode = "strict"`, no `data_class = "sensitive"` payload
> leaves the instance: local-only provider for such rounds, egress
> allowlist unchanged.* **Terminology note**: this plan renames the
> "local-only" notion to **trusted** (§1.4) — the invariant's meaning
> is unchanged; "local" in the consolidated text reads as "trusted"
> here. This is the self-hosted trust differentiator: a round whose
> context carries sensitive tool data is served by a provider the
> operator declared trusted (self-owned / self-hosted infrastructure),
> and strict mode **never** falls through to an untrusted provider.

## 0. Current state (verified 2026-12-16)

- **No privacy machinery exists**: no `data_class` / `DataClass` /
  `privacy_mode` / `PrivacyMode` identifiers anywhere in `crates/`.
  Greenfield.
- **Providers**: `llm_providers` table (migration `0018`: id, user_id,
  name, kind, base_url, default_model, visible_models, enabled —
  **no order/priority/trusted column**; the API key lives in the vault,
  service `llm_provider_<name>`). Per-user override of the `internal`
  provider: `llm_internal_override` (`0019`).
- **Resolution is once-per-request**: `llm/resolve.rs::resolve_upstream`
  (header hint > `provider/model` full-id > `internal`) returns one
  `ResolvedUpstream { cfg, provider_id, model }`; `chat_completions`
  freezes `url`/`headers`/`llm_cfg` into `ToolLoopCtx`; rounds 1+ POST
  to that single upstream (`tool_loop.rs` loop head). **No health
  check, no failover, no cascade exists.** Second call site:
  `blueprints/runtime.rs` (LLM nodes) — must keep working.
- **Egress is a different plane**: tool→internet egress already
  default-denies public IPs (`nagent-support/src/egress.rs`,
  `allow_public = false` default). The invariant's "egress stays
  allow-listed" needs **no new mechanism** — at most a boot validation
  forcing `web_fetch`/`link_preview` `allow_public = false` under
  strict mode. The plane this plan constrains is proxy→LLM upstream.
- **The only "local" notion today**: the loopback host check inside
  `validate_llm_config` (`config/llm.rs`, plain-http + api_key WARN) —
  the precedent to reuse for classification.
- **Detection points that exist**: tool dispatch classification in the
  loop (Phase A, `agents.get(&name)` in hand), the approval intercept
  (runs approved tools **before** round 0 opens), the rebuild replay
  (stored history carries past tool rows), `summarize_history`
  (compaction summarizer — a second egress path carrying history),
  and the `task_spawn` nested runner (`llm/subtask.rs`, bound to the
  round-0 upstream).

## 1. Data model

### 1.1 `DataClass` + the `Agent` trait

New enum in `nagent-agents` (the trait's crate — no server dep):

```rust
pub enum DataClass { Public, Personal, Sensitive }
```

New trait method with a default (the `untrusted_output` pattern —
zero churn across the 85 descriptor call sites, no macro change):

```rust
fn data_class(&self) -> DataClass {
    // Fail-safe middle: unknown agents are treated as personal, not
    // public. Sensitive is an explicit declaration.
    DataClass::Personal
}
```

MCP agents and the three pushed agents (`read_document`,
`todo_write`, `task_spawn`) inherit the default unless overridden.
`AgentRegistry::list()` / `AgentSummary` / `GET /v1/agents` gain the
class (observability; the X2 catalog panel and the audit center can
surface it later).

### 1.2 Initial classification table (proposed — operator-reviewable)

Principle: **Sensitive = the payload would be a privacy leak of the
user's private communications or documents if it reached an external
provider.** Everything user-owned-but-work-ish is Personal; public
utilities and public-web fetches are Public.

| Class | Agents (initial) |
| --- | --- |
| `Sensitive` | `email_list_inbox`, `email_search_messages` (and any future `email_*` read of message bodies), `caldav_list_events`, `caldav_get_event` (any future `caldav_*` content read), `read_document` (uploaded docs are often private) |
| `Public` | `calculate`, `unit_convert`, `get_datetime`, `get_weather`, `get_stock_quote`, `wikipedia`, `dictionary`, `web_fetch`, `link_preview`, `search_tools`, `memory_store` (writes; its reads are Personal below) |
| `Personal` (default) | `local_*` (the user's code), `github_*`, `shortcut_*`, `x_timeline`, `memory_recall` / `memory_list` / `project_recall` / `project_memory_*`, `todo_write`, `reminder_*` / `timer_*`, `task_spawn` (the subtask report can quote anything its read-only set saw), `mcp_*` |

The table is **data, not structure**: each agent overrides
`data_class()` next to its other policy methods; the Sensitive set is
the auditable part. Add a descriptor-table test asserting the
Sensitive set equals the documented list (a silent reclassification
must fail the build).

### 1.3 `privacy_mode`

`PrivacyMode` enum in `nagent-llm/src/config.rs` following the
`LlmAuthMode` pattern (strict `parse` + lenient `From<String>`):

```rust
pub enum PrivacyMode { Open, Strict }
```

- `LlmConfig.privacy_mode: PrivacyMode` (default `Open` — see §2.4).
- Env `LLM_PRIVACY_MODE`, TOML `[llm].privacy_mode` — new field in
  `TomlLlmConfig` (`deny_unknown_fields` — boot fails without it) +
  merge in `llm_config_from_env_with_toml`.
- `Open` = today's behavior, byte-for-byte (no silent routing
  changes for existing deployments).

### 1.4 Trusted-provider classification (migration `0044`)

New column on `llm_providers`:

```sql
ALTER TABLE llm_providers ADD COLUMN trusted INTEGER NULL;
-- NULL = derive from base_url; 0/1 = operator declaration.
```

**Semantics of "trusted"**: the provider runs on infrastructure the
operator owns and trusts — self-hosted Ollama on a laptop, a LAN
server, a VPS the user controls, a WireGuard-tunneled box. It is *not*
synonymous with "on the same machine": the operator's declaration is
the source of truth, base_url derivation is only a convenience
default. A trusted provider is the **only** destination for rounds
carrying `data_class = Sensitive` context under strict mode.

- **Derived default** (NULL): trusted iff the `base_url` host is
  loopback (`127.0.0.0/8`, `::1`, `localhost`, `*.localhost`) or a
  **literal** RFC1918/ULA address (`10/8`, `192.168/16`, `172.16/12`,
  `fc00::/7`) — reusing the `validate_llm_config` loopback precedent,
  extended to literal private ranges. Hostnames that merely resolve to
  private ranges are **not** auto-trusted (no DNS at config time; a
  tunnel on a private-looking host must not classify as trusted).
- **Explicit declaration wins** (`trusted` 0/1) — a provider on a
  public IP that the user owns (personal VPS, home server with public
  address) is declared trusted via the toggle. The security invariant
  rests on the operator declaration; derivation only pre-fills it.
- `internal` classifies from its boot-config `base_url` (same
  predicate; no column — the internal provider has no row).
- Touches: `types.rs` (`LlmProviderRow` + `NewLlmProvider`), both SQL
  variants in `nagent-db/src/llm_providers.rs`, `ProviderJson` /
  create/update bodies in `llm/providers.rs` (new `trusted` field,
  `effective_trusted` computed), `resolve.rs` (the resolved
  `ResolvedUpstream` gains `trusted: bool`).

#### UI surface (settings → providers, add/edit form)

- A **Trusted** toggle in the provider form, pre-checked when the
  `base_url` derives as trusted (loopback/private literal), unchecked
  otherwise. The operator can flip it either way — the declaration
  wins over the derivation.
- A `(?)` info icon next to the toggle whose tooltip states the
  consequence plainly: *"Trusted providers run on infrastructure you
  own. In strict privacy mode, conversations touching sensitive
  personal data (emails, calendar, documents) will only be sent to
  trusted providers. Untrusted providers will refuse such rounds."*
- The provider list shows a **Trusted** badge on trusted providers so
  the operator can see at a glance which providers can receive
  sensitive rounds.
- When strict mode is on and **no** trusted provider exists, the
  settings page shows a persistent warning banner: *"Strict privacy
  mode is enabled but no trusted provider is configured — turns
  carrying sensitive data will fail."*

### 1.5 Provider cascade

New module `llm/cascade.rs` (server-side — touches state/DB):

```rust
/// Ordered trusted candidates for strict-mode rounds:
/// `internal` first (if enabled + effective_trusted), then user
/// providers with effective_trusted = true, ordered by name
/// (deterministic, no new priority column in v1).
pub fn trusted_candidates(state: &AppState, user_id: Uuid) -> Vec<ResolvedUpstream>;
```

v1 scope: **deterministic ordering + failover on connection-level
failure at round open** (try the next candidate, max 2 extra
attempts). No background health probing in v1 — `fetch_models_for_strict`
(3 s timeout) is the documented probe primitive for a later phase if
failover latency becomes a problem. **Strict mode never falls through
to an untrusted candidate**, ever.

## 2. Routing mechanics

### 2.1 Per-turn `TurnRouter`

New per-turn value threaded through `chat_completions` →
`ToolLoopCtx` (replacing the frozen `url`/`headers`/`llm_cfg` triple
as the *routing* source; the triple stays as the round-0 baseline):

```rust
pub struct TurnRouter {
    strict: bool,                       // privacy_mode == Strict
    trusted_required: AtomicBool,       // sticky: set on first sensitive dispatch
    // precomputed trusted candidates (lazy: only built when strict)
}
impl TurnRouter {
    /// The upstream for the NEXT round: the round-0 baseline unless
    /// `trusted_required` is set, in which case the first healthy
    /// trusted candidate (failover on connect error, never remote).
    fn upstream_for_round(&self, current: &ResolvedUpstream) -> RoundUpstream;
}
```

**Where the switch happens** — the loop head (`tool_loop.rs:775`,
the single `http.post(&url)` site for rounds 1+):

```rust
// Before (today):
let upstream = http.post(&url).headers(headers.clone())...

// After (strict mode, trusted_required set):
let round_upstream = router.upstream_for_round(&baseline);
let upstream = http.post(&round_upstream.url)
    .headers(round_upstream.headers.clone())
    ...
```

The `RoundUpstream` returned by `upstream_for_round` carries
`url`, `headers`, and `llm_cfg` (the Arc-swapped config). The wire
functions (`wire_format`, `to_anthropic_body`, `request_url`,
`auth_headers`) are all `&LlmConfig`-parameterized, so swapping the
cfg is sufficient — no new wire code. When `trusted_required` is
false (Open mode, or no sensitive data yet), `upstream_for_round`
returns the baseline unchanged — zero behavior change.

The switch is **transparent at the HTTP level**: the client sees a
continuous SSE stream. Visibility to the user is handled by a
dedicated SSE event (§2.6).

### 2.2 When the sticky flag sets — three detection points

1. **Pre-round-0 history scan** (after the approval intercept, before
   `round_zero::open_round_zero`): scan the body messages'
   `tool_calls[].function.name` (+ `tool` rows) against the registry —
   any name whose `data_class()` is `Sensitive` sets the flag **before
   round 0**. This covers (a) tools approved via the intercept (their
   spliced rows are already in the body) and (b) **past turns**: the
   rebuild replays stored history, so a sensitive result from an
   earlier turn marks every subsequent turn sensitive from round 0 —
   closing the replay-leak hole the per-turn flag alone would miss.
   **Unknown tool names in history classify as Sensitive (fail
   closed, debug-logged)** — a renamed/removed agent must not
   silently downgrade a session's protection.
2. **In-loop Phase A** (dispatch classification, `agents.get(&name)`):
   a dispatched (non-gated) `Sensitive` agent sets the flag; rounds 1+
   route to a trusted provider. Gated calls that park don't execute — but their
   approval lands via path 1 on the next turn (the spliced row is in
   the body).
3. **The approval intercept itself needs no separate signal**: the
   spliced body is scanned by path 1 (it runs pre-round-0).

### 2.3 The three coupled egress paths (all must respect the flag)

- **Rounds 1+**: the single `http.post(&url)` site in the loop head —
  swap `url`/`headers`/`llm_cfg` from `TurnRouter::upstream_for_round`
  before the POST. All wire functions are `&LlmConfig`-parameterized
  (`wire_format` / `to_anthropic_body` / `request_url` / `auth_headers`
  / `wrap_stream`), so swapping the cfg Arc is sufficient; recompute
  `url` + auth headers from the new cfg.
- **Compaction summarizer** (`summarize_history`): carries the
  history — route it through the same `TurnRouter` (or skip
  compaction entirely when no trusted provider exists; the turn then
  just runs longer — never summarize sensitive history to an
  untrusted provider).
- **`task_spawn` runner** (`llm/subtask.rs`): the nested loop's rounds
  carry the subtask history, and the task string can quote whatever
  the parent context held. Make the runner **late-bound**: hold an
  `Arc<TurnRouter>` (or a closure) instead of frozen round-0 values,
  resolving per `complete()` call. (The v1 read-only surface contains
  no Sensitive agents — the coupling is about the task text and the
  parent context, not the subtask's own tools.)

### 2.4 Fail-closed UX + the §7-10 default

- **Strict + sensitive context + no trusted provider** → the round
  fails with a clear, actionable error frame (never a silent remote
  fallback): *"strict privacy mode: this turn carries sensitive tool
  results; add a trusted provider (Settings → Providers) or switch
  the session off strict mode."* The turn does not partially execute.
- **§7-10 recommendation: default `Open` in v1.** Flipping the
  deployment default would break every existing session that carries
  historical sensitive tool rows on upgrade (they would hard-fail
  without a trusted provider). Ship `Open` as the default, document
  `Strict` prominently, and revisit the default once the cascade has
  proven itself in production (the plan's own §7-10 stays open until
  then).

### 2.5 What does NOT change

- `Open` mode: byte-for-byte today's behavior — no silent provider
  switching (a surprise switch would be worse than a hard error).
- Session stickiness: `chat_sessions.llm_provider` keeps recording
  the round-0 resolution (the switch is per-round, not a session
  change).
- `context_window` (resolved once per request): a mid-turn switch to a
  trusted provider serving a different context window makes the pin
  stale — v1 accepts this (the model id is unchanged; document that
  trusted candidates should serve the same model ids). A mismatch
  surfaces as the upstream's own error, mapped by the existing
  round-error path.
- The blueprint runtime's `resolve_upstream` call site: unchanged
  (blueprints get the cascade in a later phase — recorded in §7).
- Tool egress (`EgressPool`): untouched; optional strict-mode boot
  validation (force `web_fetch`/`link_preview` `allow_public = false`)
  is a §4 checkbox, not a mechanism.

### 2.6 Switch visibility + failover semantics

#### How the user knows a switch happened

The switch is transparent at the HTTP level (continuous SSE stream),
so the client needs an explicit signal. Two additions to the SSE
protocol:

1. **New `provider` event** — emitted when the round's upstream
   differs from the round-0 baseline:

   ```
   event: provider
   data: {"from": "anthropic-api", "to": "ollama-local", "reason": "strict_privacy"}
   ```

   Emitted once per turn, at the first round where the switch
   applies. The chat UI renders a **subtle inline badge** on the
   message bubble: *"served by ollama-local (strict privacy)"* —
   visible but not intrusive. Old clients ignore unknown event names
   (the existing SSE contract, `sse.rs:408`).

2. **`provider` field on `round` events** — each `sse_round_event`
   gains an optional `provider` field (the provider id serving that
   round). This lets the UI always show which provider is active,
   not just at switch time. Backward-compatible: old clients ignore
   the extra field.

#### Failover: what triggers it, what doesn't

Failover happens **at round open only** — before any token is
streamed to the client. Once streaming starts, there is no failover
(the client already holds partial data; restarting would duplicate
tokens).

| Failure mode | Failover? | Rationale |
| --- | --- | --- |
| Connection refused / DNS failure / TCP timeout | **Yes** — try next trusted candidate | Provider is down or unreachable |
| HTTP 5xx (500, 502, 503, 504) | **Yes** — try next trusted candidate | Provider is erroring; retrying the same one is unlikely to help |
| HTTP 429 (rate limit) | **Yes** — try next trusted candidate | Transient; another provider may not be rate-limited |
| HTTP 4xx (400, 401, 403, 404) | **No** — fail the round | Client/config error; retrying won't help |
| Stream interrupted mid-response | **No** — fail the round | Partial tokens already sent; no clean recovery |
| All trusted candidates exhausted | **No** — fail-closed error (§2.4) | Never fall through to an untrusted provider |

**Max attempts**: 3 total (initial candidate + 2 failovers), matching
§1.5. The failover loop is synchronous at round open — the client
waits (the SSE stream is already open, no visible gap beyond the
connect timeout of the failed candidates).

**Failover is logged + surfaced**: each failover attempt emits a
`debug` log line (provider id, error, next candidate). If the first
candidate fails and the second succeeds, the `provider` event
(above) names the provider that actually served the round — not the
one that was tried first.

#### Complete failure (no trusted provider reachable)

When all trusted candidates fail (or none exist), the round fails
with the §2.4 fail-closed error frame. The error message names:
- which candidates were tried (provider ids),
- why each failed (connection error / HTTP status),
- the actionable remedy (add a trusted provider, or switch off
  strict mode).

Example: *"strict privacy mode: no trusted provider available for
this turn. Tried: ollama-local (connection refused), lan-server
(HTTP 503). Add a trusted provider in Settings → Providers, or
switch the session off strict mode."*

The turn does **not** partially execute — no tokens are sent to the
client before the error frame.

## 3. Config surface + doc sync (AGENTS.md §5, same commit)

| Surface | Change |
| --- | --- |
| `crates/nagent-llm/src/config.rs` | `PrivacyMode` enum + `LlmConfig.privacy_mode` |
| `crates/nagent-server/src/config_file.rs` | `TomlLlmConfig.privacy_mode` (`deny_unknown_fields`) |
| `crates/nagent-server/src/config/llm.rs` | env `LLM_PRIVACY_MODE` + TOML merge + precedence tests + optional `validate_llm_config` strict-mode egress check |
| migration `0044` | `llm_providers.trusted` (sqlite + pgsql paths) |
| `docs/llm-configuration.md` | new `### Privacy tiers` subsection under Providers: the data_class table, the strict routing contract, the fail-closed error, the trusted classification predicate; `LLM_PRIVACY_MODE` in the server-knobs list |
| `docs/examples/config.toml.example` | `[llm]` block: `privacy_mode = "open"` commented example |
| `README.md` | env tables: `LLM_PRIVACY_MODE` |
| `docs/architecture.md` | §2.1 trait method list (+`data_class`), §3.2 tool loop (the TurnRouter stage), the providers row (cascade + trusted classification) — mandatory same-commit sync |

## 4. Tests

- **Unit** (`nagent-agents`): `data_class` default + overrides;
  descriptor-table test locking the Sensitive set to the §1.2 list.
- **Unit** (`config/llm.rs`): `LLM_PRIVACY_MODE` precedence (env >
  TOML > default), invalid value → boot error listing valid values
  (the `auth_mode` pattern).
- **Unit** (`nagent-db`): `trusted` round-trip (NULL/0/1), both
  engines.
- **Unit** (`llm/cascade.rs` + router): classification predicate
  (loopback/localhost/literal private/literal public/hostname),
  candidate ordering, failover sequence, **never-remote in strict**
  (property test over candidate lists), history-scan detection
  (sensitive name / unknown name / clean history), sticky-flag
  semantics.
- **Unit** (failover semantics, §2.6): connection-refused → failover
  to next candidate; HTTP 5xx → failover; HTTP 429 → failover;
  HTTP 4xx → **no** failover (round fails); mid-stream interrupt →
  **no** failover (round fails, partial data not replayed); all
  candidates exhausted → fail-closed error naming each tried
  candidate + its failure reason.
- **Unit** (SSE visibility, §2.6): `provider` event emitted on
  switch (from/to/reason fields); `provider` field present on
  `round` events; no `provider` event when no switch occurs (Open
  mode or no sensitive data).
- **e2e** (`tests/llm_proxy.rs` scaffolding — two mock upstreams,
  remote + trusted): strict mode + a sensitive tool dispatch → round 1
  lands on the trusted mock (assert per-upstream captured bodies);
  strict + sensitive + no trusted provider → the fail-closed error
  frame and **zero** requests to the remote mock; Open mode unchanged
  (single remote mock, byte-identical routing); summarizer routing;
  `task_spawn` runner late-binding (nested rounds follow the switch).
- **e2e** (failover, §2.6): three trusted mocks — first refuses
  connection, second returns 503, third succeeds → round lands on
  the third; `provider` event names the third (not the first).
- **e2e** (`tests/llm_providers_e2e.rs`): `trusted` CRUD +
  `effective_trusted` in `ProviderJson` + isolation (a foreign user's
  provider is invisible).
- **Contract**: the consolidated §6 invariant gets an e2e name —
  `no_sensitive_payload_reaches_a_remote_provider_in_strict_mode`.

## 5. Phases + effort

| Phase | Content | Effort |
| --- | --- | --- |
| 1 | `DataClass` + trait method + initial table + `PrivacyMode` config + doc sync (inert: nothing routes yet) | S–M |
| 2 | migration `0044` + trusted classification + `TurnRouter` + the three detection points + the three coupled egress paths (rounds, summarizer, subtask runner) + **failover semantics (§2.6)** + provider form **Trusted toggle + (?) tooltip** (§1.4 UI surface) | M |
| 3 | e2e suites + `ProviderJson` fields + **SSE `provider` event + `provider` field on round events (§2.6)** + **trusted badge + strict-mode warning banner** (§1.4 UI surface) + docs finish + invariant e2e name | S–M |
| 4 (optional) | health probing (`fetch_models_for_strict`), blueprint-runtime cascade, per-user provider priority column | M |

Total: M–L (matches the P1-5 estimate). Phase 1 alone is safe to land
early (zero behavior change); phases 2+3 ship together (a router
without e2e is not done).

## 6. Risks

- **Mid-turn model/context mismatch** after a switch (stale
  `context_window`, trusted provider not serving the model id) —
  accepted in v1 (§2.5), surfaces as the upstream's own error; the
  docs state the requirement.
- **The history scan makes old sessions sticky**: a session that ran
  `email_list_inbox` six months ago is sensitive forever in strict
  mode. That is the honest reading of the invariant (the stored
  result *is* sensitive data), but operators will hit it — the
  fail-closed error message must say exactly why (the scan names the
  offending tool).
- **Unknown-name = Sensitive** could lock sessions whose agents were
  renamed; mitigate with the debug log + the error message naming the
  unknown id.
- **`trusted` declaration abuse** (declaring a remote provider
  "trusted" to bypass strict): out of scope — the declaration trusts
  the operator (same trust model as the boot config itself); the UI
  tooltip (§1.4) states the consequence so the operator understands
  what they are declaring; document it.
- **Performance**: the history scan is O(messages) string compares
  per turn — negligible next to the rebuild itself.

## 7. Open decisions (operator)

1. §7-10: default `Open` (recommended for v1 — §2.4) vs `Strict` as
   the deployment default.
2. The §1.2 Sensitive table: ratify / adjust (the reviewable part).
3. RFC1918 literals count as trusted (recommended) vs loopback-only
   (stricter, breaks LAN Ollama).
4. Unknown-history-name handling: fail closed as Sensitive
   (recommended) vs Personal with a warning.
5. Phase 4 scope: health probing / priority column —
   schedule now or leave flagged.
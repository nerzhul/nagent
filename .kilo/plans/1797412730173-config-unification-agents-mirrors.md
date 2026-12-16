# Plan — P2-5 slice: config unification (drop the `config/agents.rs` mirrors)

> Status: proposed 2026-12-16 against HEAD `5a42398`. Deferred out of
> P2-5 by operator decision 2026-12-16 ("quick wins now, heavy items
> get their own plans") — this plan carries the full risk analysis.
> Consolidated plan §4.3 ("Config unification (drop the
> `config/agents.rs` mirrors, ~2k LOC; AGENTS.md §5 doc sync over 241
> env vars)") and the P2-5 backlog row.
>
> **This is an L-risk refactor: do NOT one-pass it.** The inventory
> below is verified 2026-12-16.

## 0. Why this is deferred (the inventory)

Three config layers exist for the same knobs:

| Layer | File | Content |
| --- | --- | --- |
| TOML mirror | `crates/nagent-server/src/config_file.rs` | 44 `Toml*` structs (serde `deny_unknown_fields`), including `TomlAgentConfig` |
| Server projection | `crates/nagent-server/src/config/agents.rs` | 1 900 LOC: 18 `pub struct *Config`, 17 `from_env_with_toml` parsers, 184 `env_opt`/`resolve_*` call sites, 91 env vars (243 env vars across ALL config files) |
| Agent config | `crates/nagent-agents/src/agents/config_doc.rs` (+ `config.rs`) | 18 `*AgentConfig` structs (674 + 140 LOC), pure data, TOML-free by design |

Bridging: 17 `From<&ServerConfig> for *AgentConfig` impls in
`crates/nagent-server/src/agents/mod.rs:840–1060`.

Deliberate asymmetries (NOT dead weight — preserve):

- **Email split**: `EmailConfig` (server: operator knobs — base_url,
  timeouts, poll interval) vs `EmailAgentConfig` (agents: protocol
  knobs — IMAP/SMTP tuning). The split is intentional.
- `GithubAgentConfig` / `ShortcutAgentConfig` are re-export ALIASES
  (not mirrors — the structs live in the agents crate already).
- `CalculateAgentConfig`, `DateTimeAgentConfig`, `ToolSearchAgentConfig`,
  `SandboxAgentConfig` exist ONLY in the agents crate (no server
  mirror) — they are the target shape, not a problem.

Dependents of `config::agents` (13 files): `agents/mod.rs` (21 refs),
`config_file.rs` (11), the credentials probes (`caldav_probe.rs`,
`email_probe.rs`, `github_probe.rs`, `shortcut_probe.rs`, `probe.rs`),
`mcp/routes.rs`, `sandboxes/mod.rs`, `config/server.rs`,
`tests/caldav_e2e.rs`, `tests/sandboxes_chat_worktree_e2e.rs`.

## 1. The constraint that shapes everything

The env/TOML names are the **documented contract**: 243 env vars are
documented in `docs/examples/*.toml`, the README env tables and
`docs/llm-configuration.md`; `AGENTS.md §5` makes doc drift a bug.
Whatever the internal structure becomes, every accepted name, default,
type and range must survive byte-identical (or go through a documented
deprecation). The refactor is internal plumbing only.

The stated rationale for the current split (`agents/mod.rs:936–940`):
"TOML/env parsing lives in `nagent-server`'s `config::agents`, so the
agents crate stays TOML-free." The unification must decide whether
that invariant survives:

- **Option A (preserve)**: the agents crate keeps owning only plain
  data; the server keeps a THIN parser that fills agent-crate structs
  directly (the mirror structs disappear, the parsers stay server-side).
- **Option B (move)**: parsing moves into the agents crate behind a
  feature — breaks the TOML-free invariant and the `layering.rs`
  boundary expectations; rejected unless the invariant is formally
  retired.

**Recommendation: Option A.** The duplication being removed is the
struct mirror + the `From` glue, not the parsing location.

## 2. Proposed approach — per-integration slices

Each slice migrates ONE integration end-to-end and is independently
reviewable + revertible:

1. **Slice 0 — the alias/no-knob cases (validation pass)**: touch the
   agents whose server "mirror" is already an alias or empty
   (`calculate`, `datetime`, `tool_search` if applicable). Proves the
   pattern with near-zero risk.
2. **Slice 1 — simple single-host integrations**: `dictionary`,
   `wikipedia`, `weather` (small knob sets: base_url, timeout, key).
   Pattern: server parser writes the agents-crate struct field-by-field
   (no intermediate struct, no `From` impl); delete the server mirror
   struct + its `From` impl; update the probe constructors that read
   the mirror.
3. **Slice 2 — medium integrations**: `stock`, `stock_stooq`,
   `web_fetch` (+ the `link_preview` shared config), `x_timeline`,
   `mcp`, `shortcut`, `github` (the alias already exists here —
   collapse `TomlGithubConfig` → `GithubAgentConfig` where the knob
   sets coincide; keep the split where they don't).
4. **Slice 3 — email LAST** (the deliberate split): keep
   `EmailConfig` (operator) and `EmailAgentConfig` (protocol) as two
   structs, but delete the mirror layer between them; the four email
   probes read the agents-crate struct directly.
5. **Slice 4 — sweep**: delete `config/agents.rs` remnants (target:
   the file shrinks to the genuinely server-side knobs — `sandbox`,
   `reminders`, `documents` — or moves them where they belong); prune
   `TomlAgentConfig` keys that now map 1:1; update
   `config_file.rs`'s merge tests.

## 3. Test strategy (per slice)

- **Env-parity snapshot**: before the first slice, capture the resolved
  config for a fixture env+TOML matrix (every env var set/unset ×
  TOML present/absent × precedence combinations) as JSON; every slice
  re-runs it and asserts byte-identical output. This is the contract
  guard — without it, 184 `env_opt` call sites are unauditable.
- Existing: `config/llm.rs`-style precedence tests per knob (mirror
  the `allow_user_*` test pattern), `config_file.rs` merge tests,
  `tests/caldav_e2e.rs` / `tests/sandboxes_chat_worktree_e2e.rs`
  (the two e2e that construct agent configs directly).
- `cargo audit` + zero-warning build per slice (AGENTS.md §2).

## 4. Doc sync (AGENTS.md §5, same commit per slice)

- `docs/examples/*.toml` — no name changes, so no edits expected;
  verify per slice.
- README env tables — unchanged names → unchanged docs; if a slice
  accidentally renames anything, that slice is wrong, not the docs.
- `docs/architecture.md` — the config-layer description updates in the
  final sweep slice only.

## 5. Risks

- **The 184 `env_opt` call sites hide defaults**: a slice that drops a
  default silently changes behavior. The parity snapshot is the
  mitigation; treat any snapshot diff as a STOP.
- **Probe constructors** (`credentials/*/`*) build configs for probe
  runs outside the normal boot path — they are the easiest place to
  miss a wiring change; grep per slice.
- **`deny_unknown_fields`**: `TomlAgentConfig` rejects unknown keys —
  when a slice removes a mirror struct, the corresponding `Toml*`
  struct must keep accepting every historical key (even ones the
  server no longer projects) or configs that boot today will fail
  tomorrow.
- **Review size**: each slice must stay under ~600 diff lines; if a
  slice grows beyond that, split it further.

## 6. Effort + exit criteria

- Effort: L (5 slices, each S–M). Not a candidate for a single session.
- Exit: `config/agents.rs` mirror structs gone (file shrinks to
  server-only knobs or is deleted); zero `From<&…> for …AgentConfig`
  glue left for migrated integrations; parity snapshot green; all docs
  verified unchanged; zero-warning build + full test suite.
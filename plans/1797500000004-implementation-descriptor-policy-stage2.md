# Implementation plan — Descriptor policy stage 2

Step-by-step implementation guide. Follow the existing code patterns
exactly. Each step lists the files to modify and the acceptance
criteria. Run `cargo fmt`, `cargo build --all-targets`, `cargo clippy`,
`cargo test`, and `cargo audit` before considering the work done
(AGENTS.md §2).

---

## Goal

Extend the `agent_descriptor!` declarative policy pattern (stage 1:
`untrusted_output`) to cover `requires_confirmation`. Today every
agent implements `requires_confirmation` as a custom trait method with
logic scattered across ~70 files. Stage 2 adds a declarative baseline
on the descriptor so the security policy surface becomes reviewable at
a glance from the `AGENT_DESCRIPTORS` table.

## Current state (verified 2026-12-20)

- **90** `agent_descriptor!` invocations across `crates/nagent-agents/src/agents/`
- **~70** files with custom `fn requires_confirmation` impls
- `AgentDescriptor` struct has: `id`, `feature`, `untrusted_output`, `build`
- `ConfirmationDecision` enum: `Allow` | `NeedsConfirmation { reason: String }`
- Default trait impl: `NeedsConfirmation { reason: "default-deny..." }`
- Stage 1 pattern: `untrusted_output` is declared on the descriptor,
  the agent's impl reads `Self::DESCRIPTOR.untrusted_output`

## Design

### New enum: `ConfirmPolicy`

```rust
/// Declarative baseline for an agent's confirmation policy.
/// Declared on the `AgentDescriptor`; the agent's `requires_confirmation`
/// impl reads it as the default and refines on top when needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmPolicy {
    /// Never ask — the call is side-effect-free or trivially reversible.
    /// Examples: calculate, unit_convert, get_datetime, search_tools.
    Never,
    /// Always ask — every call parks for explicit user approval.
    /// Examples: email_send, save_skill, local_delete_file.
    Always,
    /// Ask on read — reading sensitive data requires confirmation.
    /// Examples: email_list_inbox, caldav_list_events, memory_recall.
    OnRead,
    /// Ask on write — mutating state requires confirmation.
    /// Examples: caldav_create_event, shortcut_create_story, memory_store.
    OnWrite,
    /// The policy depends on the call arguments — the agent keeps a
    /// custom `requires_confirmation` impl that refines on top.
    /// Examples: web_fetch (host allowlist), local_exec (argv check),
    /// GitHub account pickers.
    OnArgs,
}
```

### AgentDescriptor gains a field

```rust
pub struct AgentDescriptor {
    pub id: &'static str,
    pub feature: &'static str,
    pub untrusted_output: bool,
    /// NEW: declarative confirmation baseline.
    pub confirm: ConfirmPolicy,
    pub build: AgentBuildFn,
}
```

### Macro gains a `confirm:` clause

```rust
// Existing form still works (defaults to ConfirmPolicy::OnArgs — the
// safest default since it preserves existing custom impls):
agent_descriptor!(Type, "id", "feature", |cfgs, pool| { ... });

// New form with explicit policy:
agent_descriptor!(Type, "id", "feature", untrusted: false, confirm: never, |cfgs, pool| { ... });
agent_descriptor!(Type, "id", "feature", confirm: always, |cfgs, pool| { ... });
```

### Default trait method reads the descriptor

```rust
// In the Agent trait — replace the current default-deny impl:
fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
    // Agents that declare a descriptor read their baseline.
    // Agents without a descriptor (push_agent_boxed) keep the
    // default-deny posture.
    ConfirmationDecision::NeedsConfirmation {
        reason: "default-deny: every tool call requires explicit user approval".into(),
    }
}
```

Each descriptor-registered agent then overrides `requires_confirmation`
to read its baseline:

```rust
// Simple agents (no arg-aware logic):
fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
    match Self::DESCRIPTOR.confirm {
        ConfirmPolicy::Never => ConfirmationDecision::Allow,
        ConfirmPolicy::Always => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{} requires explicit user approval", self.name()),
        },
        ConfirmPolicy::OnRead => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{} reads sensitive data — confirm to proceed", self.name()),
        },
        ConfirmPolicy::OnWrite => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{} modifies state — confirm to proceed", self.name()),
        },
        ConfirmPolicy::OnArgs => ConfirmationDecision::NeedsConfirmation {
            reason: "default-deny".into(), // refined below
        },
    }
}

// Arg-aware agents (web_fetch, local_exec, GitHub pickers) keep their
// custom logic but call a helper that starts from the baseline:
fn requires_confirmation(&self, ctx: &UserContext, args: &Value) -> ConfirmationDecision {
    // Existing custom logic unchanged — it already handles the
    // argument-aware cases. The descriptor baseline is OnArgs for
    // these agents, which documents the intent.
    self.existing_custom_logic(ctx, args)
}
```

---

## Step 1: Add `ConfirmPolicy` enum + descriptor field

### Files

- `crates/nagent-agents/src/agents.rs`

### Changes

1. Add the `ConfirmPolicy` enum near `ConfirmationDecision` (around line 808)
2. Add `pub confirm: ConfirmPolicy` field to `AgentDescriptor` (around line 1992)
3. Update the `agent_descriptor!` macro to accept an optional `confirm:` clause
4. Default `confirm` to `ConfirmPolicy::OnArgs` when not specified (preserves
e   existing behavior — agents with custom impls are unaffected)

### Macro changes

The macro currently has 4 arms. Add arms for the `confirm:` clause:

```rust
macro_rules! agent_descriptor {
    // ... existing arms stay unchanged (they default confirm to OnArgs) ...

    // New: with confirm clause, no untrusted clause
    ($agent:ident, $id:literal, $feature:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, true, $confirm, |$cfgs, $pool| $body }
    };

    // New: with both untrusted and confirm clauses
    ($agent:ident, $id:literal, $feature:literal, untrusted: $untrusted:literal, confirm: $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        agent_descriptor! { $agent, DESCRIPTOR, $id, $feature, $untrusted, $confirm, |$cfgs, $pool| $body }
    };

    // Internal: full form with all fields
    ($agent:ident, $desc:ident, $id:literal, $feature:literal, $untrusted:literal, $confirm:ident, |$cfgs:ident, $pool:ident| $body:block) => {
        impl $agent {
            pub const $desc: $crate::agents::AgentDescriptor = {
                fn build(...) { $body }
                $crate::agents::AgentDescriptor {
                    id: $id,
                    feature: $feature,
                    untrusted_output: $untrusted,
                    confirm: $crate::agents::ConfirmPolicy::$confirm,
                    build,
                }
            };
        }
    };
}
```

The existing arms need to route through the new full form with
`confirm: OnArgs` as the default.

### Acceptance

- [ ] `cargo build --all-targets` passes (all 90 existing invocations
  still compile — they default to `OnArgs`)
- [ ] `cargo test -p nagent-agents` passes
- [ ] New macro arms compile: test with one agent using `confirm: never`

---

## Step 2: Classify all 90 agents

Create a classification table. For each agent, determine its
`ConfirmPolicy` based on its current `requires_confirmation` behavior.

### Classification table

| Policy | Agents | Count |
|---|---|---|
| `Never` | calculate, unit_convert, get_datetime, search_tools, config_doc, shortcut_list_templates | ~6 |
| `Always` | email_send, save_skill, local_delete_file, task_spawn | ~4 |
| `OnRead` | email_list_inbox, email_get_message, email_search, caldav_list_events, caldav_get_event, memory_recall, memory_list, all github_read/GET agents, all shortcut GET agents, web_fetch (when host allowed), link_preview, read_document, local_read_file, local_list_files, local_find, local_grep, project_recall, reminder_list, timer_list, load_skill, x_timeline, get_weather, wikipedia, dictionary, get_stock_quote | ~50 |
| `OnWrite` | caldav_create_event, caldav_update_event, caldav_delete_event, email_mark_read, email_draft_reply, memory_store, memory_forget, project_memory_store, project_memory_forget, shortcut_create_story, local_write_file, local_edit_file, reminder_set, reminder_cancel, timer_set, timer_cancel, todo_write, spec_write, github_create_issue, github_create_pr, github_create_comment | ~21 |
| `OnArgs` | web_fetch (host allowlist check), local_exec (argv check), github_list_accounts (account picker), github agents with `account` arg, mcp_* tools (annotation-derived), link_preview (allowlist check) | ~9 |

**IMPORTANT**: This table is a starting point. The implementer MUST
read each agent's current `requires_confirmation` impl and verify the
classification matches the actual behavior. Do not change behavior —
the goal is to make existing behavior declarative, not to change it.

### Process for each agent

1. Read the agent's current `fn requires_confirmation` impl
2. Determine which `ConfirmPolicy` matches its behavior
3. Add `confirm: <policy>` to its `agent_descriptor!` invocation
4. Replace the custom impl with the baseline-reading impl (unless OnArgs)

### Acceptance

- [ ] All 90 agents have an explicit `confirm:` clause
- [ ] `cargo build --all-targets` passes
- [ ] `descriptor_table_tests` still passes

---

## Step 3: Replace simple impls with baseline-reading impls

For agents classified as `Never`, `Always`, `OnRead`, `OnWrite` (not
`OnArgs`), replace their custom `requires_confirmation` impl with the
standard baseline-reading pattern.

### Files

- All agent files classified as Never/Always/OnRead/OnWrite (~81 files)

### Pattern

Replace:

```rust
fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
    ConfirmationDecision::Allow  // or NeedsConfirmation { reason: "..." }
}
```

With:

```rust
fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
    baseline_confirmation(Self::DESCRIPTOR.confirm, self.name())
}
```

### New helper function (in `agents.rs`)

```rust
/// Build a `ConfirmationDecision` from a descriptor's declarative
/// baseline. Used by agents whose confirmation policy is fully
/// described by their `ConfirmPolicy` — no argument-aware refinement
/// needed.
pub fn baseline_confirmation(policy: ConfirmPolicy, agent_name: &str) -> ConfirmationDecision {
    match policy {
        ConfirmPolicy::Never => ConfirmationDecision::Allow,
        ConfirmPolicy::Always => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} requires explicit user approval"),
        },
        ConfirmPolicy::OnRead => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} reads sensitive data — confirm to proceed"),
        },
        ConfirmPolicy::OnWrite => ConfirmationDecision::NeedsConfirmation {
            reason: format!("{agent_name} modifies state — confirm to proceed"),
        },
        ConfirmPolicy::OnArgs => ConfirmationDecision::NeedsConfirmation {
            reason: "default-deny: argument-aware policy — see agent impl".into(),
        },
    }
}
```

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo test -p nagent-agents` passes
- [ ] e2e tests (`round_halts.rs`, `tool_permissions_e2e.rs`) still pass
  — behavior must be identical

---

## Step 4: Keep arg-aware agents as-is (OnArgs)

Agents classified as `OnArgs` keep their existing custom
`requires_confirmation` impls. Only add `confirm: OnArgs` to their
descriptor invocation to document the intent.

### Files

- `crates/nagent-agents/src/agents/web_fetch.rs`
- `crates/nagent-agents/src/agents/local_exec.rs`
- `crates/nagent-agents/src/agents/link_preview.rs`
- `crates/nagent-agents/src/agents/github/*.rs` (agents with `account` arg)
- `crates/nagent-agents/src/agents/mcp/agent.rs`

### Changes

Only add `confirm: OnArgs` to the `agent_descriptor!` invocation.
Do NOT change the `requires_confirmation` impl.

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] Behavior unchanged for arg-aware agents

---

## Step 5: Update `descriptor_table_tests`

### Files

- `crates/nagent-agents/src/agents.rs` (or wherever `descriptor_table_tests` lives)

### Changes

Extend the existing test to also assert that `confirm` is declared and
matches the agent's actual behavior. Add a test that iterates
`AGENT_DESCRIPTORS` and verifies:

1. Every descriptor has a `confirm` policy set (not a default)
2. For `Never` agents: calling `requires_confirmation` returns `Allow`
3. For `Always` agents: calling `requires_confirmation` returns `NeedsConfirmation`
4. The declaration and enforcement never drift

### Acceptance

- [ ] `cargo test -p nagent-agents descriptor_table` passes
- [ ] Test catches intentional drift (change a descriptor, test fails)

---

## Step 6: Update `AgentSummary` (GET /v1/agents)

### Files

- `crates/nagent-agents/src/agents.rs` — `AgentSummary` struct

### Changes

Add the `confirm` policy to the `AgentSummary` JSON so the UI can
display it:

```rust
pub struct AgentSummary {
    pub name: String,
    pub description: String,
    pub untrusted_output: bool,
    pub requires_confirmation: bool,
    /// NEW: declarative confirmation policy name.
    pub confirm_policy: String,  // "never" | "always" | "on_read" | "on_write" | "on_args"
}
```

### Acceptance

- [ ] `GET /v1/agents` returns `confirm_policy` for each agent
- [ ] `cargo build --all-targets` passes

---

## Step 7: Tests

### Unit tests

- `ConfirmPolicy` enum: all variants serialize/deserialize correctly
- `baseline_confirmation`: each policy maps to the correct decision
- Macro: `confirm:` clause parses correctly, default is `OnArgs`
- `descriptor_table_tests`: declaration matches enforcement for all agents

### Regression tests

- All existing e2e tests must pass unchanged:
  - `tests/round_halts.rs`
  - `tests/tool_permissions_e2e.rs`
  - `tests/task_spawn_e2e.rs`
  - `tests/tool_arg_validation_e2e.rs`
- The confirmation behavior for every agent must be byte-identical
  before and after the refactor

### Acceptance

- [ ] `cargo test -p nagent-agents` passes
- [ ] `cargo test -p nagent-server` passes (all e2e)
- [ ] Zero behavior change verified by e2e suite

---

## Step 8: Documentation

### Files

- `docs/architecture.md` — update §2.3 (AgentRegistry) to document
  the `confirm` field and the `ConfirmPolicy` enum
- `docs/architecture.md` — update the agent table (§2.4) to include
  the confirmation policy column

### Acceptance

- [ ] Docs updated in the same commit (AGENTS.md §5)
- [ ] `cargo fmt` clean
- [ ] `cargo clippy` clean
- [ ] `cargo audit` clean
- [ ] Zero warnings on `cargo build --all-targets`

---

## Implementation order

1. **Step 1** (enum + macro + descriptor field) — foundation, everything compiles
2. **Step 2** (classify all 90 agents) — the bulk of the work, mechanical
3. **Step 3** (replace simple impls) — mechanical refactor
4. **Step 4** (arg-aware agents) — minimal changes, just add the clause
5. **Step 5** (update tests) — lock the contract
6. **Step 6** (AgentSummary) — surface to UI
7. **Step 7** (tests) — verify zero behavior change
8. **Step 8** (docs) — same commit

Steps 2-4 can be done agent-by-agent in any order. Each agent is
independent. Commit incrementally — one commit per batch of ~10 agents
is reasonable.

## Risks

| Risk | Mitigation |
|---|---|
| Behavior change during refactor | E2E suite is the contract — must pass byte-identical |
| Misclassification of an agent | Read each impl carefully; when in doubt, use `OnArgs` (safest) |
| Macro arm ambiguity | Test each new macro arm with a concrete agent before mass-editing |
| 90 files to edit | Batch by directory (github/, caldav/, email/, etc.) for reviewability |
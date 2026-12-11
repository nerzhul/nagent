# nagent — session memory

Bootstrap file for new sessions: read this + the task instruction instead
of re-discovering the project. Keep it under 200 lines; update at the end
of each sub-task.

## What this project is

`nagent` is a self-hosted, multi-user AI assistant with an **autonomous
dev-agent** ambition: chat (Discussion mode) over an OpenAI-compatible
LLM proxy with a server-side tool loop, per-user integrations (GitHub,
Shortcut, email, CalDAV, X, MCP), dev sandboxes with sandboxed
`local_*` tools and `local_exec`, blueprints/tasks with headless runs,
scheduler, webhooks, and server-side chat sessions.

## Architecture in one paragraph

Ten crates; only `nagent-server` and `nagent-voice-service` are
binaries. `nagent-agents` is pure (no sqlx/server deps; capability traits
`SecretSource` / `DocumentSource` / `SkillSource` / `MemorySource`).
`docs/architecture.md` is the canonical map — read it before touching
anything (AGENTS.md §0). API is the axum router in
`crates/nagent-server/src/http/mod.rs`; the tool loop lives in
`llm/tool_loop.rs`; config in `config/` + `config_file.rs` (TOML key +
env var + default + clamp per knob).

## Conventions that bite

- English only everywhere. Commit rules and the never-push rule are in
  AGENTS.md §7 — the agent never commits/pushes unless explicitly told.
- Zero comments in HTML/CSS/JS/TS; Rust doc comments only when they
  carry real information (user-level rule).
- No credential ever in an error path, log, UI or test (AGENTS.md §6).
- No HTTP route may dispatch to an agent by name (AGENTS.md §9).
- Any new `[llm]`/runtime knob must be documented in the same commit:
  `docs/llm-configuration.md`, `docs/examples/config.toml.example`,
  and `docs/architecture.md` when the flow changes (AGENTS.md §5).
- Before finishing: `cargo fmt`, `cargo build --all-targets` with zero
  warnings, `cargo clippy`, `cargo test` (AGENTS.md §2–§3).

## Context-window management (plan: .kilo/plans/plan-context-optimization.md)

- Transcript complet côté UI/DB, prompt compacté côté modèle:
  `auto_compact` (seuil 70 %) + compaction manuelle
  `POST /v1/chat/session/:sid/compact` (pill à `context_warn_pct` = 80 %).
- Sorties d'outils: payload complet en SSE + persisté dans
  `chat_tool_events.content_full`; le prompt ne reçoit que le résumé
  (`llm/tool_output.rs`, `[llm].tool_prompt_max_chars`).
- Fenêtres des modèles locaux: `[llm.model_context_lengths]`.

## Current state / TODO

- Plan context-optimization implémenté (voir plan pour les détails).

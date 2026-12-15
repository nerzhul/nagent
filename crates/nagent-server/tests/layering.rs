//! Layering boundary test for the `nagent-llm` crate (consolidated
//! plan §1.2 workstream B — P1-7 seams, P1-5 increment).
//!
//! `nagent-llm` holds the provider-facing, DB-free LLM primitives
//! extracted out of `nagent-server/src/llm`. Its boundary: it may
//! depend on [`nagent_support`] only — never on `nagent-server`,
//! `nagent-db`, `nagent-agents`, or any other server-side crate. This
//! test parses `crates/nagent-llm/Cargo.toml` and fails the build if
//! that boundary is ever violated, so a future module move cannot
//! silently re-couple the crate to the server / DB / agents surface.
//!
//! The P1-5 increment finished the extraction: `config`, `provider`,
//! `anthropic`, `client`, `context_window`, `privacy` and the clean
//! half of `prompt` moved into `nagent-llm`. What stays server-side
//! touches `AppState` / the DB / the agent registry (`proxy`,
//! `tool_loop`, `permission`, `debug_log`, `discovered_tools`,
//! `compaction`, `tool_output`, `providers`, `resolve`). The boundary
//! is enforced now so future moves cannot drift.

use std::collections::BTreeSet;
use std::path::PathBuf;

/// Server-side / DB / agents crates `nagent-llm` must never depend on.
const FORBIDDEN: &[&str] = &[
    "nagent-server",
    "nagent-db",
    "nagent-agents",
    "nagent-github",
    "nagent-shortcut",
    "nagent-blueprints",
    "nagent-tts",
    "nagent-voice-service",
    "stt-core",
    "stt-proto",
];

/// Internal crates `nagent-llm` is allowed to depend on. `nagent-support`
/// is the only permitted internal dep (plan §1.2 B: "nagent-llm may
/// depend on nagent-support only"); the list is kept explicit so adding
/// one is a deliberate, reviewed act.
const ALLOWED_INTERNAL: &[&str] = &["nagent-support"];

fn nagent_llm_manifest() -> PathBuf {
    // `CARGO_MANIFEST_DIR` is `crates/nagent-server` for this crate's
    // tests; the sibling crate lives one directory up.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace crates dir")
        .join("nagent-llm")
        .join("Cargo.toml")
}

/// Parse the `[dependencies]` keys of a crate manifest.
fn dependency_keys(manifest: &str) -> BTreeSet<String> {
    let doc: toml::Value = toml::from_str(manifest).expect("parse Cargo.toml");
    let deps = doc
        .get("dependencies")
        .and_then(|d| d.as_table())
        .expect("[dependencies] table present");
    deps.keys().cloned().collect()
}

#[test]
fn nagent_llm_does_not_depend_on_server_side_crates() {
    let manifest =
        std::fs::read_to_string(nagent_llm_manifest()).expect("read crates/nagent-llm/Cargo.toml");
    let deps = dependency_keys(&manifest);
    for forbidden in FORBIDDEN {
        assert!(
            !deps.contains(*forbidden),
            "layering violation: `nagent-llm` must not depend on `{forbidden}` \
             (consolidated plan §1.2 B — nagent-llm is DB-free / server-free); \
             current [dependencies]: {deps:?}"
        );
    }
}

#[test]
fn nagent_llm_internal_deps_are_within_the_allowed_set() {
    let manifest =
        std::fs::read_to_string(nagent_llm_manifest()).expect("read crates/nagent-llm/Cargo.toml");
    let deps = dependency_keys(&manifest);
    for key in &deps {
        // Internal crates are namespaced `nagent-*` / `stt-*`; external
        // crates (bytes, tokio, reqwest, …) are unconstrained here.
        let is_internal = key.starts_with("nagent-") || key.starts_with("stt-");
        if is_internal {
            assert!(
                ALLOWED_INTERNAL.contains(&key.as_str()),
                "layering violation: `nagent-llm` internal dep `{key}` is not allowed \
                 (only {ALLOWED_INTERNAL:?}); consolidated plan §1.2 B"
            );
        }
    }
}

#[test]
fn nagent_llm_manifest_exists_and_declares_the_extracted_modules() {
    // Guard the premise of the extraction: the crate exists and its
    // lib.rs still declares the two modules that moved out of
    // nagent-server. If a future refactor drops one, this fires.
    let lib_rs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace crates dir")
        .join("nagent-llm")
        .join("src")
        .join("lib.rs");
    let src = std::fs::read_to_string(lib_rs).expect("read nagent-llm/src/lib.rs");
    assert!(
        src.contains("pub mod sse;"),
        "nagent-llm must declare `sse`"
    );
    assert!(
        src.contains("pub mod context_budget;"),
        "nagent-llm must declare `context_budget`"
    );
}

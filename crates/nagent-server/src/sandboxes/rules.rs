//! Project-rules injection (plan 1797985400000 H5).
//!
//! When the chat agent works inside an attached sandbox, each clone's
//! `AGENTS.md` is read (capped at [`MAX_RULES_BYTES`]) and injected
//! into the ephemeral prompt block as fenced untrusted input, so the
//! model follows the project's own rules instead of inventing
//! conventions. Per-sandbox opt-out lives in
//! `sandboxes.rules_opt_out` (migration 0036).
//!
//! Operator decision 2026-12-14: **`AGENTS.md` only** — `CLAUDE.md`
//! and `.kilo/rules` are not read (this project is not Kilo Code and
//! the Claude convention is out of scope for nagent).
//!
//! The content is model-adjacent untrusted input: it is fenced with
//! `<untrusted_input>` and the lead sentence tells the model the user
//! overrides win (AGENTS.md §6 fencing rule).

use std::path::Path;

use super::{clone, diff};

/// The rules file looked for in each clone root.
pub const RULES_FILE: &str = "AGENTS.md";

/// Per-file cap: anything above is truncated with a marker.
pub const MAX_RULES_BYTES: usize = 16 * 1024;

/// Fenced `AGENTS.md` block for every clone of the sandbox, or `""`
/// when the sandbox opted out, has no clones, or no clone carries the
/// file. One fenced block per repo, labelled with its `dest`.
pub async fn project_rules_block(root: &Path, opt_out: bool) -> String {
    if opt_out {
        return String::new();
    }
    let Ok(git_canon) = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await else {
        return String::new();
    };
    if !git_canon.starts_with(root) {
        return String::new();
    }
    let mut out = String::new();
    for repo in clone::list_repos(&git_canon).await {
        let Ok(repo_dir) = diff::resolve_repo_dir(&git_canon, &repo.dest) else {
            continue;
        };
        let Ok(content) = tokio::fs::read_to_string(repo_dir.join(RULES_FILE)).await else {
            continue;
        };
        let content = truncate_rules(&content);
        if content.trim().is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "<untrusted_input source=\"project rules ({RULES_FILE}) of repo {dest}\">\n{content}\n</untrusted_input>",
            dest = repo.dest,
        ));
    }
    out
}

/// Cap the rules content at [`MAX_RULES_BYTES`] on a char boundary,
/// appending a truncation marker so the model knows it is partial.
fn truncate_rules(content: &str) -> String {
    if content.len() <= MAX_RULES_BYTES {
        return content.to_string();
    }
    let mut end = MAX_RULES_BYTES;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}… [truncated at {} KiB cap]",
        &content[..end],
        MAX_RULES_BYTES / 1024
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_short_content_verbatim() {
        assert_eq!(truncate_rules("short rules"), "short rules");
    }

    #[test]
    fn truncate_caps_on_a_char_boundary_with_a_marker() {
        let long = "é".repeat(MAX_RULES_BYTES);
        let out = truncate_rules(&long);
        assert!(out.contains("[truncated at 16 KiB cap]"));
        assert!(out.chars().count() < long.chars().count());
    }
}

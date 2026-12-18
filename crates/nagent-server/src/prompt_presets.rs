//! System prompt preset library (plan P2-1 A3).
//!
//! Two sources, merged by name:
//!
//! - the embedded presets under `src/static/prompts/` — compiled into
//!   the binary and served by the static handler like every other
//!   first-party asset;
//! - the operator-extensible directory `[llm].prompt_presets_dir`
//!   (`LLM_PROMPT_PRESETS_DIR`) — plain `.md` files read per request,
//!   so an operator can drop a new preset in without a rebuild (and
//!   without a restart: the directory is scanned on every listing).
//!
//! Routes (protected subtree, so they inherit `RequireAuth` + CSRF):
//!
//! - `GET /api/prompt-presets` — `{ "data": [{ "name", "source" }] }`,
//!   sorted by name; on a name collision the operator file wins and
//!   the embedded preset is hidden.
//! - `GET /api/prompt-presets/{name}` — the preset's markdown body as
//!   `text/markdown`; `404` for an unknown or unsafe name.
//!
//! Names are file stems restricted to `[A-Za-z0-9_-]`, at most 64
//! chars — the same shape the decision-sentinel ids use, so a
//! path-injected value can never escape the presets directory (`..`,
//! slashes and NUL are rejected before any filesystem call).

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;

use crate::http::static_assets::StaticAssets;
use crate::state::AppState;

const NAME_MAX: usize = 64;

fn is_safe_preset_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= NAME_MAX
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn operator_presets_dir(configured: Option<&str>) -> Option<PathBuf> {
    let dir = configured?.trim();
    if dir.is_empty() {
        return None;
    }
    Some(PathBuf::from(dir))
}

fn embedded_preset_names() -> Vec<String> {
    let mut names = Vec::new();
    for path in StaticAssets::iter() {
        let Some(stem) = path
            .strip_prefix("prompts/")
            .and_then(|rest| rest.strip_suffix(".md"))
        else {
            continue;
        };
        if is_safe_preset_name(stem) {
            names.push(stem.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

fn operator_preset_names(dir: &StdPath) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if !entry.path().is_file() || !is_safe_preset_name(stem) {
            continue;
        }
        names.push(stem.to_string());
    }
    names.sort();
    names.dedup();
    names
}

/// `GET /api/prompt-presets` — list the merged preset catalogue.
///
/// The operator directory is scanned first: a name it provides hides
/// the embedded preset of the same name, so operators can override the
/// shipped presets without removing them from the binary.
pub async fn list_prompt_presets_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let dir = operator_presets_dir(state.config.llm.prompt_presets_dir.as_deref());
    let operator_names = match &dir {
        Some(d) => {
            let d = d.clone();
            tokio::task::spawn_blocking(move || operator_preset_names(&d))
                .await
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    let embedded_names = embedded_preset_names();

    let mut seen = HashSet::new();
    let mut data = Vec::new();
    for name in operator_names {
        if seen.insert(name.clone()) {
            data.push(json!({ "name": name, "source": "operator" }));
        }
    }
    for name in embedded_names {
        if seen.insert(name.clone()) {
            data.push(json!({ "name": name, "source": "built-in" }));
        }
    }
    Json(json!({ "data": data, "count": data.len() }))
}

/// `GET /api/prompt-presets/{name}` — one preset's markdown body.
///
/// The filesystem read runs on the blocking pool; the embedded fallback
/// is a binary-segment slice and stays inline.
pub async fn get_prompt_preset_handler(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Response {
    if !is_safe_preset_name(&name) {
        return (StatusCode::NOT_FOUND, "preset not found").into_response();
    }
    let dir = operator_presets_dir(state.config.llm.prompt_presets_dir.as_deref());
    let body = if let Some(dir) = dir {
        let path = dir.join(format!("{name}.md"));
        match tokio::task::spawn_blocking(move || std::fs::read_to_string(&path)).await {
            Ok(Ok(content)) => Some(content),
            _ => read_embedded_preset(&name),
        }
    } else {
        read_embedded_preset(&name)
    };
    match body {
        Some(body) => (
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            body,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "preset not found").into_response(),
    }
}

fn read_embedded_preset(name: &str) -> Option<String> {
    let file = StaticAssets::get(&format!("prompts/{name}.md"))?;
    String::from_utf8(file.data.into_owned()).ok()
}

/// Mount the preset routes. Always mounted: the catalogue is the three
/// embedded presets even when no operator directory is configured. The
/// router state (`Arc<AppState>`) is attached by the final
/// `.with_state(state)` in `http::build_router`, same as every other
/// protected-subsystem router.
pub fn build_prompt_presets_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/prompt-presets", get(list_prompt_presets_handler))
        .route("/api/prompt-presets/{name}", get(get_prompt_preset_handler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_names_reject_path_injection() {
        assert!(!is_safe_preset_name(".."));
        assert!(!is_safe_preset_name("../etc/passwd"));
        assert!(!is_safe_preset_name("a/b"));
        assert!(!is_safe_preset_name(""));
        assert!(!is_safe_preset_name(&"x".repeat(NAME_MAX + 1)));
        assert!(is_safe_preset_name("concise-translator"));
        assert!(is_safe_preset_name("sre_copilot2"));
    }

    #[test]
    fn embedded_presets_are_listed_and_sorted() {
        let names = embedded_preset_names();
        assert!(names.contains(&"concise-translator".to_string()));
        assert!(names.contains(&"sre-copilot".to_string()));
        assert!(names.contains(&"code-reviewer".to_string()));
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn embedded_preset_bodies_are_readable_utf8() {
        for name in ["concise-translator", "sre-copilot", "code-reviewer"] {
            let body = read_embedded_preset(name).expect("embedded preset must read");
            assert!(
                body.contains('#'),
                "preset {name} must be a markdown fragment"
            );
            assert!(!body.trim().is_empty());
        }
        assert!(read_embedded_preset("does-not-exist").is_none());
        assert!(read_embedded_preset("../secrets").is_none());
    }

    #[test]
    fn operator_dir_resolution_trims_and_rejects_blank() {
        assert!(operator_presets_dir(None).is_none());
        assert!(operator_presets_dir(Some("")).is_none());
        assert!(operator_presets_dir(Some("   ")).is_none());
        assert_eq!(
            operator_presets_dir(Some(" /tmp/presets ")).as_deref(),
            Some(StdPath::new("/tmp/presets")),
        );
    }

    #[test]
    fn operator_dir_scan_lists_only_safe_md_files() {
        let dir =
            std::env::temp_dir().join(format!("nagent-prompt-presets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("my-preset.md"), "# Mine").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a preset").unwrap();
        std::fs::create_dir(dir.join("subdir.md")).unwrap();

        let names = operator_preset_names(&dir);
        assert_eq!(names, vec!["my-preset".to_string()]);

        std::fs::remove_dir_all(&dir).ok();
    }
}

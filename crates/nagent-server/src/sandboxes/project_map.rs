//! Project-map detection: given one
//! project root (a clone `<sandbox_root>/git/<dest>`, or any allowed
//! subdir), read its manifests and produce a `ProjectMap` — detected
//! ecosystem + suggested build/test/lint/fmt/check commands. The
//! detector is pure filesystem reading; it never widens the exec
//! allowlist — a suggested command whose `argv[0]` is not in the
//! configured `[sandboxes].allowed_commands` is flagged `not_allowed`
//! in the map and never silently runnable (fail-closed).
//!
//! Maps are cached in the `project_maps` table
//! keyed by `(user_id, canonical project_root)`; freshness is
//! decided by re-fingerprinting the stored manifests (sha256 + mtime)
//! plus a TTL. Paths in the map are the user's own sandbox paths —
//! returnable to that user, never logged (AGENTS.md §6).

use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Default cache TTL for a stored project map.
pub const DEFAULT_MAP_TTL_SECS: i64 = 24 * 3600;
/// Cap on the number of manifest fingerprints per map.
pub const MAX_MANIFESTS: usize = 32;
/// Cap on the maps injected into one run's prompt block.
pub const MAX_INJECTED_MAPS: usize = 10;
/// Cap on the maps returned by `GET …/project-maps`.
pub const MAX_LISTED_MAPS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Rust,
    JsTs,
    Go,
    Python,
    Make,
    Unknown,
}

impl Ecosystem {
    pub fn as_str(self) -> &'static str {
        match self {
            Ecosystem::Rust => "rust",
            Ecosystem::JsTs => "js_ts",
            Ecosystem::Go => "go",
            Ecosystem::Python => "python",
            Ecosystem::Make => "make",
            Ecosystem::Unknown => "unknown",
        }
    }
}

/// One suggested command line. `command` is the full display string
/// (e.g. `cargo build`); `not_allowed` is true when `argv[0]` is not
/// in the configured exec allowlist — the map suggests, the gate
/// decides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapCommand {
    pub command: String,
    pub not_allowed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commands {
    pub build: Option<MapCommand>,
    pub test: Option<MapCommand>,
    pub lint: Option<MapCommand>,
    pub fmt: Option<MapCommand>,
    pub check: Option<MapCommand>,
}

/// (path relative to the project root, sha256 of contents, mtime
/// secs) — used to invalidate a cached map when a manifest changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFingerprint {
    pub path: String,
    pub sha256: String,
    pub mtime_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMap {
    pub root: String,
    /// The clone `dest` when the root is `<sandbox_root>/git/<dest>`.
    pub repo: Option<String>,
    pub ecosystem: Ecosystem,
    pub manifests: Vec<ManifestFingerprint>,
    pub commands: Commands,
    /// Raw `workspace.members` globs for a Rust monorepo.
    pub workspace_members: Vec<String>,
    pub detected_at: String,
}

/// Manifest filenames fingerprinted when present at the project root.
const MANIFEST_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "go.mod",
    "go.sum",
    "pyproject.toml",
    "requirements.txt",
    "poetry.lock",
    "uv.lock",
    "Makefile",
];

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// Fingerprint one manifest file; `None` when absent/unreadable.
fn fingerprint(root: &Path, name: &str) -> Option<ManifestFingerprint> {
    let path = root.join(name);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let mtime_secs = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(ManifestFingerprint {
        path: name.to_string(),
        sha256: sha256_hex(&bytes),
        mtime_secs,
    })
}

/// Fingerprint every known manifest present under `root`, capped.
pub fn fingerprint_manifests(root: &Path) -> Vec<ManifestFingerprint> {
    MANIFEST_FILES
        .iter()
        .filter_map(|n| fingerprint(root, n))
        .take(MAX_MANIFESTS)
        .collect()
}

/// True when every stored fingerprint still matches the file on disk
/// (content sha256; mtime is informational only — an editor rewriting
/// identical content does not invalidate the cache).
pub fn manifests_unchanged(root: &Path, stored: &[ManifestFingerprint]) -> bool {
    stored
        .iter()
        .all(|fp| fingerprint(root, &fp.path).is_some_and(|current| current.sha256 == fp.sha256))
}

fn cmd(command: &str, allowed: &[String]) -> MapCommand {
    let argv0 = command.split_whitespace().next().unwrap_or("");
    MapCommand {
        command: command.to_string(),
        not_allowed: !allowed.iter().any(|a| a == argv0),
    }
}

/// Raw `[workspace].members` globs of a Rust manifest, best-effort.
fn rust_workspace_members(root: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    doc.get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `package.json` script names present in the manifest.
fn js_scripts(root: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    doc.get("scripts")
        .and_then(|s| s.as_object())
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

/// Detect the project map of `root`. `repo` is the clone `dest` when
/// the root is a clone. `allowed_commands` is the effective
/// `[sandboxes].allowed_commands` list used only to flag
/// `not_allowed` suggestions.
pub fn detect_project_map(
    root: &Path,
    repo: Option<&str>,
    allowed_commands: &[String],
) -> ProjectMap {
    let manifests = fingerprint_manifests(root);
    let has = |name: &str| manifests.iter().any(|m| m.path == name);

    let (ecosystem, commands, workspace_members) = if has("Cargo.toml") {
        (
            Ecosystem::Rust,
            Commands {
                build: Some(cmd("cargo build", allowed_commands)),
                test: Some(cmd("cargo test", allowed_commands)),
                lint: Some(cmd("cargo clippy", allowed_commands)),
                fmt: Some(cmd("cargo fmt", allowed_commands)),
                check: Some(cmd("cargo check", allowed_commands)),
            },
            rust_workspace_members(root),
        )
    } else if has("package.json") {
        let scripts = js_scripts(root);
        let has_script = |n: &str| scripts.iter().any(|s| s == n);
        let run = |n: &str| format!("npm run {n}");
        (
            Ecosystem::JsTs,
            Commands {
                build: has_script("build").then(|| cmd(&run("build"), allowed_commands)),
                test: has_script("test").then(|| cmd(&run("test"), allowed_commands)),
                lint: has_script("lint").then(|| cmd(&run("lint"), allowed_commands)),
                fmt: has_script("fmt").then(|| cmd(&run("fmt"), allowed_commands)),
                check: has_script("check").then(|| cmd(&run("check"), allowed_commands)),
            },
            Vec::new(),
        )
    } else if has("go.mod") {
        (
            Ecosystem::Go,
            Commands {
                build: Some(cmd("go build ./...", allowed_commands)),
                test: Some(cmd("go test ./...", allowed_commands)),
                lint: Some(cmd("go vet ./...", allowed_commands)),
                fmt: Some(cmd("gofmt -l .", allowed_commands)),
                check: Some(cmd("go build ./...", allowed_commands)),
            },
            Vec::new(),
        )
    } else if has("pyproject.toml") || has("requirements.txt") {
        (
            Ecosystem::Python,
            Commands {
                build: Some(cmd("python3 -m build", allowed_commands)),
                test: Some(cmd("python3 -m pytest", allowed_commands)),
                lint: Some(cmd("ruff check .", allowed_commands)),
                fmt: Some(cmd("ruff format .", allowed_commands)),
                check: Some(cmd("python3 -m compileall .", allowed_commands)),
            },
            Vec::new(),
        )
    } else if has("Makefile") {
        (
            Ecosystem::Make,
            Commands {
                build: Some(cmd("make", allowed_commands)),
                test: Some(cmd("make test", allowed_commands)),
                lint: Some(cmd("make lint", allowed_commands)),
                fmt: Some(cmd("make fmt", allowed_commands)),
                check: Some(cmd("make check", allowed_commands)),
            },
            Vec::new(),
        )
    } else {
        (Ecosystem::Unknown, Commands::default(), Vec::new())
    };

    ProjectMap {
        root: root.to_string_lossy().into_owned(),
        repo: repo.map(str::to_string),
        ecosystem,
        manifests,
        commands,
        workspace_members,
        detected_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    }
}

/// Compact view injected into a run's LLM prompt block: repo +
/// ecosystem + commands only (no fingerprints, no absolute root).
pub fn compact_view(map: &ProjectMap) -> serde_json::Value {
    let cmd = |c: &Option<MapCommand>| {
        c.as_ref().map(|c| {
            serde_json::json!({
                "command": c.command,
                "not_allowed": c.not_allowed,
            })
        })
    };
    let mut commands = serde_json::Map::new();
    for (key, slot) in [
        ("build", &map.commands.build),
        ("test", &map.commands.test),
        ("lint", &map.commands.lint),
        ("fmt", &map.commands.fmt),
        ("check", &map.commands.check),
    ] {
        if let Some(v) = cmd(slot) {
            commands.insert(key.to_string(), v);
        }
    }
    let mut v = serde_json::json!({
        "repo": map.repo,
        "ecosystem": map.ecosystem.as_str(),
        "commands": serde_json::Value::Object(commands),
    });
    if !map.workspace_members.is_empty() {
        v["workspace_members"] = serde_json::json!(map.workspace_members);
    }
    v
}

/// Resolve a caller-supplied relative `path` under the sandbox root,
/// containment-checked after canonicalisation (symlink escape
/// refused). Used by `?path=` on the project-map route.
pub fn resolve_subdir(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains("..") {
        return Err("path must be a relative subdir without `..`".into());
    }
    let joined = root.join(rel);
    let canon = std::fs::canonicalize(&joined).map_err(|_| "path not found".to_string())?;
    if !canon.starts_with(root) {
        return Err("path escapes the sandbox root".into());
    }
    Ok(canon)
}

/// Core of the cache: cached row when it is unexpired and its
/// manifest fingerprints still match, else re-detect + upsert. The
/// root must already be canonicalised and confined under `base_dir`
/// by the caller.
async fn compute_or_cached(
    sb: &super::SandboxesState,
    user_id: uuid::Uuid,
    project_root: &Path,
    repo: Option<&str>,
) -> Result<(ProjectMap, bool), String> {
    let root_str = project_root.to_string_lossy().into_owned();
    let scoped = sb.store.for_user(user_id).project_maps();
    if let Some(row) = scoped
        .get(&root_str)
        .await
        .map_err(|e| format!("project_maps read: {e}"))?
    {
        let expired = row.expires_at <= chrono::Utc::now();
        let manifests: Vec<ManifestFingerprint> = serde_json::from_str(&row.manifests)
            .map_err(|e| format!("project_maps manifests decode: {e}"))?;
        let root = project_root.to_path_buf();
        let unchanged = tokio::task::spawn_blocking(move || manifests_unchanged(&root, &manifests))
            .await
            .map_err(|e| format!("fingerprint join: {e}"))?;
        if !expired && unchanged {
            let map: ProjectMap =
                serde_json::from_str(&row.map).map_err(|e| format!("project_maps decode: {e}"))?;
            return Ok((map, true));
        }
    }
    let detected = detect_and_store(sb, user_id, project_root, repo).await?;
    Ok((detected, false))
}

/// Detect + persist one map (spawn_blocking around the fs reads).
async fn detect_and_store(
    sb: &super::SandboxesState,
    user_id: uuid::Uuid,
    project_root: &Path,
    repo: Option<&str>,
) -> Result<ProjectMap, String> {
    let root = project_root.to_path_buf();
    let repo = repo.map(str::to_string);
    let allowed = sb.cfg.allowed_commands.clone();
    let detected =
        tokio::task::spawn_blocking(move || detect_project_map(&root, repo.as_deref(), &allowed))
            .await
            .map_err(|e| format!("detect join: {e}"))?;
    let map_json = serde_json::to_string(&detected).map_err(|e| e.to_string())?;
    let manifests_json = serde_json::to_string(&detected.manifests).map_err(|e| e.to_string())?;
    sb.store
        .for_user(user_id)
        .project_maps()
        .put(nagent_db::types::NewProjectMap {
            project_root: detected.root.clone(),
            repo: detected.repo.clone(),
            ecosystem: detected.ecosystem.as_str().to_string(),
            map: map_json,
            manifests: manifests_json,
            ttl_secs: DEFAULT_MAP_TTL_SECS,
        })
        .await
        .map_err(|e| format!("project_maps write: {e}"))?;
    Ok(detected)
}

/// Serve the map of one project root as JSON with a `cached` flag.
/// Replace the serialized absolute `root` with its path relative to
/// `base_dir`: API responses must never carry the server-side
/// absolute layout (same hygiene rule as the sandbox `root` field).
fn relativize_serialized_root(v: &mut serde_json::Value, map: &ProjectMap, base_dir: &Path) {
    let rel = Path::new(&map.root)
        .strip_prefix(base_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    v["root"] = serde_json::json!(rel);
}

pub async fn get_or_compute(
    sb: &super::SandboxesState,
    user_id: uuid::Uuid,
    project_root: &Path,
    repo: Option<&str>,
) -> Result<(serde_json::Value, bool), String> {
    let (map, cached) = compute_or_cached(sb, user_id, project_root, repo).await?;
    let mut v = serde_json::to_value(&map).map_err(|e| e.to_string())?;
    v["cached"] = serde_json::json!(cached);
    relativize_serialized_root(&mut v, &map, &sb.base_dir);
    Ok((v, cached))
}

/// Maps of every clone under `<root>/git/` (compute-on-miss per repo,
/// capped) — used both by `GET …/project-maps` and by the run-prompt
/// injection. Roots are confined under `root` by construction
/// (`resolve_repo_dir`).
pub async fn maps_for_root(
    sb: &super::SandboxesState,
    user_id: uuid::Uuid,
    root: &Path,
    cap: usize,
) -> Vec<serde_json::Value> {
    maps_for_root_structs(sb, user_id, root, cap)
        .await
        .into_iter()
        .map(|(map, cached)| {
            let mut v = serde_json::to_value(&map).unwrap_or(serde_json::Value::Null);
            v["cached"] = serde_json::json!(cached);
            if let Some(repo) = &map.repo {
                v["repo"] = serde_json::json!(repo);
            }
            relativize_serialized_root(&mut v, &map, &sb.base_dir);
            v
        })
        .collect()
}

/// Same as [`maps_for_root`] but returns the typed maps for the
/// run-prompt hint builder.
pub async fn maps_for_root_structs(
    sb: &super::SandboxesState,
    user_id: uuid::Uuid,
    root: &Path,
    cap: usize,
) -> Vec<(ProjectMap, bool)> {
    let Ok(git_canon) = tokio::fs::canonicalize(root.join(super::clone::GIT_DIR_NAME)).await else {
        return Vec::new();
    };
    if !git_canon.starts_with(root) {
        return Vec::new();
    }
    let repos = super::clone::list_repos(&git_canon).await;
    let mut out = Vec::new();
    for info in repos.into_iter().take(cap) {
        let Ok(dir) = super::diff::resolve_repo_dir(&git_canon, &info.dest) else {
            continue;
        };
        match compute_or_cached(sb, user_id, &dir, Some(&info.dest)).await {
            Ok(pair) => out.push(pair),
            Err(_) => continue,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nagent-pmap-test-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn all() -> Vec<String> {
        ["cargo", "npm", "go", "gofmt", "python3", "make"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn detects_rust_with_workspace_members() {
        let dir = tmp("rust");
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"x\"\n[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\n",
        )
        .unwrap();
        let map = detect_project_map(&dir, Some("demo"), &all());
        assert_eq!(map.ecosystem, Ecosystem::Rust);
        assert_eq!(map.repo.as_deref(), Some("demo"));
        assert_eq!(map.commands.build.as_ref().unwrap().command, "cargo build");
        assert!(!map.commands.build.as_ref().unwrap().not_allowed);
        assert_eq!(map.workspace_members, vec!["crates/a", "crates/b"]);
        assert!(map.manifests.iter().any(|m| m.path == "Cargo.toml"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flags_not_allowed_commands() {
        let dir = tmp("py");
        std::fs::write(dir.join("requirements.txt"), "flask\n").unwrap();
        let map = detect_project_map(&dir, None, &all());
        assert_eq!(map.ecosystem, Ecosystem::Python);
        assert!(!map.commands.test.as_ref().unwrap().not_allowed);
        assert!(map.commands.lint.as_ref().unwrap().not_allowed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_js_from_package_scripts() {
        let dir = tmp("js");
        std::fs::write(
            dir.join("package.json"),
            r#"{"scripts": {"build": "tsc", "test": "vitest"}}"#,
        )
        .unwrap();
        let map = detect_project_map(&dir, None, &all());
        assert_eq!(map.ecosystem, Ecosystem::JsTs);
        assert_eq!(
            map.commands.build.as_ref().unwrap().command,
            "npm run build"
        );
        assert_eq!(map.commands.fmt, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_go_and_make_fallback() {
        let dir = tmp("go");
        std::fs::write(dir.join("go.mod"), "module example.com/x\n").unwrap();
        let map = detect_project_map(&dir, None, &all());
        assert_eq!(map.ecosystem, Ecosystem::Go);
        assert_eq!(map.commands.fmt.as_ref().unwrap().command, "gofmt -l .");
        let _ = std::fs::remove_dir_all(&dir);

        let dir = tmp("make");
        std::fs::write(dir.join("Makefile"), "all:\n\techo hi\n").unwrap();
        let map = detect_project_map(&dir, None, &all());
        assert_eq!(map.ecosystem, Ecosystem::Make);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_ecosystem_has_no_commands() {
        let dir = tmp("empty");
        let map = detect_project_map(&dir, None, &all());
        assert_eq!(map.ecosystem, Ecosystem::Unknown);
        assert_eq!(map.commands, Commands::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn freshness_tracks_manifest_changes() {
        let dir = tmp("fresh");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let stored = fingerprint_manifests(&dir);
        assert!(manifests_unchanged(&dir, &stored));
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"y\"\n").unwrap();
        assert!(!manifests_unchanged(&dir, &stored));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subdir_resolution_refuses_escape() {
        let dir = tmp("sub");
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        assert!(resolve_subdir(&dir, "inner").is_ok());
        assert!(resolve_subdir(&dir, "../..").is_err());
        assert!(resolve_subdir(&dir, "").is_err());
        assert!(resolve_subdir(&dir, "missing").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_view_omits_fingerprints() {
        let dir = tmp("compact");
        std::fs::write(dir.join("go.mod"), "module x\n").unwrap();
        let map = detect_project_map(&dir, Some("demo"), &all());
        let v = compact_view(&map);
        assert_eq!(v["repo"], "demo");
        assert_eq!(v["ecosystem"], "go");
        assert_eq!(v["commands"]["build"]["command"], "go build ./...");
        assert!(v.get("manifests").is_none());
        assert!(v.get("root").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

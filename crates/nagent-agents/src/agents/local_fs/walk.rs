//! Shared directory walker for the `local_fs` read tools
//! (`local_list_files` / `local_find` / `local_grep`).
//!
//! One iterative DFS (depth-capped, symlink policy applied) instead
//! of three copies. Entries whose name matches the skip set are not
//! emitted (directories are not descended into either) and are
//! counted in [`WalkStats::skipped_entries`]. The skip set of a
//! directory is:
//!
//! - `.git` (always) and the operator-configured `skip_dirs`;
//! - when `detect_project_dirs` is on, the build/dependency dirs
//!   implied by the marker files present in that directory
//!   (`Cargo.toml` → `target`, `package.json` → `node_modules`, …);
//! - when `detect_project_dirs` is on, the slash-less directory
//!   patterns of every `.gitignore` found along the path (inherited
//!   by the whole subtree). Anchored patterns (containing `/`) and
//!   negations (`!…`) are not interpreted — the full gitignore
//!   semantics would need the `ignore` crate.
//!
//! The skip only applies to walking: an explicit `path` resolved by
//! `FsSandbox::resolve_target` (e.g. `local_read_file` on
//! `target/debug/x`) is unaffected.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::sandbox::{MAX_LIST_DEPTH, glob_match};
use crate::LocalFsAgentConfig;

/// Marker file → directories it makes skippable in that project.
const PROJECT_MARKERS: &[(&str, &[&str])] = &[
    ("Cargo.toml", &["target"]),
    ("package.json", &["node_modules"]),
    (
        "pyproject.toml",
        &["__pycache__", ".venv", "venv", "*.egg-info"],
    ),
    ("requirements.txt", &["__pycache__", ".venv", "venv"]),
    ("setup.py", &["__pycache__", "*.egg-info"]),
];

pub(crate) struct WalkRules {
    forced_skip: Vec<String>,
    detect_project_dirs: bool,
    follow_symlinks: bool,
}

impl WalkRules {
    pub(crate) fn from_config(cfg: &LocalFsAgentConfig) -> Self {
        Self {
            forced_skip: cfg.skip_dirs.clone(),
            detect_project_dirs: cfg.detect_project_dirs,
            follow_symlinks: cfg.follow_symlinks,
        }
    }
}

#[derive(Default)]
pub(crate) struct WalkStats {
    pub skipped_entries: usize,
    pub skipped_symlink: usize,
    pub skipped_unreadable: usize,
}

pub(crate) enum WalkItem {
    Dir { rel: String },
    File { path: PathBuf, rel: String },
}

/// Iterative DFS under `root`. `emit` returns `false` to stop the
/// walk early. Symlinked directories inside the root are emitted as
/// `Dir` but never descended into (loop protection); refused
/// symlinks are counted in `stats`.
pub(crate) fn walk(
    root: &Path,
    rules: &WalkRules,
    stats: &mut WalkStats,
    emit: &mut dyn FnMut(WalkItem) -> bool,
) {
    // The stack carries the .gitignore patterns inherited from the
    // ancestor directories (they apply to the whole subtree).
    let mut stack: Vec<(PathBuf, String, usize, Vec<String>)> =
        vec![(root.to_path_buf(), String::new(), 0, Vec::new())];
    while let Some((dir, rel_dir, depth, inherited)) = stack.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                stats.skipped_unreadable += 1;
                continue;
            }
        };
        let entries: Vec<_> = read_dir.flatten().collect();
        let names: HashSet<String> = entries
            .iter()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();

        let mut skip: Vec<String> = Vec::with_capacity(rules.forced_skip.len() + 8);
        skip.push(".git".to_string());
        skip.extend(rules.forced_skip.iter().cloned());
        skip.extend(inherited.iter().cloned());
        let mut own_gitignore: Vec<(String, bool)> = Vec::new();
        if rules.detect_project_dirs {
            for (marker, dirs) in PROJECT_MARKERS {
                if names.contains(*marker) {
                    skip.extend(dirs.iter().map(|s| s.to_string()));
                }
            }
            if names.contains(".gitignore")
                && let Ok(content) = std::fs::read_to_string(dir.join(".gitignore"))
            {
                own_gitignore = parse_gitignore_dir_patterns(&content);
                skip.extend(own_gitignore.iter().map(|(p, _)| p.clone()));
            }
        }
        // Only non-anchored patterns propagate to the subtree; a
        // leading `/` anchors the pattern to this directory.
        let child_inherited: Vec<String> = inherited
            .iter()
            .cloned()
            .chain(
                own_gitignore
                    .iter()
                    .filter(|(_, anchored)| !anchored)
                    .map(|(p, _)| p.clone()),
            )
            .collect();

        for entry in entries {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let rel = if rel_dir.is_empty() {
                name_str.to_string()
            } else {
                format!("{rel_dir}/{name_str}")
            };
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => {
                    stats.skipped_unreadable += 1;
                    continue;
                }
            };
            if file_type.is_symlink() {
                if rules.follow_symlinks {
                    match entry.path().canonicalize() {
                        Ok(canon) if canon.starts_with(root) => {
                            let item = if canon.is_dir() {
                                WalkItem::Dir { rel }
                            } else {
                                WalkItem::File { path: canon, rel }
                            };
                            if !emit(item) {
                                return;
                            }
                        }
                        _ => stats.skipped_symlink += 1,
                    }
                } else {
                    stats.skipped_symlink += 1;
                }
                continue;
            }
            // The skip set applies to any entry name (gitignore
            // patterns match files too); only directories would be
            // descended into, so skipping a file just hides it.
            if skip
                .iter()
                .any(|p| p == name_str || glob_match(p, name_str))
            {
                stats.skipped_entries += 1;
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_LIST_DEPTH {
                    stack.push((
                        entry.path(),
                        rel.clone(),
                        depth + 1,
                        child_inherited.clone(),
                    ));
                }
                if !emit(WalkItem::Dir { rel }) {
                    return;
                }
                continue;
            }
            if !emit(WalkItem::File {
                path: entry.path(),
                rel,
            }) {
                return;
            }
        }
    }
}

/// Directory patterns of a `.gitignore` as `(pattern, anchored)`.
/// Comments and negations are dropped; a leading `/` marks the
/// pattern anchored to this directory, a `/` anywhere else (path
/// pattern) drops it — full gitignore semantics would need the
/// `ignore` crate (see module docs).
fn parse_gitignore_dir_patterns(content: &str) -> Vec<(String, bool)> {
    content
        .lines()
        .filter_map(|raw| {
            let l = raw.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with('!') {
                return None;
            }
            let (anchored, l) = match l.strip_prefix('/') {
                Some(rest) => (true, rest),
                None => (false, l),
            };
            let l = l.strip_suffix('/').unwrap_or(l);
            if l.contains('/') {
                return None;
            }
            Some((l.to_string(), anchored))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalFsAgentConfig;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("nagent-walk-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(d.join("proj/src")).unwrap();
            std::fs::create_dir_all(d.join("proj/target/debug")).unwrap();
            std::fs::create_dir_all(d.join("proj/node_modules/pkg")).unwrap();
            std::fs::create_dir_all(d.join("plain/target")).unwrap();
            std::fs::create_dir_all(d.join("proj/dist")).unwrap();
            std::fs::write(d.join("proj/Cargo.toml"), "[package]\n").unwrap();
            std::fs::write(d.join("proj/package.json"), "{}\n").unwrap();
            std::fs::write(
                d.join("proj/.gitignore"),
                "# build\n/dist\n*.log\n!keep.log\nsrc/generated/\n",
            )
            .unwrap();
            std::fs::write(d.join("proj/src/main.rs"), "fn main() {}\n").unwrap();
            std::fs::write(d.join("proj/target/debug/app"), "bin\n").unwrap();
            std::fs::write(d.join("proj/node_modules/pkg/index.js"), "x\n").unwrap();
            std::fs::write(d.join("plain/target/x.txt"), "not a rust build dir\n").unwrap();
            std::fs::write(d.join("proj/dist/bundle.js"), "x\n").unwrap();
            std::fs::write(d.join("proj/error.log"), "x\n").unwrap();
            Self(d)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn collect(root: &Path, cfg: &LocalFsAgentConfig) -> (Vec<String>, WalkStats) {
        let rules = WalkRules::from_config(cfg);
        let mut stats = WalkStats::default();
        let mut files = Vec::new();
        walk(root, &rules, &mut stats, &mut |item| {
            if let WalkItem::File { rel, .. } = item {
                files.push(rel);
            }
            true
        });
        files.sort();
        (files, stats)
    }

    fn cfg(root: &Path) -> LocalFsAgentConfig {
        LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    #[test]
    fn project_markers_skip_build_dirs_only_inside_projects() {
        let tmp = Tmp::new();
        let (files, stats) = collect(&tmp.0, &cfg(&tmp.0));
        assert!(files.contains(&"proj/src/main.rs".to_string()));
        assert!(!files.iter().any(|f| f.starts_with("proj/target/")));
        assert!(!files.iter().any(|f| f.starts_with("proj/node_modules/")));
        assert!(!files.iter().any(|f| f.starts_with("proj/dist/")));
        assert!(!files.iter().any(|f| f.ends_with(".log")));
        // `plain/target` is not inside a Rust project: kept.
        assert!(files.contains(&"plain/target/x.txt".to_string()));
        // proj/target + proj/node_modules + proj/dist + proj/error.log
        assert_eq!(stats.skipped_entries, 4);
    }

    #[test]
    fn detection_can_be_disabled() {
        let tmp = Tmp::new();
        let mut c = cfg(&tmp.0);
        c.detect_project_dirs = false;
        let (files, stats) = collect(&tmp.0, &c);
        assert!(files.iter().any(|f| f.starts_with("proj/target/")));
        assert!(files.iter().any(|f| f.starts_with("proj/node_modules/")));
        assert!(files.iter().any(|f| f.starts_with("proj/dist/")));
        assert_eq!(stats.skipped_entries, 0);
    }

    #[test]
    fn forced_skip_dirs_always_apply() {
        let tmp = Tmp::new();
        let mut c = cfg(&tmp.0);
        c.detect_project_dirs = false;
        c.skip_dirs = vec!["plain".to_string(), "*.rs".to_string()];
        let (files, stats) = collect(&tmp.0, &c);
        assert!(!files.iter().any(|f| f.starts_with("plain/")));
        assert!(!files.iter().any(|f| f.ends_with(".rs")));
        assert_eq!(stats.skipped_entries, 2); // plain/ dir + main.rs file
    }

    #[test]
    fn gitignore_patterns_are_parsed() {
        let pats = parse_gitignore_dir_patterns(
            "# c\n/dist\n*.log\n!keep.log\nsrc/generated/\n\ntarget\n",
        );
        assert_eq!(
            pats,
            vec![
                ("dist".to_string(), true),
                ("*.log".to_string(), false),
                ("target".to_string(), false),
            ]
        );
    }
}

//! Read-only directory tree + file content + git status for the
//! sandbox worktree explorer (plan 1797927782729).
//!
//! Same confinement as the `local_*` tools: lexical validation (no
//! `..`, absolute, control chars, `~`/`$`), symlink refusal, canonical
//! confinement. Git: read-only verbs only, scrubbed env (PATH+HOME),
//! no credential (AGENTS.md §6).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

pub const MAX_TREE_ENTRIES: usize = 1000;
pub const MAX_FILE_BYTES: usize = 256 * 1024;
pub const MAX_FILE_LINES: usize = 10_000;
const GIT_TIMEOUT_MS: u64 = 5_000;
const GIT_CAP: usize = 64 * 1024;

/// Extensions the tree skips and the file viewer refuses — a copy of
/// `nagent_agents::agents::local_fs::sandbox::BINARY_EXTENSIONS`.
/// That module is behind the `local-fs-agent` feature flag, so the
/// explorer cannot reference it without gating its own behaviour on
/// the feature; the list is kept in sync manually instead.
const BINARY_EXTENSIONS: &[&str] = &[
    "exe", "dll", "so", "dylib", "o", "a", "lib", "obj", "class", "jar", "war", "pyc", "pyo",
    "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "bmp", "tif", "tiff", "pdf", "zip", "gz",
    "bz2", "xz", "zst", "tar", "rar", "7z", "lz4", "lzma", "mp3", "mp4", "mkv", "avi", "mov",
    "webm", "wav", "flac", "ogg", "m4a", "sqlite", "sqlite3", "db", "mdb", "DS_Store", "woff",
    "woff2", "ttf", "otf", "eot", "dmg", "iso", "img", "bin", "dat", "pak", "wasm", "node", "elc",
    "beam", "pdb", "nupkg", "snappy", "lz",
];

/// `true` when `path`'s extension is on the binary skip list (same
/// semantics as the `local_*` tool surface).
fn is_binary_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            BINARY_EXTENSIONS.iter().any(|b| *b == lower)
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    /// "dir" | "file".
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TreeResult {
    pub path: String,
    pub entries: Vec<TreeEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileContent {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub total_lines: Option<u64>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitStatusEntry {
    pub path: String,
    /// 2-char XY porcelain code.
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NumstatEntry {
    pub path: String,
    pub added: u64,
    pub deleted: u64,
    /// "modified" | "added" | "deleted" | "renamed".
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NumstatResult {
    pub files: Vec<NumstatEntry>,
    pub stats: super::diff::DiffStats,
    pub truncated: bool,
}

/// Run one read-only git call in `dir` with a scrubbed env and a
/// capped stdout (same posture as `diff.rs::git_capture`).
async fn git_capture(dir: &Path, args: &[&str], cap: usize) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", std::env::var_os("HOME").unwrap_or_default());
    let mut child = cmd.spawn().map_err(|e| format!("git spawn failed: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let read = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = tokio::io::AsyncReadExt::read(&mut stdout, &mut chunk).await?;
            if n == 0 {
                break;
            }
            if buf.len() + n > cap {
                buf.extend_from_slice(&chunk[..cap - buf.len()]);
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok::<Vec<u8>, std::io::Error>(buf)
    };
    let out = tokio::time::timeout(Duration::from_millis(GIT_TIMEOUT_MS), async {
        let buf = read.await?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((buf, status))
    })
    .await
    .map_err(|_| "git timed out".to_string())?
    .map_err(|e| format!("git failed: {e}"))?;
    if !out.1.success() {
        return Err("git exited non-zero".to_string());
    }
    String::from_utf8(out.0).map_err(|e| format!("git output not utf-8: {e}"))
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Ok(());
    }
    if path.chars().any(|c| c.is_control()) {
        return Err("path must not contain control characters".into());
    }
    let p = Path::new(path);
    if p.is_absolute() {
        return Err("path must be relative (absolute paths are refused)".into());
    }
    for c in p.components() {
        match c {
            std::path::Component::Normal(name) => {
                let s = name.to_str().unwrap_or("");
                if s.starts_with('~') || s.starts_with('$') {
                    return Err("path components must not start with `~` or `$`".into());
                }
            }
            std::path::Component::CurDir => {}
            _ => return Err("path must not contain `..` or other special components".into()),
        }
    }
    Ok(())
}

/// Refuse any symlink component between `root` and `joined` (the
/// caller passes both paths; `joined` is lexically built from `root`).
fn refuse_symlink_components(root: &Path, joined: &Path) -> Result<(), String> {
    let Ok(rel) = joined.strip_prefix(root) else {
        return Err("path escapes root".into());
    };
    let mut current = root.to_path_buf();
    for comp in rel.components() {
        current.push(comp.as_os_str());
        if let Ok(meta) = std::fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(format!("`{}` is a symlink; refusing", current.display()));
        }
    }
    Ok(())
}

/// Resolve `rel` under the canonical `root`: lexical validation,
/// symlink refusal, then canonical confinement.
pub fn resolve_confined(root: &Path, rel: &str) -> Result<PathBuf, String> {
    validate_relative_path(rel)?;
    let joined = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    refuse_symlink_components(root, &joined)?;
    let canonical = joined
        .canonicalize()
        .map_err(|e| format!("cannot resolve `{rel}`: {e}"))?;
    if !canonical.starts_with(root) {
        return Err(format!("`{rel}` resolves outside the root"));
    }
    Ok(canonical)
}

/// One directory level of the tree: dirs first, then files, each
/// alphabetical. `.git`, symlinks and binary extensions are skipped.
pub fn list_directory(root: &Path, rel: &str) -> Result<TreeResult, String> {
    let dir = resolve_confined(root, rel)?;
    let meta = std::fs::metadata(&dir).map_err(|e| format!("cannot stat: {e}"))?;
    if !meta.is_dir() {
        return Err(format!("`{rel}` is not a directory"));
    }
    let rd = std::fs::read_dir(&dir).map_err(|e| format!("cannot read dir: {e}"))?;
    let mut dirs: Vec<TreeEntry> = Vec::new();
    let mut files: Vec<TreeEntry> = Vec::new();
    let mut truncated = false;
    for entry in rd.flatten() {
        if dirs.len() + files.len() >= MAX_TREE_ENTRIES {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if ft.is_dir() {
            dirs.push(TreeEntry {
                name: name.clone(),
                path: child_rel,
                kind: "dir".into(),
                size_bytes: None,
            });
        } else if ft.is_file() {
            if is_binary_path(&entry.path()) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            files.push(TreeEntry {
                name: name.clone(),
                path: child_rel,
                kind: "file".into(),
                size_bytes: Some(size),
            });
        }
    }
    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut entries = dirs;
    entries.extend(files);
    Ok(TreeResult {
        path: rel.to_string(),
        entries,
        truncated,
    })
}

/// Read one text file under `root` (binary extensions refused, size
/// and line caps applied — the content is truncated, never an error).
pub fn read_file_content(root: &Path, rel: &str) -> Result<FileContent, String> {
    if is_binary_path(Path::new(rel)) {
        return Err(format!(
            "`{rel}` has a binary extension and is not readable"
        ));
    }
    let target = resolve_confined(root, rel)?;
    let meta = std::fs::metadata(&target).map_err(|e| format!("cannot stat: {e}"))?;
    if meta.is_dir() {
        return Err(format!("`{rel}` is a directory"));
    }
    let size = meta.len();
    if size > MAX_FILE_BYTES as u64 {
        return Err(format!(
            "`{rel}` is {size} bytes, over the {MAX_FILE_BYTES}-byte cap"
        ));
    }
    let content =
        std::fs::read_to_string(&target).map_err(|e| format!("cannot read `{rel}`: {e}"))?;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len() as u64;
    let truncated = lines.len() > MAX_FILE_LINES;
    let content = if truncated {
        lines[..MAX_FILE_LINES].join("\n")
    } else {
        content
    };
    Ok(FileContent {
        path: rel.to_string(),
        content,
        truncated,
        total_lines: Some(total_lines),
        size_bytes: size,
    })
}

/// `git status --porcelain=v1` parsed into `{path, status}` entries.
/// Rename entries report the new path (the ` -> ` tail).
pub async fn git_status(repo_dir: &Path) -> Result<Vec<GitStatusEntry>, String> {
    let out = git_capture(
        repo_dir,
        &["status", "--porcelain=v1", "--untracked-files=normal"],
        GIT_CAP,
    )
    .await?;
    let mut entries = Vec::new();
    for line in out.lines() {
        if line.len() < 4 {
            continue;
        }
        let status = &line[..2];
        let path = line[3..].trim();
        let path = if let Some(arrow) = path.find(" -> ") {
            &path[arrow + 4..]
        } else {
            path
        };
        entries.push(GitStatusEntry {
            path: path.to_string(),
            status: status.to_string(),
        });
    }
    Ok(entries)
}

/// Lightweight per-file diff stats (no hunks): `git diff --numstat`
/// against `base` plus the status map for the status label, plus
/// untracked files counted as additions.
pub async fn git_numstat(repo_dir: &Path, base: &str) -> Result<NumstatResult, String> {
    let numstat_out = git_capture(
        repo_dir,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--numstat",
            base,
            "--",
        ],
        super::diff::MAX_DIFF_BYTES,
    )
    .await?;
    let status_entries = git_status(repo_dir).await.unwrap_or_default();
    let status_map: std::collections::HashMap<String, String> = status_entries
        .into_iter()
        .map(|e| (e.path, e.status))
        .collect();
    let mut files = Vec::new();
    let mut total_added = 0u64;
    let mut total_deleted = 0u64;
    let mut truncated = false;
    for line in numstat_out.lines() {
        if files.len() >= super::diff::MAX_DIFF_FILES {
            truncated = true;
            break;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if a == "-" || d == "-" {
            continue; // binary
        }
        let added = a.parse::<u64>().unwrap_or(0);
        let deleted = d.parse::<u64>().unwrap_or(0);
        let status = match status_map.get(path) {
            Some(s) if s.starts_with('A') || s == "??" => "added",
            Some(s) if s.starts_with('D') => "deleted",
            Some(s) if s.starts_with('R') => "renamed",
            _ => "modified",
        };
        files.push(NumstatEntry {
            path: path.to_string(),
            added,
            deleted,
            status: status.to_string(),
        });
        total_added += added;
        total_deleted += deleted;
    }
    // Include untracked files (not in `git diff --numstat`).
    for (path, status) in &status_map {
        if status == "??" && !files.iter().any(|f| f.path == *path) {
            if files.len() >= super::diff::MAX_DIFF_FILES {
                truncated = true;
                break;
            }
            let added = std::fs::read_to_string(repo_dir.join(path))
                .map(|c| c.lines().count() as u64)
                .unwrap_or(0);
            files.push(NumstatEntry {
                path: path.clone(),
                added,
                deleted: 0,
                status: "added".to_string(),
            });
            total_added += added;
        }
    }
    let file_count = files.len();
    Ok(NumstatResult {
        files,
        stats: super::diff::DiffStats {
            files: file_count,
            added: total_added,
            deleted: total_deleted,
        },
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_relative_path_refuses_bad_input() {
        assert!(validate_relative_path("").is_ok());
        assert!(validate_relative_path("src/main.rs").is_ok());
        assert!(validate_relative_path("../etc/passwd").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("~/.ssh/id").is_err());
        assert!(validate_relative_path("$HOME/x").is_err());
        assert!(validate_relative_path("a\0b").is_err());
    }

    #[test]
    fn resolve_confined_refuses_escape() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("sub/file.txt"), "hello").unwrap();
        let root = tmp.canonicalize().unwrap();
        assert!(resolve_confined(&root, "sub/file.txt").is_ok());
        assert!(resolve_confined(&root, "sub").is_ok());
        assert!(resolve_confined(&root, "").is_ok());
        assert!(resolve_confined(&root, "../etc").is_err());
        assert!(resolve_confined(&root, "/etc").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_directory_sorts_dirs_first() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("aaa_dir")).unwrap();
        std::fs::create_dir_all(tmp.join("zzz_dir")).unwrap();
        std::fs::write(tmp.join("bbb.txt"), "x").unwrap();
        std::fs::write(tmp.join("aaa.txt"), "x").unwrap();
        let root = tmp.canonicalize().unwrap();
        let result = list_directory(&root, "").unwrap();
        assert_eq!(result.entries.len(), 4);
        assert_eq!(result.entries[0].kind, "dir");
        assert_eq!(result.entries[0].name, "aaa_dir");
        assert_eq!(result.entries[1].kind, "dir");
        assert_eq!(result.entries[1].name, "zzz_dir");
        assert_eq!(result.entries[2].kind, "file");
        assert_eq!(result.entries[2].name, "aaa.txt");
        assert_eq!(result.entries[3].kind, "file");
        assert_eq!(result.entries[3].name, "bbb.txt");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_directory_skips_git_and_binary() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join(".git")).unwrap();
        std::fs::write(tmp.join("image.png"), "x").unwrap();
        std::fs::write(tmp.join("code.rs"), "x").unwrap();
        let root = tmp.canonicalize().unwrap();
        let result = list_directory(&root, "").unwrap();
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].name, "code.rs");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_file_content_refuses_binary() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("image.png"), "x").unwrap();
        let root = tmp.canonicalize().unwrap();
        assert!(read_file_content(&root, "image.png").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_file_content_reads_text() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("hello.txt"), "line1\nline2\nline3").unwrap();
        let root = tmp.canonicalize().unwrap();
        let result = read_file_content(&root, "hello.txt").unwrap();
        assert_eq!(result.content, "line1\nline2\nline3");
        assert_eq!(result.total_lines, Some(3));
        assert!(!result.truncated);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

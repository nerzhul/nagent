# Plan — Sandbox Worktree Explorer (VS Code-like file tree + diff badges + file viewer)

> Status: proposed 2026-12-22 against HEAD `ccecdc2`. Plan ID **1797927782729**.
> Self-contained: execute top-to-bottom. Every path, line number, code snippet is exact.
>
> Goal: VS Code-like file explorer for sandbox clones + chat worktrees — lazy tree,
> per-file `+X -Y` diff badges, git status indicators, file viewer with syntax
> highlighting + diff gutter. Two surfaces: Sandboxes tab (modal drawer) + chat
> view (persistent side panel).

## 0. Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/sandboxes/mod.rs` | 437 | Module decls at lines 21-31. `SandboxesState`, `resolve_sandbox()`, `SandboxError` |
| `crates/nagent-server/src/sandboxes/routes.rs` | 1393 | Router at `build_sandboxes_router()` line 1323. `RepoPath` (604), `DiffQuery` (650), `ChatWorktreePath` (1022). `parse_uuid` (179), `map_err` (119), `diff_outcome_response` (657), `sandboxes_state()` (47), `auth_store()` (56). `repo_diff_handler` (680), `chat_worktree_diff_handler` (1031) |
| `crates/nagent-server/src/sandboxes/diff.rs` | 452 | `DiffResult`, `DiffFile`, `DiffStats`, `DiffLine`, `DiffHunk`. `git_diff_json()` (310), `diff_for_repo()` (370), `diff_for_dir()` (395), `parse_unified_diff()` (175), `numstat_map()` (145), `resolve_base()` (105), `validate_base()` (88), `resolve_repo_dir()` (355). Caps: `MAX_DIFF_FILES=200`, `MAX_DIFF_BYTES=256*1024` |
| `crates/nagent-server/src/sandboxes/clone.rs` | 1018 | `list_repos()` (681), `resolve_repo_for_delete()` (714), `resolve_dest()` (203), `git_read()` (631), `GIT_DIR_NAME="git"` (36) |
| `crates/nagent-server/src/sandboxes/chat_worktree.rs` | 699 | `ChatWorktreeBinding{dest,name,base}` (28), `ResolvedWorktree{root,git_canon,binding,wt,repo_dir,write}` (411), `resolve_worktree()` (425) |
| `crates/nagent-agents/src/agents/local_fs/sandbox.rs` | 817 | `FsSandbox.resolve_target()` (325), `is_binary_path()` (54), `BINARY_EXTENSIONS` (44), `validate_relative_path()` (355) |
| `crates/nagent-server/src/static/sandboxes-view.js` | 1719 | `makeDrawer()` (866), `openDiffDrawer()` (931), `renderDiffBody()` (622), `buildDiffCounts()` (604), `apiFetch()` (36) |
| `crates/nagent-server/src/static/style.css` | 10961 | CSS vars lines 1-70: `--bg`, `--bg-elev`, `--bg-elev-2`, `--fg`, `--fg-mute`, `--accent`, `--ok` (#94b979), `--error` (#e27373), `--warn`, `--border`, `--code-bg`, `--font-mono`. Drawer CSS 9956-10096. `.diff-add`/`.diff-del` at 9391-9400 |
| `crates/nagent-server/src/static/index.html` | 2757 | `#app-shell` (54) → `#app-sidebar` + `#app-main`. `#view-discussion` (361) → `.chat-main` (404, flex column) → `.chat-header` (405) + `#chat-messages` (694) + `#chat-form` (820). `chat-worktree-btn` (533). Drawers: `#chat-docs` (363), `#chat-sheet` (569), `#chat-env` (713) |
| `crates/nagent-server/src/static/vendor-lazy.js` | — | Lazy-loads highlight.js: `"highlight"` → `/static/vendor/highlight/` (lines 62-65) |

**Greenfield**: no tree/file/status/numstat HTTP endpoints, no explorer UI, no chat side panel, no `sandboxes/tree.rs`.

---

## 1. Phase 1 — Backend: create `crates/nagent-server/src/sandboxes/tree.rs`

```rust
//! Read-only directory tree + file content + git status for the
//! sandbox worktree explorer (plan 1797927782729).
//!
//! Same confinement as `local_*` tools: lexical validation (no `..`,
//! absolute, control chars, `~`/`$`), symlink refusal, canonical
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

#[derive(Debug, Clone, Serialize)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub kind: String, // "dir" | "file"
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
    pub status: String, // 2-char XY porcelain code
}

#[derive(Debug, Clone, Serialize)]
pub struct NumstatEntry {
    pub path: String,
    pub added: u64,
    pub deleted: u64,
    pub status: String, // "modified"|"added"|"deleted"|"renamed"
}

#[derive(Debug, Clone, Serialize)]
pub struct NumstatResult {
    pub files: Vec<NumstatEntry>,
    pub stats: super::diff::DiffStats,
    pub truncated: bool,
}

async fn git_capture(dir: &Path, args: &[&str], cap: usize) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(args)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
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
            if n == 0 { break; }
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
    }).await.map_err(|_| "git timed out".to_string())?
     .map_err(|e| format!("git failed: {e}"))?;
    if !out.1.success() { return Err("git exited non-zero".to_string()); }
    String::from_utf8(out.0).map_err(|e| format!("git output not utf-8: {e}"))
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty() { return Ok(()); }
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
            _ => return Err("path must not contain `..` or `.` components".into()),
        }
    }
    Ok(())
}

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

pub fn resolve_confined(root: &Path, rel: &str) -> Result<PathBuf, String> {
    validate_relative_path(rel)?;
    let joined = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
    refuse_symlink_components(root, &joined)?;
    let canonical = joined.canonicalize()
        .map_err(|e| format!("cannot resolve `{rel}`: {e}"))?;
    if !canonical.starts_with(root) {
        return Err(format!("`{rel}` resolves outside the root"));
    }
    Ok(canonical)
}

pub fn list_directory(root: &Path, rel: &str) -> Result<TreeResult, String> {
    let dir = resolve_confined(root, rel)?;
    let meta = std::fs::metadata(&dir).map_err(|e| format!("cannot stat: {e}"))?;
    if !meta.is_dir() { return Err(format!("`{rel}` is not a directory")); }
    let rd = std::fs::read_dir(&dir).map_err(|e| format!("cannot read dir: {e}"))?;
    let mut dirs: Vec<TreeEntry> = Vec::new();
    let mut files: Vec<TreeEntry> = Vec::new();
    let mut truncated = false;
    for entry in rd.flatten() {
        if dirs.len() + files.len() >= MAX_TREE_ENTRIES { truncated = true; break; }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" { continue; }
        let ft = match entry.file_type() { Ok(ft) => ft, Err(_) => continue };
        if ft.is_symlink() { continue; }
        let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if ft.is_dir() {
            dirs.push(TreeEntry { name: name.clone(), path: child_rel, kind: "dir".into(), size_bytes: None });
        } else if ft.is_file() {
            if nagent_agents::agents::local_fs::sandbox::is_binary_path(&entry.path()) { continue; }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            files.push(TreeEntry { name: name.clone(), path: child_rel, kind: "file".into(), size_bytes: Some(size) });
        }
    }
    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut entries = dirs;
    entries.extend(files);
    Ok(TreeResult { path: rel.to_string(), entries, truncated })
}

pub fn read_file_content(root: &Path, rel: &str) -> Result<FileContent, String> {
    if nagent_agents::agents::local_fs::sandbox::is_binary_path(Path::new(rel)) {
        return Err(format!("`{rel}` has a binary extension and is not readable"));
    }
    let target = resolve_confined(root, rel)?;
    let meta = std::fs::metadata(&target).map_err(|e| format!("cannot stat: {e}"))?;
    if meta.is_dir() { return Err(format!("`{rel}` is a directory")); }
    let size = meta.len();
    if size > MAX_FILE_BYTES as u64 {
        return Err(format!("`{rel}` is {size} bytes, over the {MAX_FILE_BYTES}-byte cap"));
    }
    let content = std::fs::read_to_string(&target)
        .map_err(|e| format!("cannot read `{rel}`: {e}"))?;
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len() as u64;
    let truncated = lines.len() > MAX_FILE_LINES;
    let content = if truncated { lines[..MAX_FILE_LINES].join("\n") } else { content };
    Ok(FileContent { path: rel.to_string(), content, truncated, total_lines: Some(total_lines), size_bytes: size })
}

pub async fn git_status(repo_dir: &Path) -> Result<Vec<GitStatusEntry>, String> {
    let out = git_capture(repo_dir, &["status", "--porcelain=v1", "--untracked-files=normal"], GIT_CAP).await?;
    let mut entries = Vec::new();
    for line in out.lines() {
        if line.len() < 4 { continue; }
        let status = &line[..2];
        let path = line[3..].trim();
        let path = if let Some(arrow) = path.find(" -> ") { &path[arrow + 4..] } else { path };
        entries.push(GitStatusEntry { path: path.to_string(), status: status.to_string() });
    }
    Ok(entries)
}

pub async fn git_numstat(repo_dir: &Path, base: &str) -> Result<NumstatResult, String> {
    let numstat_out = git_capture(repo_dir, &["diff", "--no-color", "--no-ext-diff", "--numstat", base, "--"], super::diff::MAX_DIFF_BYTES).await?;
    let status_entries = git_status(repo_dir).await.unwrap_or_default();
    let status_map: std::collections::HashMap<String, String> = status_entries.into_iter().map(|e| (e.path, e.status)).collect();
    let mut files = Vec::new();
    let mut total_added = 0u64;
    let mut total_deleted = 0u64;
    let mut truncated = false;
    for line in numstat_out.lines() {
        if files.len() >= super::diff::MAX_DIFF_FILES { truncated = true; break; }
        let mut parts = line.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue; };
        if a == "-" || d == "-" { continue; } // binary
        let added = a.parse::<u64>().unwrap_or(0);
        let deleted = d.parse::<u64>().unwrap_or(0);
        let status = match status_map.get(path) {
            Some(s) if s.starts_with('A') || s == "??" => "added",
            Some(s) if s.starts_with('D') => "deleted",
            Some(s) if s.starts_with('R') => "renamed",
            _ => "modified",
        };
        files.push(NumstatEntry { path: path.to_string(), added, deleted, status: status.to_string() });
        total_added += added;
        total_deleted += deleted;
    }
    // Include untracked files (not in diff --numstat).
    for (path, status) in &status_map {
        if status == "??" && !files.iter().any(|f| &f.path == path) {
            if files.len() >= super::diff::MAX_DIFF_FILES { truncated = true; break; }
            let added = std::fs::read_to_string(repo_dir.join(path)).map(|c| c.lines().count() as u64).unwrap_or(0);
            files.push(NumstatEntry { path: path.clone(), added, deleted: 0, status: "added".to_string() });
            total_added += added;
        }
    }
    Ok(NumstatResult {
        files,
        stats: super::diff::DiffStats { files: files.len(), added: total_added, deleted: total_deleted },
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
        std::fs::write(tmp.join("image.png"), "x").unwrap();
        let root = tmp.canonicalize().unwrap();
        assert!(read_file_content(&root, "image.png").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn read_file_content_reads_text() {
        let tmp = std::env::temp_dir().join(format!("nagent-tree-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(tmp.join("hello.txt"), "line1\nline2\nline3").unwrap();
        let root = tmp.canonicalize().unwrap();
        let result = read_file_content(&root, "hello.txt").unwrap();
        assert_eq!(result.content, "line1\nline2\nline3");
        assert_eq!(result.total_lines, Some(3));
        assert!(!result.truncated);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
```

### 1.2 Register module in `sandboxes/mod.rs`

At lines 21-31, add `pub mod tree;` between `pub mod rules;` and `pub mod worktree;`:

```rust
pub mod chat_worktree;
pub mod checkpoints;
pub mod ci;
pub mod clone;
pub mod diff;
pub mod project_map;
pub mod pull;
pub mod routes;
pub mod rules;
pub mod tree;
pub mod worktree;
```

---

## 2. Phase 2 — Backend: HTTP routes in `sandboxes/routes.rs`

### 2.1 Add query structs after `DiffQuery` (after line 654)

```rust
#[derive(Debug, Deserialize)]
pub struct TreeQuery {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    pub path: String,
}
```

### 2.2 Add repo handlers after `repo_diff_handler` (after line 713)

```rust
/// `GET /api/sandboxes/{id}/repos/{dest}/tree?path=<rel>` — one directory level.
pub async fn repo_tree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<TreeQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await.map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal("sandbox git/ dir escaped the root".into()));
    }
    let repo_dir = super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let rel = q.path.as_deref().unwrap_or("");
    let result = tokio::task::spawn_blocking(move || super::tree::list_directory(&repo_dir, rel))
        .await.map_err(|e| AuthError::Internal(format!("tree join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/file?path=<rel>` — read one text file.
pub async fn repo_file_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<FileQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await.map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal("sandbox git/ dir escaped the root".into()));
    }
    let repo_dir = super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let rel = q.path.clone();
    let result = tokio::task::spawn_blocking(move || super::tree::read_file_content(&repo_dir, &rel))
        .await.map_err(|e| AuthError::Internal(format!("file join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/status` — git status porcelain.
pub async fn repo_status_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await.map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal("sandbox git/ dir escaped the root".into()));
    }
    let repo_dir = super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let entries = super::tree::git_status(&repo_dir).await.map_err(AuthError::BadRequest)?;
    Ok(Json(serde_json::json!({ "data": entries })).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/numstat?base=<ref>` — lightweight diff stats.
pub async fn repo_numstat_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await.map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal("sandbox git/ dir escaped the root".into()));
    }
    let repo_dir = super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let repos = clone::list_repos(&git_canon).await;
    let info = repos.iter().find(|r| r.dest == path.dest);
    let base = super::diff::resolve_base(&repo_dir, q.base.as_deref(), info.and_then(|r| r.commit.as_deref()))
        .await.map_err(AuthError::BadRequest)?;
    let result = super::tree::git_numstat(&repo_dir, &base).await.map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}
```

### 2.3 Add chat-worktree handlers after `chat_worktree_diff_handler` (after line 1053)

```rust
/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/tree?path=<rel>`
pub async fn chat_worktree_tree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<TreeQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id).map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved = super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
        .await.map_err(|e| chat_worktree_err(&e))?;
    let wt = resolved.wt.clone();
    let rel = q.path.as_deref().unwrap_or("");
    let result = tokio::task::spawn_blocking(move || super::tree::list_directory(&wt, rel))
        .await.map_err(|e| AuthError::Internal(format!("tree join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/file?path=<rel>`
pub async fn chat_worktree_file_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<FileQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id).map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved = super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
        .await.map_err(|e| chat_worktree_err(&e))?;
    let wt = resolved.wt.clone();
    let rel = q.path.clone();
    let result = tokio::task::spawn_blocking(move || super::tree::read_file_content(&wt, &rel))
        .await.map_err(|e| AuthError::Internal(format!("file join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/status`
pub async fn chat_worktree_status_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id).map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved = super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
        .await.map_err(|e| chat_worktree_err(&e))?;
    let entries = super::tree::git_status(&resolved.wt).await.map_err(AuthError::BadRequest)?;
    Ok(Json(serde_json::json!({ "data": entries })).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/numstat?base=<ref>`
pub async fn chat_worktree_numstat_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id).map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved = super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
        .await.map_err(|e| chat_worktree_err(&e))?;
    let base = match q.base.as_deref() {
        Some(b) => { super::diff::validate_base(b).map_err(AuthError::BadRequest)?; b.to_string() }
        None => resolved.binding.base.clone().unwrap_or_else(|| "HEAD".to_string()),
    };
    let result = super::tree::git_numstat(&resolved.wt, &base).await.map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}
```

### 2.4 Register routes in `build_sandboxes_router()` (line 1323)

After the `/api/sandboxes/{id}/repos/{dest}/diff` route (after line 1340), add:

```rust
        .route("/api/sandboxes/{id}/repos/{dest}/tree", get(repo_tree_handler))
        .route("/api/sandboxes/{id}/repos/{dest}/file", get(repo_file_handler))
        .route("/api/sandboxes/{id}/repos/{dest}/status", get(repo_status_handler))
        .route("/api/sandboxes/{id}/repos/{dest}/numstat", get(repo_numstat_handler))
```

After the `/api/sandboxes/{id}/chat-worktrees/{session_id}/diff` route (after line 1372), add:

```rust
        .route("/api/sandboxes/{id}/chat-worktrees/{session_id}/tree", get(chat_worktree_tree_handler))
        .route("/api/sandboxes/{id}/chat-worktrees/{session_id}/file", get(chat_worktree_file_handler))
        .route("/api/sandboxes/{id}/chat-worktrees/{session_id}/status", get(chat_worktree_status_handler))
        .route("/api/sandboxes/{id}/chat-worktrees/{session_id}/numstat", get(chat_worktree_numstat_handler))
```

---

## 3. Phase 3 — Frontend: `static/sandbox-explorer.js`

Create `crates/nagent-server/src/static/sandbox-explorer.js`:

```javascript
// Sandbox worktree explorer — VS Code-like file tree with diff badges
// and file content viewer (plan 1797927782729).
import { loadVendor } from "/static/vendor-lazy.js";

const FILE_ICONS = { rs: "🦀", toml: "⚙️", md: "📝", json: "📋", js: "📜", ts: "📘", py: "🐍", go: "🔵", html: "🌐", css: "🎨", yml: "📐", yaml: "📐", txt: "📄", lock: "🔒" };

function fileIcon(name) {
  const ext = name.split(".").pop()?.toLowerCase();
  return FILE_ICONS[ext] || "📄";
}

export class SandboxExplorer {
  constructor(container, opts) {
    this.container = container;
    this.baseUrl = opts.baseUrl;
    this.onOpenInChat = opts.onOpenInChat || null;
    this.expandedDirs = new Set();
    this.diffMap = new Map();
    this.statusMap = new Map();
    this.selectedFile = null;
    this.currentView = "tree";
    this.lastTreePath = "";
    this.csrfHeaders = window.nagentAuth?.csrfHeaders?.() || {};
  }

  async apiFetch(path) {
    const resp = await fetch(`${this.baseUrl}${path}`, {
      method: "GET", credentials: "same-origin", cache: "no-store",
      headers: { Accept: "application/json", ...this.csrfHeaders },
    });
    const text = await resp.text();
    let parsed = null;
    try { parsed = text ? JSON.parse(text) : null; } catch (_e) { parsed = null; }
    if (!resp.ok) {
      const err = new Error((parsed && (parsed.error || parsed.message)) || `HTTP ${resp.status}`);
      err.status = resp.status;
      throw err;
    }
    return parsed;
  }

  async load() {
    this.container.textContent = "";
    this.container.classList.add("sandbox-explorer");
    await Promise.allSettled([this.loadNumstat(), this.loadStatus()]);
    this.renderTree("");
  }

  async loadNumstat() {
    try {
      const d = await this.apiFetch("/numstat");
      this.diffMap.clear();
      for (const f of d.files || []) {
        this.diffMap.set(f.path, { added: f.added, deleted: f.deleted, status: f.status });
      }
    } catch (_e) {}
  }

  async loadStatus() {
    try {
      const d = await this.apiFetch("/status");
      this.statusMap.clear();
      for (const e of d.data || []) { this.statusMap.set(e.path, e.status); }
    } catch (_e) {}
  }

  async refresh() {
    await Promise.allSettled([this.loadNumstat(), this.loadStatus()]);
    if (this.currentView === "tree") this.renderTree(this.lastTreePath || "");
    else if (this.selectedFile) this.openFile(this.selectedFile);
  }

  async renderTree(relPath) {
    this.currentView = "tree";
    this.lastTreePath = relPath;
    this.container.textContent = "";

    const header = document.createElement("div");
    header.className = "explorer-header";
    const title = document.createElement("span");
    title.className = "explorer-header-title";
    title.textContent = relPath || "/";
    header.appendChild(title);
    const refreshBtn = document.createElement("button");
    refreshBtn.type = "button";
    refreshBtn.className = "ghost explorer-refresh-btn";
    refreshBtn.textContent = "↻";
    refreshBtn.title = "Refresh";
    refreshBtn.addEventListener("click", () => this.refresh());
    header.appendChild(refreshBtn);
    this.container.appendChild(header);

    const stats = document.createElement("div");
    stats.className = "explorer-stats";
    let totalAdded = 0, totalDeleted = 0, fileCount = 0;
    for (const [, v] of this.diffMap) { totalAdded += v.added; totalDeleted += v.deleted; fileCount++; }
    if (fileCount > 0) {
      const countSpan = document.createElement("span");
      countSpan.className = "explorer-stats-count";
      countSpan.textContent = `${fileCount} file${fileCount === 1 ? "" : "s"}`;
      const addSpan = document.createElement("span");
      addSpan.className = "diff-add";
      addSpan.textContent = `+${totalAdded}`;
      const delSpan = document.createElement("span");
      delSpan.className = "diff-del";
      delSpan.textContent = `−${totalDeleted}`;
      stats.append(countSpan, addSpan, delSpan);
    } else {
      stats.textContent = "No changes";
      stats.classList.add("explorer-stats-clean");
    }
    this.container.appendChild(stats);

    const tree = document.createElement("div");
    tree.className = "explorer-tree";
    this.container.appendChild(tree);

    let result;
    try {
      const q = relPath ? `?path=${encodeURIComponent(relPath)}` : "";
      result = await this.apiFetch(`/tree${q}`);
    } catch (err) {
      const p = document.createElement("p");
      p.className = "explorer-error";
      p.textContent = `Could not load: ${err.message}`;
      tree.appendChild(p);
      return;
    }

    if (relPath) {
      const back = document.createElement("div");
      back.className = "explorer-node explorer-back";
      back.innerHTML = `<span class="explorer-icon">↩</span><span class="explorer-name">..</span>`;
      back.addEventListener("click", () => {
        const parent = relPath.split("/").slice(0, -1).join("/");
        this.renderTree(parent);
      });
      tree.appendChild(back);
    }

    for (const entry of result.entries || []) {
      tree.appendChild(this.buildNode(entry, relPath));
    }
    if (result.truncated) {
      const p = document.createElement("p");
      p.className = "explorer-truncated";
      p.textContent = "Listing truncated at cap.";
      tree.appendChild(p);
    }
  }

  buildNode(entry, parentRel) {
    const node = document.createElement("div");
    node.className = "explorer-node";
    node.dataset.path = entry.path;
    node.dataset.kind = entry.kind;

    const twist = document.createElement("span");
    twist.className = "explorer-twist";
    if (entry.kind === "dir") twist.textContent = this.expandedDirs.has(entry.path) ? "▾" : "▸";
    node.appendChild(twist);

    const icon = document.createElement("span");
    icon.className = "explorer-icon";
    icon.textContent = entry.kind === "dir" ? "📁" : fileIcon(entry.name);
    node.appendChild(icon);

    const name = document.createElement("span");
    name.className = "explorer-name";
    name.textContent = entry.name;
    node.appendChild(name);

    const diff = this.diffMap.get(entry.path);
    if (diff) {
      const badges = document.createElement("span");
      badges.className = "explorer-badges";
      if (diff.added > 0) {
        const a = document.createElement("span");
        a.className = "diff-add";
        a.textContent = `+${diff.added}`;
        badges.appendChild(a);
      }
      if (diff.deleted > 0) {
        const d = document.createElement("span");
        d.className = "diff-del";
        d.textContent = `−${diff.deleted}`;
        badges.appendChild(d);
      }
      node.appendChild(badges);
    }

    const gs = this.statusMap.get(entry.path);
    if (gs) {
      const badge = document.createElement("span");
      badge.className = "explorer-git-badge";
      const x = gs[0], y = gs[1];
      if (gs === "??") { badge.textContent = "U"; badge.classList.add("git-untracked"); badge.title = "Untracked"; }
      else if (x !== " " && x !== "?") { badge.textContent = x; badge.classList.add("git-staged"); badge.title = `Staged: ${x}`; }
      else if (y !== " ") { badge.textContent = y; badge.classList.add("git-unstaged"); badge.title = `Unstaged: ${y}`; }
      if (badge.textContent) node.appendChild(badge);
    }

    if (entry.kind === "dir") {
      node.addEventListener("click", () => {
        if (this.expandedDirs.has(entry.path)) { this.expandedDirs.delete(entry.path); this.renderTree(parentRel); }
        else { this.expandedDirs.add(entry.path); this.renderTree(entry.path); }
      });
    } else {
      node.addEventListener("click", () => this.openFile(entry.path));
    }
    return node;
  }

  async openFile(path) {
    this.currentView = "file";
    this.selectedFile = path;
    this.container.textContent = "";

    const header = document.createElement("div");
    header.className = "explorer-header explorer-file-header";
    const backBtn = document.createElement("button");
    backBtn.type = "button";
    backBtn.className = "ghost explorer-back-btn";
    backBtn.textContent = "←";
    backBtn.title = "Back to tree";
    backBtn.addEventListener("click", () => this.renderTree(this.lastTreePath || ""));
    header.appendChild(backBtn);
    const title = document.createElement("span");
    title.className = "explorer-header-title";
    title.textContent = path;
    title.title = path;
    header.appendChild(title);
    const diff = this.diffMap.get(path);
    if (diff) {
      const badges = document.createElement("span");
      badges.className = "explorer-badges";
      if (diff.added > 0) { const a = document.createElement("span"); a.className = "diff-add"; a.textContent = `+${diff.added}`; badges.appendChild(a); }
      if (diff.deleted > 0) { const d = document.createElement("span"); d.className = "diff-del"; d.textContent = `−${diff.deleted}`; badges.appendChild(d); }
      header.appendChild(badges);
    }
    this.container.appendChild(header);

    const body = document.createElement("div");
    body.className = "explorer-file-body";
    const loading = document.createElement("p");
    loading.className = "explorer-loading";
    loading.textContent = "Loading…";
    body.appendChild(loading);
    this.container.appendChild(body);

    let fileData, diffData = null;
    try {
      fileData = await this.apiFetch(`/file?path=${encodeURIComponent(path)}`);
      if (diff) {
        try {
          const d = await this.apiFetch(`/diff?format=json`);
          diffData = (d.files || []).find((f) => f.path === path);
        } catch (_e) {}
      }
    } catch (err) {
      body.textContent = "";
      const p = document.createElement("p");
      p.className = "explorer-error";
      p.textContent = `Could not load: ${err.message}`;
      body.appendChild(p);
      return;
    }

    body.textContent = "";
    this.renderFileContent(body, fileData, diffData, path);
  }

  renderFileContent(body, fileData, diffData, path) {
    const lineDiff = new Map();
    if (diffData) {
      for (const hunk of diffData.hunks || []) {
        const m = hunk.header.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
        if (!m) continue;
        let newLine = parseInt(m[2], 10);
        for (const line of hunk.lines || []) {
          if (line.prefix === "+") { lineDiff.set(newLine, "+"); newLine++; }
          else if (line.prefix === "-") { /* deleted: not in new file */ }
          else { newLine++; }
        }
      }
    }

    const lines = fileData.content.split("\n");
    const pre = document.createElement("pre");
    pre.className = "explorer-file-content";

    const ext = path.split(".").pop()?.toLowerCase() || "";
    const langMap = { rs: "rust", js: "javascript", ts: "typescript", py: "python", go: "go", json: "json", toml: "toml", md: "markdown", html: "xml", css: "css", yml: "yaml", yaml: "yaml", sh: "bash" };
    const lang = langMap[ext];

    lines.forEach((text, i) => {
      const lineNum = i + 1;
      const div = document.createElement("div");
      div.className = "explorer-file-line";
      const prefix = lineDiff.get(lineNum);
      if (prefix === "+") div.classList.add("diff-add");
      else if (prefix === "-") div.classList.add("diff-del");

      const gutter = document.createElement("span");
      gutter.className = "explorer-line-gutter";
      if (prefix === "+") gutter.textContent = "+";
      else if (prefix === "-") gutter.textContent = "−";
      div.appendChild(gutter);

      const num = document.createElement("span");
      num.className = "explorer-line-num";
      num.textContent = String(lineNum);
      div.appendChild(num);

      const content = document.createElement("span");
      content.className = "explorer-line-content";
      content.textContent = text;
      div.appendChild(content);
      pre.appendChild(div);
    });
    body.appendChild(pre);

    if (fileData.truncated) {
      const p = document.createElement("p");
      p.className = "explorer-truncated";
      p.textContent = `Truncated at ${fileData.total_lines || "?"} lines.`;
      body.appendChild(p);
    }

    const actions = document.createElement("div");
    actions.className = "explorer-file-actions";
    if (this.onOpenInChat) {
      const chatBtn = document.createElement("button");
      chatBtn.type = "button";
      chatBtn.className = "ghost";
      chatBtn.textContent = "Open in chat";
      chatBtn.addEventListener("click", () => this.onOpenInChat(path));
      actions.appendChild(chatBtn);
    }
    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "ghost";
    copyBtn.textContent = "Copy path";
    copyBtn.addEventListener("click", () => {
      navigator.clipboard.writeText(path).then(() => {
        copyBtn.textContent = "Copied!";
        setTimeout(() => { copyBtn.textContent = "Copy path"; }, 1500);
      });
    });
    actions.appendChild(copyBtn);
    body.appendChild(actions);

    if (lang) {
      loadVendor("highlight").then(() => {
        if (window.hljs) {
          pre.querySelectorAll(".explorer-line-content").forEach((el) => { window.hljs.highlightElement(el); });
        }
      }).catch(() => {});
    }
  }
}
```

**IMPORTANT**: Verify `vendor-lazy.js` exports `loadVendor(name)`. If it uses a different name (e.g. `ensureVendor`), adjust the import accordingly. The requirement: a way to lazy-load the `"highlight"` bundle.

---

## 4. Phase 4 — CSS: append to `style.css` (after line 10961)

```css
/* ─── Sandbox explorer (plan 1797927782729) ─────────────────── */
.sandbox-explorer { display: flex; flex-direction: column; height: 100%; min-height: 0; font-family: var(--font-mono); font-size: 0.8rem; background: var(--bg-elev); color: var(--fg); }
.explorer-header { flex: none; display: flex; align-items: center; gap: 0.5rem; padding: 0.5rem 0.75rem; border-bottom: 1px solid var(--border); background: var(--bg-elev-2); }
.explorer-header-title { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; font-size: 0.8rem; }
.explorer-refresh-btn, .explorer-back-btn { flex: none; padding: 0.1rem 0.4rem; font-size: 0.85rem; line-height: 1; }
.explorer-stats { flex: none; display: flex; align-items: center; gap: 0.5rem; padding: 0.3rem 0.75rem; font-size: 0.72rem; color: var(--fg-mute); border-bottom: 1px solid var(--border); }
.explorer-stats-clean { color: var(--fg-mute); font-style: italic; }
.explorer-stats-count { flex: 1; }
.explorer-tree { flex: 1; overflow-y: auto; padding: 0.25rem 0; min-height: 0; }
.explorer-node { display: flex; align-items: center; gap: 0.3rem; padding: 0.15rem 0.5rem; cursor: pointer; user-select: none; white-space: nowrap; border-radius: 0.2rem; margin: 0 0.25rem; }
.explorer-node:hover { background: var(--bg-elev-2); }
.explorer-node.explorer-back { color: var(--fg-mute); font-style: italic; }
.explorer-twist { width: 1rem; flex: none; text-align: center; color: var(--fg-mute); font-size: 0.7rem; }
.explorer-icon { flex: none; width: 1.2rem; text-align: center; font-size: 0.85rem; }
.explorer-name { flex: 1; overflow: hidden; text-overflow: ellipsis; }
.explorer-badges { flex: none; display: flex; gap: 0.3rem; font-size: 0.68rem; margin-left: auto; }
.explorer-git-badge { flex: none; font-size: 0.6rem; font-weight: 700; padding: 0 0.25rem; border-radius: 0.2rem; line-height: 1.4; margin-left: 0.2rem; }
.explorer-git-badge.git-staged { background: var(--ok); color: var(--fg-on-accent); }
.explorer-git-badge.git-unstaged { background: var(--warn); color: var(--fg-on-accent); }
.explorer-git-badge.git-untracked { background: var(--fg-mute); color: var(--bg); }
.explorer-error, .explorer-truncated, .explorer-loading { padding: 0.5rem 0.75rem; color: var(--fg-mute); font-size: 0.78rem; }
.explorer-error { color: var(--error); }
.explorer-file-header { gap: 0.4rem; }
.explorer-file-body { flex: 1; overflow: auto; min-height: 0; display: flex; flex-direction: column; }
.explorer-file-content { margin: 0; padding: 0.5rem 0; font-family: var(--font-mono); font-size: 0.75rem; line-height: 1.45; background: var(--code-bg); flex: 1; }
.explorer-file-line { display: flex; white-space: pre; min-height: 1.45em; }
.explorer-file-line.diff-add { background: color-mix(in srgb, var(--ok) 12%, transparent); }
.explorer-file-line.diff-del { background: color-mix(in srgb, var(--error) 12%, transparent); }
.explorer-line-gutter { flex: none; width: 1.2rem; text-align: center; user-select: none; color: var(--fg-mute); font-weight: 700; }
.explorer-file-line.diff-add .explorer-line-gutter { color: var(--ok); }
.explorer-file-line.diff-del .explorer-line-gutter { color: var(--error); }
.explorer-line-num { flex: none; width: 3rem; text-align: right; padding-right: 0.75rem; user-select: none; color: var(--fg-mute); font-size: 0.68rem; line-height: 1.45; }
.explorer-line-content { flex: 1; padding-right: 0.5rem; }
.explorer-file-actions { flex: none; display: flex; gap: 0.5rem; padding: 0.5rem 0.75rem; border-top: 1px solid var(--border); background: var(--bg-elev-2); }

/* ─── Chat side panel ─────────────────────────────────────── */
.chat-body { flex: 1; display: flex; flex-direction: row; min-height: 0; min-width: 0; }
.chat-center { flex: 1; display: flex; flex-direction: column; min-width: 0; min-height: 0; }
#chat-explorer { flex: none; width: 0; overflow: hidden; border-left: 1px solid var(--border); background: var(--bg-elev); transition: width 200ms var(--ease-spring-out); display: flex; flex-direction: column; min-height: 0; }
#chat-explorer[data-open="true"] { width: 340px; }
@media (max-width: 640px) {
  #chat-explorer { position: fixed; top: 0; right: 0; bottom: 0; z-index: 999; width: 100vw; border-left: 0; transform: translateX(100%); transition: transform 200ms var(--ease-spring-out); }
  #chat-explorer[data-open="true"] { width: 100vw; transform: none; }
}
.sandbox-explorer-drawer-body { padding: 0; overflow: hidden; display: flex; flex-direction: column; height: 100%; }
```

---

## 5. Phase 5 — Sandboxes tab integration (`sandboxes-view.js`)

### 5.1 Add import at top (after line 5)

```javascript
import { SandboxExplorer } from "/static/sandbox-explorer.js";
```

### 5.2 Add "Explore" button in `renderRepos` (before the Diff button, ~line 570)

Find:
```javascript
    const diffBtn = document.createElement("button");
    diffBtn.type = "button";
    diffBtn.className = "ghost";
    diffBtn.textContent = "Diff";
```

Insert **before** it:
```javascript
    const exploreBtn = document.createElement("button");
    exploreBtn.type = "button";
    exploreBtn.className = "ghost";
    exploreBtn.textContent = "Explore";
    exploreBtn.title = "Browse files with diff badges";
    exploreBtn.addEventListener("click", () => openExplorerDrawer(sb, r));
    actionsTd.appendChild(exploreBtn);
```

### 5.3 Add `openExplorerDrawer` after `openDiffDrawer` (after line 955)

```javascript
function openExplorerDrawer(sb, repo) {
  const { body } = makeDrawer(
    `Explore: ${repo.dest}`,
    `${repo.branch || "HEAD"} @ ${repo.commit || "—"}`,
    { wide: true, bodyClass: "sandbox-explorer-drawer-body" },
  );
  body.style.padding = "0";
  body.style.overflow = "hidden";
  const explorer = new SandboxExplorer(body, {
    baseUrl: `${reposPath(sb.id)}/${encodeURIComponent(repo.dest)}`,
    onOpenInChat: (path) => {
      const input = document.getElementById("chat-input");
      if (input) {
        input.value = `@file:${path} ` + input.value;
        input.focus();
      }
      closeActiveDrawer();
      document.getElementById("mode-discussion-btn")?.click();
    },
  });
  explorer.load();
}
```

---

## 6. Phase 6 — Chat side panel

### 6.1 Restructure `index.html` — wrap `#chat-messages` + `#chat-form`

Current (simplified):
```html
    <div class="chat-main">
    <header class="chat-header">…</header>
    <div id="chat-messages" class="chat-messages" aria-live="polite">…</div>
    …drawers (#chat-env, #chat-sheet…)…
    <form id="chat-form">…</form>
    </div>
```

New:
```html
    <div class="chat-main">
    <header class="chat-header">…</header>
    <div class="chat-body">
      <div class="chat-center">
        <div id="chat-messages" class="chat-messages" aria-live="polite">…</div>
        <form id="chat-form">…</form>
      </div>
      <div id="chat-explorer" data-open="false"></div>
    </div>
    …drawers stay as siblings of .chat-main (position:fixed, unaffected)…
    </div>
```

**Critical**: drawers (`#chat-env`, `#chat-sheet`, `#chat-docs`) must remain **outside** `.chat-body` — they are `position:fixed` overlays.

### 6.2 Add toggle button in chat header (after `chat-worktree-btn`, line 533)

```html
      <button id="chat-explorer-btn" type="button" class="chat-icon-btn" hidden
              aria-label="File explorer" title="Browse worktree files"
              aria-expanded="false" aria-controls="chat-explorer">
        <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor"
             stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
          <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>
        </svg>
        <span id="chat-explorer-btn-badge" class="chat-todo-btn-badge" hidden></span>
      </button>
```

### 6.3 Create `static/chat-explorer-panel.js`

```javascript
// Chat side panel — sandbox worktree explorer (plan 1797927782729).
import { SandboxExplorer } from "/static/sandbox-explorer.js";
import { getServerSessionId } from "/static/chat/server-sync.js";

const $ = (id) => document.getElementById(id);
let explorer = null;
let currentSandboxId = null;

async function apiFetch(path) {
  const resp = await fetch(path, {
    method: "GET", credentials: "same-origin", cache: "no-store",
    headers: { Accept: "application/json", ...window.nagentAuth?.csrfHeaders?.() },
  });
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return resp.json();
}

async function resolveExplorerTarget() {
  const sessionId = getServerSessionId();
  if (!sessionId) return null;
  let session;
  try { session = await apiFetch(`/v1/chat/session/${encodeURIComponent(sessionId)}`); }
  catch (_e) { return null; }
  const sandboxId = session?.sandbox_id;
  if (!sandboxId) return null;

  try {
    const wts = await apiFetch(`/api/sandboxes/${encodeURIComponent(sandboxId)}/chat-worktrees`);
    const wt = (wts.data || []).find((w) => w.session_id === sessionId);
    if (wt) return {
      sandboxId,
      baseUrl: `/api/sandboxes/${encodeURIComponent(sandboxId)}/chat-worktrees/${encodeURIComponent(sessionId)}`,
    };
  } catch (_e) {}

  try {
    const repos = await apiFetch(`/api/sandboxes/${encodeURIComponent(sandboxId)}/repos`);
    const repo = (repos.data || [])[0];
    if (repo) return {
      sandboxId,
      baseUrl: `/api/sandboxes/${encodeURIComponent(sandboxId)}/repos/${encodeURIComponent(repo.dest)}`,
    };
  } catch (_e) {}
  return null;
}

async function toggleExplorer() {
  const panel = $("chat-explorer");
  const btn = $("chat-explorer-btn");
  if (!panel || !btn) return;
  const isOpen = panel.dataset.open === "true";
  if (isOpen) {
    panel.dataset.open = "false";
    btn.setAttribute("aria-expanded", "false");
    return;
  }
  const target = await resolveExplorerTarget();
  if (!target) {
    panel.textContent = "";
    const p = document.createElement("p");
    p.className = "explorer-error";
    p.style.padding = "1rem";
    p.textContent = "No sandbox or repo attached to this session.";
    panel.appendChild(p);
    panel.dataset.open = "true";
    btn.setAttribute("aria-expanded", "true");
    return;
  }
  if (!explorer || currentSandboxId !== target.sandboxId || explorer.baseUrl !== target.baseUrl) {
    currentSandboxId = target.sandboxId;
    panel.textContent = "";
    explorer = new SandboxExplorer(panel, {
      baseUrl: target.baseUrl,
      onOpenInChat: (path) => {
        const input = $("chat-input");
        if (input) { input.value = `@file:${path} ` + input.value; input.focus(); }
      },
    });
    explorer.load();
  } else {
    explorer.refresh();
  }
  panel.dataset.open = "true";
  btn.setAttribute("aria-expanded", "true");
  const badge = $("chat-explorer-btn-badge");
  if (badge && explorer) {
    const count = explorer.diffMap.size;
    if (count > 0) { badge.textContent = String(count); badge.hidden = false; }
    else { badge.hidden = true; }
  }
}

export function initChatExplorer() {
  const btn = $("chat-explorer-btn");
  if (!btn) return;
  btn.addEventListener("click", toggleExplorer);
  import("/static/chat/features.js").then(({ feature }) => {
    if (feature("sandboxes")) btn.hidden = false;
  }).catch(() => {});
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatExplorer);
} else {
  initChatExplorer();
}
```

### 6.4 Register script in `index.html` (after `sandboxes-view.js` script, ~line 2611)

```html
  <script type="module" src="/static/chat-explorer-panel.js"></script>
```

---

## 7. Phase 7 — Tests + build

```bash
cargo fmt
cargo build --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: zero warnings"
cargo clippy --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: clippy clean"
cargo test -p nagent-server --lib sandboxes::tree 2>&1
cargo audit
```

E2E test scenarios to add in `crates/nagent-server/tests/sandbox_explorer_e2e.rs`:
1. tree returns sorted entries (dirs first, then files alphabetical)
2. tree refuses `..` → 400
3. tree refuses absolute paths → 400
4. tree refuses symlinked dirs → 400
5. file returns text content
6. file refuses binary extensions → 400
7. file refuses directories → 400
8. status returns porcelain entries
9. numstat returns added/deleted counts
10. cross-user access → 404
11. chat-worktree tree/file/status/numstat work
12. chat-worktree refuses foreign session → 404

---

## 8. Phase 8 — Documentation sync (AGENTS.md §5)

### 8.1 `docs/integrations/sandboxes.md` — add new section after "## Reviewing diffs"

```markdown
## Worktree explorer (plan 1797927782729)

Each cloned repo and chat-session worktree exposes a VS Code-like file
explorer: lazy-loaded tree, per-file diff badges (`+X -Y`), git status
indicators, file content viewer with syntax highlighting + diff gutter.

Routes (all read-only, auth + ownership-checked; cross-user → 404):

- `GET /api/sandboxes/:id/repos/:dest/tree?path=<rel>` — one directory
  level. `{path, entries: [{name, path, kind, size_bytes?}], truncated}`.
  Dirs first, then files, each alphabetical. `.git` + binary skipped.
  Cap: 1000 entries/level.
- `GET /api/sandboxes/:id/repos/:dest/file?path=<rel>` — one text file.
  `{path, content, truncated, total_lines, size_bytes}`. Binary refused.
  Cap: 256 KiB / 10 000 lines.
- `GET /api/sandboxes/:id/repos/:dest/status` — `git status --porcelain=v1`
  parsed. `{data: [{path, status}]}` (2-char XY code).
- `GET /api/sandboxes/:id/repos/:dest/numstat?base=<ref>` — lightweight
  diff stats without hunks. `{files: [{path, added, deleted, status}],
  stats, truncated}`.

Same four endpoints for chat worktrees under
`/api/sandboxes/:id/chat-worktrees/:session_id/{tree,file,status,numstat}`.

Confinement: same as `local_*` tools — lexical validation, symlink
refusal, canonical confinement. Git: read-only verbs only, scrubbed env,
no credential (AGENTS.md §6).

Frontend: `static/sandbox-explorer.js` (reusable), integrated in
Sandboxes tab (modal drawer) + chat view (side panel `#chat-explorer`).
```

### 8.2 `docs/architecture.md` — update `mount_sandboxes` bullet

After "`GET /api/sandboxes/:id/repos/:dest/diff?base=&format=json|patch`"
add: "`GET …/repos/:dest/{tree,file,status,numstat}` and
`GET …/chat-worktrees/:sid/{tree,file,status,numstat}` (worktree
explorer, plan 1797927782729)"

---

## 9. Verification checklist

- [ ] `cargo fmt` — no diff
- [ ] `cargo build --all-targets` — zero warnings
- [ ] `cargo clippy` — zero lints
- [ ] `cargo test -p nagent-server --lib sandboxes::tree` — all pass
- [ ] `cargo audit` — clean
- [ ] Sandboxes tab: "Explore" button on each repo → drawer opens with tree
- [ ] Tree: dirs expand/collapse, files clickable
- [ ] Diff badges `+X -Y` on changed files
- [ ] Git status badges (M/A/U) on changed files
- [ ] File viewer: content + line numbers + syntax highlighting
- [ ] Diff gutter: green/red markers on changed lines
- [ ] "Copy path" + "Open in chat" buttons work
- [ ] Chat header: explorer toggle visible when sandboxes enabled
- [ ] Chat side panel: opens/closes, loads session worktree or first clone
- [ ] Mobile (<640px): panel becomes full-width overlay
- [ ] Cross-user → 404; `..`/absolute/symlink → 400

---

## 10. Effort

| Phase | Content | Effort |
| --- | --- | --- |
| 1 | `tree.rs` backend + unit tests | M |
| 2 | HTTP routes + handlers | S |
| 3 | `sandbox-explorer.js` | M |
| 4 | CSS | S |
| 5 | Sandboxes tab integration | S |
| 6 | Chat side panel | M |
| 7 | Tests + build | S-M |
| 8 | Doc sync | S |
| **Total** | | **M** |

Phases 1+2 (backend) land independently. Phases 3-6 (frontend) depend on 1+2.

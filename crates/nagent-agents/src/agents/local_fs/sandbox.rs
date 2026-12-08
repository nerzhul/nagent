//! Path sandbox for the `local_fs` agents (plan 1795894436141
//! residual §2).
//!
//! The sandbox is the whole security model of the local-fs tools,
//! so it is deliberately paranoid and layered:
//!
//! 1. **Root confinement** — the `root` argument must canonicalise
//!    to exactly one of the operator-configured `allowed_roots`
//!    (canonicalised at agent construction). Anything else is
//!    refused.
//! 2. **Lexical validation** — the `path` argument must be relative
//!    (`..`, absolute paths, and control chars are rejected before
//!    any filesystem access).
//! 3. **Symlink policy** — with `follow_symlinks = false` (default)
//!    every path component is checked with `symlink_metadata` and
//!    any symlink is refused, even when its target would stay
//!    inside the root.
//! 4. **Canonical confinement** — the joined path is canonicalised
//!    (which resolves any remaining symlinks) and must
//!    `starts_with` the canonical root. `Path::starts_with` is
//!    component-wise, so `/srv/root2` does not match `/srv/root`.
//!
//! Even if one layer is bypassed, layer 4 still holds: a path that
//! escapes the root after canonicalisation is refused with
//! [`AgentError::SandboxDenied`]. Error strings carry only the
//! caller-supplied path argument and metadata (sizes) — never file
//! contents (AGENTS.md §6 by extension: nothing read from disk is
//! echoed into an error).

use std::path::{Component, Path, PathBuf};

use crate::LocalFsAgentConfig;
use crate::agents::AgentError;

/// Maximum directory depth walked by `local_list_files`. Bounds
/// the recursion independently of the entry cap.
pub const MAX_LIST_DEPTH: usize = 16;

/// Extensions the tools refuse to return content for (skip list).
/// Lowercase, without the leading dot. Deliberately broad: the
/// point is "never hand binary blobs to the LLM", not perfect MIME
/// detection — unknown extensions are treated as text and read
/// with a lossy UTF-8 conversion under the byte caps.
pub const BINARY_EXTENSIONS: &[&str] = &[
    "exe", "dll", "so", "dylib", "o", "a", "lib", "obj", "class", "jar", "war", "pyc", "pyo",
    "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "bmp", "tif", "tiff", "pdf", "zip", "gz",
    "bz2", "xz", "zst", "tar", "rar", "7z", "lz4", "lzma", "mp3", "mp4", "mkv", "avi", "mov",
    "webm", "wav", "flac", "ogg", "m4a", "sqlite", "sqlite3", "db", "mdb", "DS_Store", "woff",
    "woff2", "ttf", "otf", "eot", "dmg", "iso", "img", "bin", "dat", "pak", "wasm", "node", "elc",
    "beam", "pdb", "nupkg", "snappy", "lz",
];

/// `true` when `path`'s extension is on the binary skip list.
pub fn is_binary_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            BINARY_EXTENSIONS.iter().any(|b| *b == lower)
        })
        .unwrap_or(false)
}

/// The resolved, canonicalised sandbox shared by both local-fs
/// agents.
#[derive(Debug, Clone)]
pub struct FsSandbox {
    /// Canonicalised allowed roots. Empty = feature disabled.
    roots: Vec<PathBuf>,
    follow_symlinks: bool,
}

impl FsSandbox {
    /// Build from the agent config. Roots that fail to canonicalise
    /// (missing on disk) are dropped with a warning — a typo'd root
    /// must not widen the sandbox, and the agent refuses to run when
    /// no root survives.
    pub fn new(cfg: &LocalFsAgentConfig) -> Self {
        let roots = cfg
            .allowed_roots
            .iter()
            .filter_map(|r| match r.canonicalize() {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(
                        root = %r.display(),
                        error = %e,
                        "local-fs: allowed_root does not exist / cannot be canonicalised; dropped"
                    );
                    None
                }
            })
            .collect();
        Self {
            roots,
            follow_symlinks: cfg.follow_symlinks,
        }
    }

    /// `false` when no allowed root survived canonicalisation — the
    /// feature is disabled.
    pub fn is_enabled(&self) -> bool {
        !self.roots.is_empty()
    }

    /// A copy of this sandbox with `extra_root` added to the allowed
    /// roots (plan 1796759253278): the active per-user dev sandbox
    /// root is unioned in for one request/run. The extra root must
    /// already be canonicalised and confined by the caller (the server
    /// re-canonicalises + checks `base_dir` on every resolve).
    pub fn extend(&self, extra_root: PathBuf) -> Self {
        let mut roots = self.roots.clone();
        if !roots.contains(&extra_root) {
            roots.push(extra_root);
        }
        Self {
            roots,
            follow_symlinks: self.follow_symlinks,
        }
    }

    /// A sandbox with a single allowed root — used to confine the
    /// `local_exec` cwd to the active dev sandbox only (plan
    /// 1796759253278: when a sandbox is active, exec no longer sees
    /// the operator `allowed_roots`).
    pub fn from_single_root(root: PathBuf) -> Self {
        Self {
            roots: vec![root],
            follow_symlinks: false,
        }
    }

    /// The canonical allowed roots (for the LLM-facing description).
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolve the `root` argument to one of the canonical allowed
    /// roots. Exact canonical equality — a subdirectory of an
    /// allowed root is NOT accepted as `root` (the `path` argument
    /// is the way to reach inside).
    pub fn resolve_root(&self, root_arg: &str) -> Result<PathBuf, AgentError> {
        let trimmed = root_arg.trim();
        if trimmed.is_empty() {
            return Err(AgentError::InvalidArguments(
                "`root` is required and must be one of the configured allowed_roots".into(),
            ));
        }
        let as_path = Path::new(trimmed);
        // Lexical guard on the root argument itself: `..` components
        // are never meaningful in an allowed-root path.
        if as_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(AgentError::InvalidArguments(
                "`root` must not contain `..` components".into(),
            ));
        }
        // Plan 1796759253278 amendment: no tilde / env-var expansion
        // exists anywhere in the pipeline (Rust paths never expand
        // `~`; exec is shell-less), so a `~` or `$…` in `root` can
        // only be an attempt at one — refuse explicitly instead of
        // letting it canonicalise to a literal directory name.
        if trimmed.starts_with('~') || trimmed.contains('$') {
            return Err(AgentError::InvalidArguments(
                "`root` must not contain `~` or `$` (no tilde/env expansion is performed)".into(),
            ));
        }
        let canonical = as_path.canonicalize().map_err(|_| {
            AgentError::InvalidArguments(format!(
                "unknown root `{trimmed}` — it does not exist or is not one of the configured \
                 allowed_roots"
            ))
        })?;
        if !self.roots.contains(&canonical) {
            return Err(AgentError::SandboxDenied(format!(
                "root `{trimmed}` is not in the operator-configured allowed_roots"
            )));
        }
        Ok(canonical)
    }

    /// Resolve `path_arg` for a WRITE (the target may not exist yet):
    /// same lexical validation as [`Self::resolve_target`], but the
    /// canonicalisation anchors on the deepest EXISTING ancestor
    /// (so new nested paths work), the anchor must stay inside
    /// `root`, and the final component must not be a symlink — a
    /// write never goes through a symlink, even one pointing inside
    /// the root. The returned path is guaranteed to be inside `root`.
    pub fn resolve_new_target(&self, root: &Path, path_arg: &str) -> Result<PathBuf, AgentError> {
        validate_relative_path(path_arg)?;
        let joined = root.join(path_arg);
        if !self.follow_symlinks {
            // Refuses any EXISTING symlinked component (the walk
            // stops at the first vanished component).
            refuse_symlink_components(root, &joined)?;
        }
        // Anchor on the deepest existing ancestor.
        let mut existing = joined.clone();
        let mut suffix: Vec<std::ffi::OsString> = Vec::new();
        loop {
            match existing.canonicalize() {
                Ok(canonical) => {
                    if !canonical.starts_with(root) {
                        tracing::warn!(
                            root = %root.display(),
                            path = path_arg,
                            canonical = %canonical.display(),
                            "local-fs: refusing write whose existing ancestor escapes the allowed root"
                        );
                        return Err(AgentError::SandboxDenied(format!(
                            "`{path_arg}` resolves outside the allowed root"
                        )));
                    }
                    let mut target = canonical;
                    for comp in suffix.iter().rev() {
                        target.push(comp);
                    }
                    // The final component, when it already exists,
                    // must not be a symlink.
                    if let Ok(meta) = std::fs::symlink_metadata(&target)
                        && meta.file_type().is_symlink()
                    {
                        return Err(AgentError::SandboxDenied(format!(
                            "`{path_arg}` is a symlink; refusing to write through it"
                        )));
                    }
                    if !target.starts_with(root) {
                        return Err(AgentError::SandboxDenied(format!(
                            "`{path_arg}` resolves outside the allowed root"
                        )));
                    }
                    return Ok(target);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => match existing.file_name() {
                    Some(name) => {
                        suffix.push(name.to_os_string());
                        existing.pop();
                    }
                    None => {
                        return Err(AgentError::InvalidArguments(format!(
                            "cannot resolve `{path_arg}` under the allowed root"
                        )));
                    }
                },
                Err(e) => {
                    return Err(AgentError::AgentFailed(format!(
                        "cannot resolve `{path_arg}`: {e}"
                    )));
                }
            }
        }
    }

    /// Resolve `path_arg` (relative to the canonical `root`) to a
    /// canonical path guaranteed to stay inside `root`. See the
    /// module docs for the four layers.
    pub fn resolve_target(&self, root: &Path, path_arg: &str) -> Result<PathBuf, AgentError> {
        validate_relative_path(path_arg)?;
        let joined = root.join(path_arg);
        if !self.follow_symlinks {
            refuse_symlink_components(root, &joined)?;
        }
        let canonical = joined.canonicalize().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::InvalidArguments(format!(
                    "`{path_arg}` does not exist under the allowed root"
                ))
            } else {
                AgentError::AgentFailed(format!("cannot resolve `{path_arg}`: {e}"))
            }
        })?;
        if !canonical.starts_with(root) {
            tracing::warn!(
                root = %root.display(),
                path = path_arg,
                canonical = %canonical.display(),
                "local-fs: refusing path that escapes the allowed root after canonicalisation"
            );
            return Err(AgentError::SandboxDenied(format!(
                "`{path_arg}` resolves outside the allowed root"
            )));
        }
        Ok(canonical)
    }
}

/// Lexical validation of the relative `path` argument, run before
/// any filesystem access: rejects empty, absolute, `..`-bearing and
/// control-char paths.
fn validate_relative_path(path_arg: &str) -> Result<(), AgentError> {
    if path_arg.is_empty() {
        return Err(AgentError::InvalidArguments(
            "`path` must not be empty".into(),
        ));
    }
    if path_arg.chars().any(|c| c.is_control()) {
        return Err(AgentError::InvalidArguments(
            "`path` must not contain control characters".into(),
        ));
    }
    let p = Path::new(path_arg);
    if p.is_absolute() {
        return Err(AgentError::InvalidArguments(
            "`path` must be relative to `root` (absolute paths are not allowed)".into(),
        ));
    }
    for c in p.components() {
        match c {
            Component::Normal(name) => {
                // Plan 1796759253278 amendment: refuse `~…` and
                // `$…` components explicitly. No expansion happens
                // (no shell, Rust never expands `~`), so these can
                // only be literal names — refused to make the
                // guarantee explicit rather than relying on
                // literal-name confinement.
                let s = name.to_str().unwrap_or("");
                if s.starts_with('~') || s.starts_with('$') {
                    return Err(AgentError::InvalidArguments(
                        "`path` components must not start with `~` or `$` \
                         (no tilde/env expansion is performed)"
                            .into(),
                    ));
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(AgentError::InvalidArguments(
                    "`path` must not contain `..` or root/prefix components".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Walk the components of `joined` below `root` and refuse the
/// whole path when any component is a symlink (only called when
/// `follow_symlinks = false`). The root itself is already
/// canonical, so it is not re-checked.
fn refuse_symlink_components(root: &Path, joined: &Path) -> Result<(), AgentError> {
    let rel = joined.strip_prefix(root).unwrap_or_else(|_| Path::new(""));
    let mut prefix = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(name) = comp {
            prefix.push(name);
        } else {
            continue;
        }
        match std::fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(AgentError::SandboxDenied(format!(
                    "`{}` traverses a symlink, which is refused (follow_symlinks = false)",
                    joined.display()
                )));
            }
            Ok(_) => {}
            // Vanished between the walk and the check: the
            // canonicalise step right after reports the NotFound.
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

/// Match a relative path (`a/b/c.rs`, `/`-separated) against a glob
/// pattern. `*` and `?` stay within one path segment, `**` matches
/// zero or more whole segments, `[...]` is a char class within a
/// segment (`!`/`^` negates). No filesystem access — pure matching
/// so it can be unit-tested without a fixture tree.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    match_segments(&pat, &p)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match pat.first() {
        None => path.is_empty(),
        Some(&"**") => (0..=path.len()).any(|i| match_segments(&pat[1..], &path[i..])),
        Some(&seg) => {
            !path.is_empty() && seg_match(seg, path[0]) && match_segments(&pat[1..], &path[1..])
        }
    }
}

fn seg_match(pat: &str, seg: &str) -> bool {
    seg_match_chars(
        &pat.chars().collect::<Vec<_>>(),
        &seg.chars().collect::<Vec<_>>(),
    )
}

fn seg_match_chars(p: &[char], s: &[char]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some('*') => (0..=s.len()).any(|i| seg_match_chars(&p[1..], &s[i..])),
        Some('?') => !s.is_empty() && seg_match_chars(&p[1..], &s[1..]),
        Some('[') => {
            if s.is_empty() {
                return false;
            }
            let mut i = 1;
            let negate = matches!(p.get(1), Some('!') | Some('^'));
            if negate {
                i = 2;
            }
            let c = s[0];
            let mut matched = false;
            while i < p.len() && p[i] != ']' {
                if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                    if p[i] <= c && c <= p[i + 2] {
                        matched = true;
                    }
                    i += 3;
                } else {
                    if p[i] == c {
                        matched = true;
                    }
                    i += 1;
                }
            }
            if i >= p.len() {
                // Unterminated class: treat `[` as a literal.
                return s[0] == '[' && seg_match_chars(&p[1..], &s[1..]);
            }
            (matched != negate) && seg_match_chars(&p[i + 1..], &s[1..])
        }
        Some(&c) => !s.is_empty() && s[0] == c && seg_match_chars(&p[1..], &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_star_stays_in_segment() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "src/main.rs"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/a/main.rs"));
    }

    #[test]
    fn glob_doublestar_crosses_segments() {
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(glob_match("**/*.rs", "src/a/main.rs"));
        assert!(glob_match("src/**", "src/a/b/c.txt"));
        assert!(glob_match("src/**/main.rs", "src/main.rs"));
        assert!(!glob_match("**/*.rs", "src/main.py"));
    }

    #[test]
    fn glob_question_and_class() {
        assert!(glob_match("?.rs", "a.rs"));
        assert!(!glob_match("?.rs", "ab.rs"));
        assert!(glob_match("[abc].rs", "b.rs"));
        assert!(!glob_match("[abc].rs", "d.rs"));
        assert!(glob_match("[!abc].rs", "d.rs"));
        assert!(glob_match("[a-c].rs", "b.rs"));
        assert!(!glob_match("[a-c].rs", "e.rs"));
    }

    #[test]
    fn relative_path_validation() {
        assert!(validate_relative_path("src/main.rs").is_ok());
        assert!(validate_relative_path("./src/main.rs").is_ok());
        for bad in ["", "../etc/passwd", "a/../../b", "/abs/path", "a\0b"] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn relative_path_validation_refuses_tilde_and_dollar_components() {
        // Plan 1796759253278 amendment: no tilde/env expansion exists
        // anywhere (Rust never expands `~`, exec is shell-less), so
        // `~…` / `$…` components are refused explicitly instead of
        // being confined as literal directory names.
        for bad in ["~/x", "~", "$HOME/x", "${HOME}/x", "a/$VAR/b", "a/~user/b"] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        // `$` stays allowed INSIDE a component (e.g. regex anchors for
        // rg in exec argv) — only a leading `$` is refused.
        assert!(validate_relative_path("a$b/c.rs").is_ok());
    }

    #[test]
    fn resolve_root_refuses_tilde_dollar_and_parent_components() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        for bad in [
            "~",
            "~/x",
            "$HOME",
            format!("{}/root/..", fx.tmp.to_string_lossy()).as_str(),
        ] {
            assert!(
                sb.resolve_root(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn extend_adds_extra_root_and_keeps_existing() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        let root = fx.root.canonicalize().unwrap();
        let extra = fx.tmp.join("outside").canonicalize().unwrap();
        let extended = sb.extend(extra.clone());
        // The extra root is now an allowed root.
        assert_eq!(
            extended.resolve_root(&extra.to_string_lossy()).unwrap(),
            extra
        );
        // The original root still works.
        assert_eq!(
            extended.resolve_root(&root.to_string_lossy()).unwrap(),
            root
        );
        // Extending twice does not duplicate.
        let twice = extended.extend(extra.clone());
        assert_eq!(twice.roots().len(), 2);
        // The original sandbox is unchanged.
        assert!(sb.resolve_root(&extra.to_string_lossy()).is_err());
    }

    #[test]
    fn canonical_confinement_is_component_wise() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        let root = fx.root.canonicalize().unwrap();
        // A sibling directory whose name shares a prefix with the
        // root must NOT match `starts_with` component-wise.
        let sibling = fx.tmp.join("root2");
        std::fs::create_dir_all(&sibling).unwrap();
        let sibling_canon = sibling.canonicalize().unwrap();
        assert!(
            sb.resolve_root(&sibling_canon.to_string_lossy()).is_err(),
            "prefix sibling must not be accepted as a root"
        );
        // And a path resolving to the sibling is refused by
        // resolve_target's starts_with check.
        let err = sb.resolve_target(&root, "../root2/x").unwrap_err();
        assert!(matches!(err, AgentError::InvalidArguments(_)));
    }

    #[test]
    fn from_single_root_confines_to_one_root() {
        let fx = new_target_fixture();
        let root = fx.root.canonicalize().unwrap();
        let single = FsSandbox::from_single_root(root.clone());
        assert_eq!(single.roots().len(), 1);
        assert_eq!(single.resolve_root(&root.to_string_lossy()).unwrap(), root);
        // The parent tmp dir is refused even though it exists.
        let parent = fx.tmp.canonicalize().unwrap();
        assert!(single.resolve_root(&parent.to_string_lossy()).is_err());
    }

    #[test]
    fn binary_extension_detection() {
        assert!(is_binary_path(Path::new("a/b.PNG")));
        assert!(is_binary_path(Path::new("x.so")));
        assert!(is_binary_path(Path::new("db.sqlite3")));
        assert!(!is_binary_path(Path::new("src/main.rs")));
        assert!(!is_binary_path(Path::new("README")));
    }

    struct NewTargetFixture {
        tmp: std::path::PathBuf,
        root: std::path::PathBuf,
    }

    fn new_target_fixture() -> NewTargetFixture {
        let tmp = std::env::temp_dir().join(format!("nagent-sandbox-new-{}", uuid::Uuid::new_v4()));
        let root = tmp.join("root");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(tmp.join("outside")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("src", root.join("link_inside")).unwrap();
            std::os::unix::fs::symlink(tmp.join("outside"), root.join("link_escape")).unwrap();
        }
        NewTargetFixture { tmp, root }
    }

    impl Drop for NewTargetFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.tmp);
        }
    }

    fn sandbox_for(root: &Path) -> FsSandbox {
        FsSandbox::new(&crate::LocalFsAgentConfig {
            allowed_roots: vec![root.to_path_buf()],
            ..Default::default()
        })
    }

    #[test]
    fn new_target_allows_existing_and_nested_new_paths() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        let root = fx.root.canonicalize().unwrap();
        let t = sb.resolve_new_target(&root, "src/new.rs").unwrap();
        assert!(t.starts_with(&root));
        assert!(t.ends_with("src/new.rs"));
        // Nested new path: parent does not exist yet.
        let t = sb.resolve_new_target(&root, "a/b/c.txt").unwrap();
        assert!(t.starts_with(&root));
        assert!(t.ends_with("a/b/c.txt"));
        // Existing file resolves to itself.
        let t = sb.resolve_new_target(&root, "src/main.rs").unwrap();
        assert!(t.ends_with("src/main.rs"));
    }

    #[test]
    fn new_target_rejects_traversal_and_absolute() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        let root = fx.root.canonicalize().unwrap();
        for bad in [
            "../outside/evil.txt",
            "src/../../outside/x",
            "/abs/path",
            "",
        ] {
            assert!(
                sb.resolve_new_target(&root, bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn new_target_refuses_symlink_final_component_and_escape() {
        let fx = new_target_fixture();
        let sb = sandbox_for(&fx.root);
        let root = fx.root.canonicalize().unwrap();
        // link_escape is a symlink to outside: refused as a component.
        let err = sb
            .resolve_new_target(&root, "link_escape/evil.txt")
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        // Writing THROUGH an existing inside symlink is refused too.
        let err = sb
            .resolve_new_target(&root, "link_inside/evil.txt")
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        // With follow_symlinks = true, an escape is still refused by
        // the canonical confinement of the anchor.
        let sb_follow = FsSandbox::new(&crate::LocalFsAgentConfig {
            allowed_roots: vec![fx.root.clone()],
            follow_symlinks: true,
            ..Default::default()
        });
        let err = sb_follow
            .resolve_new_target(&root, "link_escape/evil.txt")
            .unwrap_err();
        assert!(matches!(err, AgentError::SandboxDenied(_)), "got {err:?}");
        // A plain new file under an inside symlink resolves inside.
        let t = sb_follow
            .resolve_new_target(&root, "link_inside/new.rs")
            .unwrap();
        assert!(t.starts_with(&root), "resolved to {}", t.display());
    }
}

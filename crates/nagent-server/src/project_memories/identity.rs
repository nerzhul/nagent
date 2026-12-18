//! Resolve the `project_key` of an attached sandbox.
//!
//! The `project_key` is the stable identity a per-project memory is
//! filed under. It is a **normalized remote URL** (`git:<host>/<owner>/
//! <repo>`) whenever the project is a git clone, so the memory survives
//! re-clones and unifies the main clone with its session worktrees
//! (a `git worktree` shares the main clone's `remote.origin.url`). For
//! a non-git project root it falls back to `path:<canonical root>`.
//!
//! Resolution order (deterministic):
//! 1. the sandbox root itself is a git repo → its `origin` URL;
//! 2. else the repos under `<root>/git` — the session's worktree-bound
//!    `dest` when present, else the single repo when unambiguous → its
//!    `origin` URL;
//! 3. else (no git, no parseable origin, ambiguous multi-repo) →
//!    `path:<canonical root>`.
//!
//! The agents crate never shells out to git: the key is resolved
//! server-side here and attached to the [`nagent_agents::UserContext`]
//! by the tool loop.

use std::path::Path;

use crate::sandboxes::{clone, pull};

/// Resolve the `project_key` for the sandbox rooted at `root`.
/// `worktree_dest` is the session's chat-worktree-bound clone `dest`
/// (from `chat_sessions.worktree`), when the session has one — it
/// disambiguates a multi-repo sandbox. Returns `None` only when the
/// root cannot be canonicalised at all; otherwise a key is always
/// produced (URL or path fallback).
pub async fn resolve_project_key(root: &Path, worktree_dest: Option<&str>) -> Option<String> {
    let canon = tokio::fs::canonicalize(root).await.ok()?;

    // 1. The root itself is a git repo.
    if canon.join(".git").exists() {
        if let Some(remote) = pull::origin_url(&canon).await
            && let Some(key) = normalize_project_key(&remote)
        {
            return Some(key);
        }
        return Some(path_key(&canon));
    }

    // 2. Repos live under `<root>/git/<dest>`.
    let git_dir = canon.join(clone::GIT_DIR_NAME);
    let Ok(git_canon) = tokio::fs::canonicalize(&git_dir).await else {
        return Some(path_key(&canon));
    };
    if !git_canon.starts_with(&canon) {
        return Some(path_key(&canon));
    }
    let repos = clone::list_repos(&git_canon).await;
    let chosen = match worktree_dest {
        Some(dest) => repos.iter().find(|r| r.dest == dest),
        None if repos.len() == 1 => repos.first(),
        // Ambiguous multi-repo sandbox with no worktree binding — no
        // deterministic single repo, fall back to the root path.
        None => None,
    };
    if let Some(repo) = chosen
        && let Some(remote) = repo.remote.as_deref()
        && let Some(key) = normalize_project_key(remote)
    {
        return Some(key);
    }

    // 3. Fallback: the canonical sandbox root path.
    Some(path_key(&canon))
}

fn path_key(canon: &Path) -> String {
    format!("path:{}", canon.display())
}

/// Safe display label of a `project_key` for UI surfaces (plan
/// 1797586592010 §5.4): `path:` keys show the directory basename,
/// `git:` keys show `owner/repo`, anything else passes through. The
/// FULL key stays confined to owner-scoped API responses — it never
/// appears in logs, audit rows, or prompt labels.
pub fn project_display_label(project_key: &str) -> String {
    if let Some(rest) = project_key.strip_prefix("path:") {
        return Path::new(rest)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| rest.to_string());
    }
    if let Some(rest) = project_key.strip_prefix("git:") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            return format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        }
        return rest.to_string();
    }
    project_key.to_string()
}

/// Normalize a git remote URL into `git:<host>/<owner>/<repo>`.
///
/// Tolerant read-mode (an origin may have been set by hand): accepts
/// `https://`, `http://`, and scp-like `git@host:owner/repo.git`
/// forms; lowercases the host; strips a trailing `.git` and trailing
/// slashes; refuses URLs that embed a username or password (the same
/// policy [`clone::parse_repo_spec`] enforces at clone time, so a
/// credential can never become part of the key — AGENTS.md §6).
/// Returns `None` when no `host/owner/repo` triple can be extracted.
pub fn normalize_project_key(remote: &str) -> Option<String> {
    let remote = remote.trim().trim_end_matches('/');
    if remote.is_empty() {
        return None;
    }

    // scp-like form: `[user@]host:owner/repo.git` (no `://`).
    if !remote.contains("://") {
        if let Some((userinfo, path)) = remote.split_once(':') {
            let host = userinfo.rsplit('@').next()?.trim().to_ascii_lowercase();
            return owner_repo_key(&host, path.trim_start_matches('/'));
        }
        return None;
    }

    // URL form.
    let url = url::Url::parse(remote).ok()?;
    // Refuse embedded credentials (user:pass@host) — same policy as
    // the clone route, so a token can never leak into the key.
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    owner_repo_key(&host, url.path().trim_start_matches('/'))
}

/// Build `git:<host>/<owner>/<repo>` from a host + a repo path,
/// stripping a trailing `.git`. Extra path segments beyond
/// `owner/repo` are ignored (GHES subgroups collapse to the last two
/// segments, matching `parse_repo_spec`'s shallow contract). Host,
/// owner and repo are all lowercased so the key is a case-insensitive
/// identity — git hosts treat repo paths case-insensitively, and a
/// re-clone with different casing must resolve to the same memory.
fn owner_repo_key(host: &str, path: &str) -> Option<String> {
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let owner = segs[segs.len() - 2].to_ascii_lowercase();
    let repo = segs[segs.len() - 1].to_ascii_lowercase();
    if host.is_empty() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("git:{host}/{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_https_url() {
        assert_eq!(
            normalize_project_key("https://github.com/acme/widget.git"),
            Some("git:github.com/acme/widget".into())
        );
        // No .git suffix, trailing slash tolerated.
        assert_eq!(
            normalize_project_key("https://github.com/acme/widget/"),
            Some("git:github.com/acme/widget".into())
        );
        // Host lowercased.
        assert_eq!(
            normalize_project_key("https://GitHub.COM/Acme/Widget.git"),
            Some("git:github.com/acme/widget".into())
        );
    }

    #[test]
    fn normalize_scp_like_url() {
        assert_eq!(
            normalize_project_key("git@github.com:acme/widget.git"),
            Some("git:github.com/acme/widget".into())
        );
        assert_eq!(
            normalize_project_key("git@gitlab.com:group/sub/project.git"),
            Some("git:gitlab.com/sub/project".into())
        );
    }

    #[test]
    fn normalize_refuses_credentials() {
        assert_eq!(
            normalize_project_key("https://user:token@github.com/acme/widget.git"),
            None
        );
        assert_eq!(
            normalize_project_key("https://user@github.com/acme/widget.git"),
            None
        );
    }

    #[test]
    fn normalize_rejects_unparseable() {
        assert_eq!(normalize_project_key(""), None);
        assert_eq!(normalize_project_key("   "), None);
        assert_eq!(normalize_project_key("https://github.com"), None); // no owner/repo
        assert_eq!(normalize_project_key("not a url at all"), None);
    }
}

//! JSON projections from raw GitHub API payloads to the shapes
//! consumed by the LLM tools and by the PR dashboard.
//!
//! Every projection is a pure function of the upstream `Value`;
//! missing fields degrade to `null` / empty arrays so a
//! GitHub-side schema change can never panic the server.

use serde_json::{Value, json};

use crate::client::truncate;

/// First line of a multi-line string (commit message, …).
pub fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// Truncate a JSON string field to `cap` bytes at a char
/// boundary (marker appended); non-strings pass through.
fn cap_value(v: &Value, cap: usize) -> Value {
    match v {
        Value::String(s) => Value::String(truncate(s, cap)),
        other => other.clone(),
    }
}

/// `true` when a JSON string field exceeds `cap` bytes (before
/// truncation), so the caller can set an explicit flag.
fn is_over_cap(v: &Value, cap: usize) -> bool {
    matches!(v, Value::String(s) if s.len() > cap)
}

/// Project one file entry from `GET /repos/{o}/{r}/pulls/{n}/files`
/// or from the `files` array of
/// `GET /repos/{o}/{r}/commits/{sha}` — the two shapes are the
/// same. `patch` is capped at `max_patch_bytes`.
pub fn project_file_change(f: &Value, max_patch_bytes: usize) -> Value {
    let patch = f.get("patch").cloned().unwrap_or(Value::Null);
    json!({
        "filename": f.get("filename"),
        "previous_filename": f.get("previous_filename"),
        "status": f.get("status"),
        "additions": f.get("additions"),
        "deletions": f.get("deletions"),
        "changes": f.get("changes"),
        "sha": f.get("sha"),
        "blob_url": f.get("blob_url"),
        "patch_truncated": is_over_cap(&patch, max_patch_bytes),
        "patch": cap_value(&patch, max_patch_bytes),
    })
}

/// Project one commit from `GET /repos/{o}/{r}/pulls/{n}/commits`.
/// Only the first line of the message is kept — the list is a
/// navigation aid, not a full log.
pub fn project_pr_commit(c: &Value) -> Value {
    let message = c
        .get("commit")
        .and_then(|c| c.get("message"))
        .and_then(|m| m.as_str())
        .unwrap_or("");
    let author = c
        .get("author")
        .and_then(|a| a.get("login"))
        .cloned()
        .unwrap_or_else(|| {
            c.get("commit")
                .and_then(|c| c.get("author"))
                .and_then(|a| a.get("name"))
                .cloned()
                .unwrap_or(Value::Null)
        });
    json!({
        "sha": c.get("sha"),
        "message": first_line(message),
        "author": author,
        "authored_at": c.get("commit").and_then(|c| c.get("author")).and_then(|a| a.get("date")),
        "html_url": c.get("html_url"),
    })
}

/// Project one review from `GET /repos/{o}/{r}/pulls/{n}/reviews`.
/// `body` is capped at `max_body_bytes`.
pub fn project_review(r: &Value, max_body_bytes: usize) -> Value {
    json!({
        "id": r.get("id"),
        "user": login_of(r),
        "state": r.get("state"),
        "body": cap_value(&r.get("body").cloned().unwrap_or(Value::Null), max_body_bytes),
        "commit_id": r.get("commit_id"),
        "submitted_at": r.get("submitted_at"),
        "html_url": r.get("html_url"),
    })
}

/// Project one workflow run from the `workflow_runs` array of
/// `GET /repos/{o}/{r}/actions/runs` (or the workflow-scoped
/// `/actions/workflows/{id}/runs` variant) — plan 1796022909851
/// gap G2. Long string fields (`name`, `head_branch`) are capped
/// at `max_body_bytes`.
pub fn project_workflow_run(r: &Value, max_body_bytes: usize) -> Value {
    json!({
        "id": r.get("id"),
        "run_id": r.get("run_id"),
        "name": cap_value(&r.get("name").cloned().unwrap_or(Value::Null), max_body_bytes),
        "head_branch": cap_value(&r.get("head_branch").cloned().unwrap_or(Value::Null), max_body_bytes),
        "head_sha": r.get("head_sha"),
        "status": r.get("status"),
        "conclusion": r.get("conclusion"),
        "run_number": r.get("run_number"),
        "run_attempt": r.get("run_attempt"),
        "event": r.get("event"),
        "workflow_id": r.get("workflow_id"),
        "actor": r
            .get("actor")
            .and_then(|a| a.get("login"))
            .cloned()
            .unwrap_or(Value::Null),
        "run_started_at": r.get("run_started_at"),
        "created_at": r.get("created_at"),
        "updated_at": r.get("updated_at"),
        "html_url": r.get("html_url"),
    })
}

/// Project one review comment from
/// `GET /repos/{o}/{r}/pulls/{n}/comments` or the issue-comments
/// endpoint — the shapes overlap. `body` and `diff_hunk` are
/// capped at `max_body_bytes`.
pub fn project_review_comment(c: &Value, max_body_bytes: usize) -> Value {
    json!({
        "id": c.get("id"),
        "user": login_of(c),
        "path": c.get("path"),
        "line": c.get("line"),
        "original_line": c.get("original_line"),
        "in_reply_to_id": c.get("in_reply_to_id"),
        "body": cap_value(&c.get("body").cloned().unwrap_or(Value::Null), max_body_bytes),
        "diff_hunk": cap_value(&c.get("diff_hunk").cloned().unwrap_or(Value::Null), max_body_bytes),
        "created_at": c.get("created_at"),
        "html_url": c.get("html_url"),
    })
}

/// Project one entry of `GET /git/trees/{ref}?recursive=1`.
fn project_tree_entry(t: &Value) -> Value {
    json!({
        "path": t.get("path"),
        "mode": t.get("mode"),
        "type": t.get("type"),
        "sha": t.get("sha"),
        "size": t.get("size"),
    })
}

/// Project the whole tree response, capped at `max_entries`
/// entries. `truncated` is true when either upstream truncated
/// the walk (`"truncated": true` in the payload) or the cap
/// clipped the list.
pub fn project_tree_entries(raw: &Value, max_entries: usize) -> Value {
    let all: Vec<Value> = raw
        .get("tree")
        .and_then(|t| t.as_array())
        .map(|arr| arr.iter().map(project_tree_entry).collect())
        .unwrap_or_default();
    let upstream_truncated = raw
        .get("truncated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let truncated = upstream_truncated || all.len() > max_entries;
    let entries: Vec<Value> = all.into_iter().take(max_entries.max(1)).collect();
    json!({
        "sha": raw.get("sha"),
        "count": entries.len(),
        "truncated": truncated,
        "entries": entries,
    })
}

/// Project one hit of `GET /search/code`.
pub fn project_code_hit(item: &Value) -> Value {
    json!({
        "name": item.get("name"),
        "path": item.get("path"),
        "sha": item.get("sha"),
        "repo": item.get("repository").and_then(|r| r.get("full_name")),
        "html_url": item.get("html_url"),
        "score": item.get("score"),
    })
}

/// Project one repo object of a list endpoint (`/orgs/{org}/repos`,
/// `/user/repos`, …) into the LLM-facing summary row.
pub fn project_repo_list_item(v: &Value) -> Value {
    json!({
        "full_name": v.get("full_name"),
        "description": v.get("description"),
        "private": v.get("private"),
        "archived": v.get("archived"),
        "fork": v.get("fork"),
        "default_branch": v.get("default_branch"),
        "language": v.get("language"),
        "stargazers_count": v.get("stargazers_count"),
        "forks_count": v.get("forks_count"),
        "open_issues_count": v.get("open_issues_count"),
        "pushed_at": v.get("pushed_at"),
        "html_url": v.get("html_url"),
    })
}

/// Project `GET /repos/{o}/{r}/commits/{sha}` (commit detail).
/// Each file's `patch` is capped at `max_patch_bytes`, like the
/// PR-files projection.
pub fn project_commit_detail(c: &Value, max_patch_bytes: usize) -> Value {
    let files: Vec<Value> = c
        .get("files")
        .and_then(|f| f.as_array())
        .map(|arr| {
            arr.iter()
                .map(|f| project_file_change(f, max_patch_bytes))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "sha": c.get("sha"),
        "message": c.get("commit").and_then(|c| c.get("message")),
        "author": c.get("commit").and_then(|c| c.get("author")),
        "committer": c.get("commit").and_then(|c| c.get("committer")),
        "parents": c.get("parents"),
        "stats": c.get("stats"),
        "files_count": files.len(),
        "files": files,
        "html_url": c.get("html_url"),
    })
}

/// Extract `login` from a GitHub `user` object.
pub fn login_of(v: &Value) -> Value {
    v.get("user")
        .and_then(|u| u.get("login"))
        .cloned()
        .unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Shortcut story-link detection on GitHub payloads.
//
// A PR can reference a Shortcut story in its title (`sc-123 …`, legacy
// `ch123…`), in its head branch name, or through the comment the
// Shortcut GitHub app (`shortcut[bot]`) posts on the PR. These helpers
// extract the candidate story ids and recognise the app's comments;
// verifying that the PR is actually attached to the story is the
// caller's job (Shortcut side).
// ---------------------------------------------------------------------------

/// Byte-level "word char" for token boundaries: alphanumerics and `_`
/// count as word; `-`, `.`, `/`, `[` … are boundaries, so `sc-123`
/// matches inside `[sc-123]`, `feature/sc-123-fix`, `…/story/123`, …
fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Parse the digit run starting at `start`; returns `(id, end)` when
/// at least one digit is present.
fn parse_id_run(b: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut j = start;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j == start {
        return None;
    }
    // The id must be followed by a non-word char (or end of text) so
    // `sc-123abc` does not parse as story 123.
    if j < b.len() && is_word_byte(b[j]) {
        return None;
    }
    let Ok(id) = std::str::from_utf8(&b[start..j])
        .unwrap_or("")
        .parse::<u64>()
    else {
        return None;
    };
    Some((id, j))
}

/// Extract every Shortcut story id referenced in a free-text blob
/// (PR title, branch name, comment body). Recognised forms, all
/// case-insensitive on the letters:
///
/// - `sc-123` / `sc123` — the current short id;
/// - `ch123` — the legacy Clubhouse short id;
/// - `…shortcut.com/<workspace>/story/123…` — the app URL the
///   Shortcut GitHub app posts in its comments.
///
/// Ids are deduped, in order of first appearance.
pub fn extract_shortcut_story_ids(text: &str) -> Vec<u64> {
    const HOST: &[u8] = b"shortcut.com";
    let b = text.as_bytes();
    let mut ids: Vec<u64> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let prev_word = i > 0 && is_word_byte(b[i - 1]);
        let c = b[i];
        // URL form: …shortcut.com/<ws>/story/<id>
        if i + HOST.len() <= b.len() && b[i..i + HOST.len()].eq_ignore_ascii_case(HOST) {
            let mut j = i + HOST.len();
            if j < b.len() && b[j] == b'/' {
                j += 1;
                let ws_start = j;
                while j < b.len() && b[j] != b'/' && b[j] != b'?' && b[j] != b'#' {
                    j += 1;
                }
                if j > ws_start
                    && j + 7 <= b.len()
                    && b[j..j + 7].eq_ignore_ascii_case(b"/story/")
                    && let Some((id, end)) = parse_id_run(b, j + 7)
                {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                    i = end;
                    continue;
                }
            }
            i += HOST.len();
            continue;
        }
        // `sc-123` / `sc123`
        if !prev_word
            && (c == b's' || c == b'S')
            && i + 2 < b.len()
            && (b[i + 1] == b'c' || b[i + 1] == b'C')
        {
            let mut j = i + 2;
            if j < b.len() && b[j] == b'-' {
                j += 1;
            }
            if let Some((id, end)) = parse_id_run(b, j) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
                i = end;
                continue;
            }
        }
        // legacy `ch123`
        if !prev_word
            && (c == b'c' || c == b'C')
            && i + 2 < b.len()
            && (b[i + 1] == b'h' || b[i + 1] == b'H')
            && let Some((id, end)) = parse_id_run(b, i + 2)
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
            i = end;
            continue;
        }
        i += 1;
    }
    ids
}

/// `true` when a GitHub issue/PR comment was authored by the Shortcut
/// GitHub app: `user.type == "Bot"` and the login starts with
/// `shortcut` (the app's bot is `shortcut[bot]`). Those comments carry
/// the `app.shortcut.com/<ws>/story/<id>` link back to the story.
/// Accepts both the raw upstream shape (`user: {login, type}`) and
/// the projected one from [`project_issue_comment`]
/// (`user: "<login>"`, `user_type: "Bot"`).
pub fn is_shortcut_app_comment(c: &Value) -> bool {
    let (login, ty) = match c.get("user") {
        Some(Value::String(login)) => (
            Some(login.as_str()),
            c.get("user_type").and_then(|t| t.as_str()),
        ),
        user => (
            user.and_then(|u| u.get("login")).and_then(|l| l.as_str()),
            user.and_then(|u| u.get("type")).and_then(|t| t.as_str()),
        ),
    };
    ty.is_some_and(|t| t.eq_ignore_ascii_case("bot"))
        && login.is_some_and(|l| l.to_ascii_lowercase().starts_with("shortcut"))
}

/// `true` when `url` points at `github.com/<owner>/<repo>/pull/<number>`
/// (case-insensitive, trailing path/query/fragment ignored). Used to
/// check that a Shortcut story's attached pull request is this PR.
pub fn url_matches_pr(url: &str, owner: &str, repo: &str, number: u64) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(idx) = lower.find("github.com/") else {
        return false;
    };
    let path = &lower[idx + "github.com/".len()..];
    let segs: Vec<&str> = path
        .split(['/', '?', '#'])
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 4 {
        return false;
    }
    segs[0] == owner.to_ascii_lowercase()
        && segs[1] == repo.to_ascii_lowercase()
        && segs[2] == "pull"
        && segs[3].parse::<u64>() == Ok(number)
}

/// Project one issue/PR comment (`GET /repos/{o}/{r}/issues/{n}/comments`)
/// for the Shortcut-link scan. `body` is capped at `max_body_bytes`;
/// the raw upstream body stays server-side.
pub fn project_issue_comment(c: &Value, max_body_bytes: usize) -> Value {
    json!({
        "id": c.get("id"),
        "user": login_of(c),
        "user_type": c.get("user").and_then(|u| u.get("type")),
        "body": cap_value(&c.get("body").cloned().unwrap_or(Value::Null), max_body_bytes),
        "created_at": c.get("created_at"),
        "html_url": c.get("html_url"),
    })
}

/// Extract the label objects (name + color) from a GitHub
/// `labels` array, preserving order.
pub fn label_objects(v: &Value) -> Vec<Value> {
    v.get("labels")
        .and_then(|l| l.as_array())
        .map(|arr| {
            arr.iter()
                .map(|l| {
                    json!({
                        "name": l.get("name"),
                        "color": l.get("color"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Project one PR from `GET /repos/{owner}/{repo}/pulls` (or
/// `/pulls/{number}`) into the dashboard table row. `repo` is the
/// `"owner/repo"` full name, injected by the caller because the
/// list endpoint's rows do not carry it.
pub fn project_pr_row(repo: &str, p: &Value) -> Value {
    json!({
        "repo": repo,
        "number": p.get("number"),
        "title": p.get("title"),
        "state": p.get("state"),
        "draft": p.get("draft"),
        "merged": p.get("merged"),
        "user": login_of(p),
        "avatar_url": p.get("user").and_then(|u| u.get("avatar_url")),
        "labels": label_objects(p),
        "head_ref": p.get("head").and_then(|h| h.get("ref")),
        "head_sha": p.get("head").and_then(|h| h.get("sha")),
        "base_ref": p.get("base").and_then(|b| b.get("ref")),
        "created_at": p.get("created_at"),
        "updated_at": p.get("updated_at"),
        "merged_at": p.get("merged_at"),
        "html_url": p.get("html_url"),
    })
}

/// Project one PR detail (`GET /repos/{owner}/{repo}/pulls/{n}`)
/// — the list row plus the diff stats and the comment count,
/// which the list endpoint does not carry. `body` is passed
/// through raw; the caller (server dashboard endpoint) applies
/// the body cap.
pub fn project_pr_detail(repo: &str, p: &Value) -> Value {
    let mut row = project_pr_row(repo, p);
    if let Some(obj) = row.as_object_mut() {
        obj.insert(
            "additions".into(),
            p.get("additions").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "deletions".into(),
            p.get("deletions").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "changed_files".into(),
            p.get("changed_files").cloned().unwrap_or(Value::Null),
        );
        obj.insert(
            "comments".into(),
            p.get("comments").cloned().unwrap_or(Value::Null),
        );
        obj.insert("body".into(), p.get("body").cloned().unwrap_or(Value::Null));
    }
    row
}

/// Project one repo object (from `GET /repos/{owner}/{repo}`,
/// `GET /orgs/{org}/repos`, or `GET /user/repos`) into the small
/// summary used by the probe-repo endpoint and the repo picker.
pub fn project_repo_summary(v: &Value) -> Value {
    json!({
        "full_name": v.get("full_name"),
        "description": v.get("description"),
        "private": v.get("private"),
        "archived": v.get("archived"),
        "default_branch": v.get("default_branch"),
        "pushed_at": v.get("pushed_at"),
        "html_url": v.get("html_url"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_pr_row_maps_the_dashboard_columns() {
        let raw = json!({
            "number": 7,
            "title": "Fix the thing",
            "state": "open",
            "draft": true,
            "merged": false,
            "user": {"login": "octo", "avatar_url": "https://avatars.example/octo"},
            "labels": [{"name": "bug", "color": "d73a4a"}, {"name": "prio"}],
            "head": {"ref": "fix/thing"},
            "base": {"ref": "main"},
            "created_at": "2026-11-20T10:00:00Z",
            "updated_at": "2026-11-25T10:00:00Z",
            "merged_at": null,
            "html_url": "https://github.com/octo/hello/pull/7",
        });
        let row = project_pr_row("octo/hello", &raw);
        assert_eq!(row["repo"], "octo/hello");
        assert_eq!(row["number"], 7);
        assert_eq!(row["title"], "Fix the thing");
        assert_eq!(row["draft"], true);
        assert_eq!(row["user"], "octo");
        assert_eq!(row["avatar_url"], "https://avatars.example/octo");
        assert_eq!(row["labels"][0]["name"], "bug");
        assert_eq!(row["labels"][0]["color"], "d73a4a");
        assert_eq!(row["labels"][1]["color"], Value::Null);
        assert_eq!(row["head_ref"], "fix/thing");
        assert_eq!(row["base_ref"], "main");
        assert_eq!(row["updated_at"], "2026-11-25T10:00:00Z");
        assert_eq!(row["html_url"], "https://github.com/octo/hello/pull/7");
    }

    #[test]
    fn project_pr_row_degrades_on_missing_fields() {
        let row = project_pr_row("octo/hello", &json!({"number": 1}));
        assert_eq!(row["number"], 1);
        assert_eq!(row["title"], Value::Null);
        assert_eq!(row["labels"], json!([]));
        assert_eq!(row["user"], Value::Null);
    }

    #[test]
    fn project_pr_detail_adds_diff_stats_and_body() {
        let raw = json!({
            "number": 7,
            "title": "t",
            "additions": 12,
            "deletions": 3,
            "changed_files": 2,
            "comments": 4,
            "body": "long body",
        });
        let row = project_pr_detail("octo/hello", &raw);
        assert_eq!(row["additions"], 12);
        assert_eq!(row["deletions"], 3);
        assert_eq!(row["changed_files"], 2);
        assert_eq!(row["comments"], 4);
        assert_eq!(row["body"], "long body");
        assert_eq!(row["repo"], "octo/hello");
    }

    #[test]
    fn project_repo_summary_keeps_the_probe_fields() {
        let raw = json!({
            "full_name": "octo/hello",
            "private": false,
            "default_branch": "main",
            "html_url": "https://github.com/octo/hello",
            "description": "demo",
        });
        let s = project_repo_summary(&raw);
        assert_eq!(s["full_name"], "octo/hello");
        assert_eq!(s["private"], false);
        assert_eq!(s["default_branch"], "main");
        assert_eq!(s["html_url"], "https://github.com/octo/hello");
    }

    #[test]
    fn first_line_strips_the_body() {
        assert_eq!(first_line("fix: thing\n\nLong explanation."), "fix: thing");
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn project_file_change_caps_the_patch() {
        let raw = json!({
            "filename": "src/main.rs",
            "status": "modified",
            "additions": 10,
            "deletions": 2,
            "changes": 12,
            "patch": "x".repeat(100),
        });
        let f = project_file_change(&raw, 10);
        assert_eq!(f["filename"], "src/main.rs");
        assert_eq!(f["patch_truncated"], true);
        assert!(f["patch"].as_str().unwrap().ends_with("…[truncated]"));
        let small = project_file_change(&raw, 1_000);
        assert_eq!(small["patch_truncated"], false);
        assert_eq!(small["patch"].as_str().unwrap().len(), 100);
        // A missing patch degrades to null, not a panic.
        let no_patch = project_file_change(&json!({"filename": "a"}), 10);
        assert_eq!(no_patch["patch"], Value::Null);
        assert_eq!(no_patch["patch_truncated"], false);
    }

    #[test]
    fn project_pr_commit_keeps_only_the_first_message_line() {
        let raw = json!({
            "sha": "abc123",
            "commit": {
                "message": "feat: x\n\nbody line",
                "author": {"name": "Octo", "date": "2026-01-01T00:00:00Z"},
            },
            "author": {"login": "octo"},
            "html_url": "https://github.com/octo/hello/commit/abc123",
        });
        let c = project_pr_commit(&raw);
        assert_eq!(c["sha"], "abc123");
        assert_eq!(c["message"], "feat: x");
        assert_eq!(c["author"], "octo");
        assert_eq!(c["authored_at"], "2026-01-01T00:00:00Z");
        // No login on the author object → falls back to the
        // commit author name.
        let no_login = json!({"sha": "d", "commit": {"message": "m", "author": {"name": "Octo"}}});
        assert_eq!(project_pr_commit(&no_login)["author"], "Octo");
    }

    #[test]
    fn project_review_caps_the_body() {
        let raw = json!({
            "id": 9,
            "user": {"login": "reviewer"},
            "state": "CHANGES_REQUESTED",
            "body": "y".repeat(500),
        });
        let r = project_review(&raw, 32);
        assert_eq!(r["state"], "CHANGES_REQUESTED");
        assert_eq!(r["user"], "reviewer");
        assert!(r["body"].as_str().unwrap().ends_with("…[truncated]"));
        assert!(r["body"].as_str().unwrap().len() < 500);
    }

    #[test]
    fn project_review_comment_keeps_position_fields() {
        let raw = json!({
            "id": 3,
            "user": {"login": "octo"},
            "path": "src/lib.rs",
            "line": 42,
            "body": "nit",
            "diff_hunk": "@@ -1 +1 @@",
            "html_url": "https://github.com/octo/hello/pull/1#discussion_r3",
        });
        let c = project_review_comment(&raw, 1_000);
        assert_eq!(c["path"], "src/lib.rs");
        assert_eq!(c["line"], 42);
        assert_eq!(c["body"], "nit");
        assert_eq!(c["diff_hunk"], "@@ -1 +1 @@");
    }

    #[test]
    fn project_tree_entries_caps_and_flags_truncation() {
        let raw = json!({
            "sha": "tree-sha",
            "truncated": false,
            "tree": [
                {"path": "src", "mode": "040000", "type": "tree", "sha": "t1"},
                {"path": "src/main.rs", "mode": "100644", "type": "blob", "sha": "b1", "size": 12},
                {"path": "README.md", "mode": "100644", "type": "blob", "sha": "b2", "size": 5},
            ],
        });
        let t = project_tree_entries(&raw, 2);
        assert_eq!(t["count"], 2);
        assert_eq!(t["truncated"], true);
        assert_eq!(t["entries"][0]["path"], "src");
        assert_eq!(t["entries"][1]["size"], 12);
        // Upstream-side truncation is surfaced even under the cap.
        let up = json!({"truncated": true, "tree": [{"path": "a", "type": "blob"}]});
        let t2 = project_tree_entries(&up, 100);
        assert_eq!(t2["truncated"], true);
        assert_eq!(t2["count"], 1);
    }

    #[test]
    fn project_code_hit_reads_the_repo_full_name() {
        let raw = json!({
            "name": "main.rs",
            "path": "src/main.rs",
            "sha": "b1",
            "repository": {"full_name": "octo/hello"},
            "html_url": "https://github.com/octo/hello/blob/main/src/main.rs",
            "score": 1.5,
        });
        let h = project_code_hit(&raw);
        assert_eq!(h["repo"], "octo/hello");
        assert_eq!(h["path"], "src/main.rs");
        assert_eq!(h["score"], 1.5);
    }

    #[test]
    fn project_repo_list_item_keeps_the_list_columns() {
        let raw = json!({
            "full_name": "acme/api",
            "private": true,
            "archived": false,
            "fork": false,
            "default_branch": "main",
            "language": "Rust",
            "stargazers_count": 7,
            "forks_count": 2,
            "open_issues_count": 3,
            "html_url": "https://github.com/acme/api",
        });
        let r = project_repo_list_item(&raw);
        assert_eq!(r["full_name"], "acme/api");
        assert_eq!(r["language"], "Rust");
        assert_eq!(r["private"], true);
        assert_eq!(r["stargazers_count"], 7);
    }

    #[test]
    fn extract_shortcut_story_ids_finds_sc_ch_and_urls() {
        assert_eq!(extract_shortcut_story_ids("sc-123 Fix login"), vec![123]);
        assert_eq!(extract_shortcut_story_ids("[SC-42] feat"), vec![42]);
        assert_eq!(extract_shortcut_story_ids("ch987 legacy"), vec![987]);
        assert_eq!(
            extract_shortcut_story_ids("see https://app.shortcut.com/my-ws/story/555 and sc-7"),
            vec![555, 7]
        );
        // Branch-style references.
        assert_eq!(
            extract_shortcut_story_ids("feature/sc-321-fix-thing"),
            vec![321]
        );
        // Dedup, order of first appearance.
        assert_eq!(
            extract_shortcut_story_ids("sc-9 then ch9 then sc-9"),
            vec![9]
        );
        // No false positives inside words.
        assert!(extract_shortcut_story_ids("discuss123 scales 100").is_empty());
        // `sc-123abc` is not a story ref (digit run glued to letters).
        assert!(extract_shortcut_story_ids("sc-123abc").is_empty());
        assert!(extract_shortcut_story_ids("").is_empty());
    }

    #[test]
    fn is_shortcut_app_comment_matches_the_bot_only() {
        // Raw upstream shape.
        let bot = json!({"user": {"login": "shortcut[bot]", "type": "Bot"}, "body": "…"});
        assert!(is_shortcut_app_comment(&bot));
        let human = json!({"user": {"login": "shortcut-fan", "type": "User"}, "body": "…"});
        assert!(!is_shortcut_app_comment(&human));
        // A bot that is not Shortcut.
        let other = json!({"user": {"login": "dependabot[bot]", "type": "Bot"}});
        assert!(!is_shortcut_app_comment(&other));
        assert!(!is_shortcut_app_comment(&json!({})));
        // Projected shape (project_issue_comment): user is the login
        // string, type moved to user_type.
        let projected = project_issue_comment(&bot, 1024);
        assert_eq!(projected["user"], "shortcut[bot]");
        assert!(is_shortcut_app_comment(&projected));
        let projected_human = project_issue_comment(&human, 1024);
        assert!(!is_shortcut_app_comment(&projected_human));
    }

    #[test]
    fn url_matches_pr_accepts_github_pr_urls() {
        assert!(url_matches_pr(
            "https://github.com/Octo/Hello/pull/7",
            "octo",
            "hello",
            7
        ));
        assert!(url_matches_pr(
            "https://github.com/octo/hello/pull/7#issuecomment-1",
            "octo",
            "hello",
            7
        ));
        assert!(!url_matches_pr(
            "https://github.com/octo/hello/pull/8",
            "octo",
            "hello",
            7
        ));
        assert!(!url_matches_pr(
            "https://github.com/octo/other/pull/7",
            "octo",
            "hello",
            7
        ));
        assert!(!url_matches_pr(
            "https://example.com/octo/hello/pull/7",
            "octo",
            "hello",
            7
        ));
        assert!(!url_matches_pr("not a url", "octo", "hello", 7));
    }

    #[test]
    fn project_issue_comment_caps_body_and_keeps_user() {
        let raw = json!({
            "id": 5,
            "user": {"login": "shortcut[bot]", "type": "Bot"},
            "body": "y".repeat(500),
            "created_at": "2026-01-01T00:00:00Z",
            "html_url": "https://github.com/o/r/pull/1#issuecomment-5",
        });
        let c = project_issue_comment(&raw, 32);
        assert_eq!(c["user"], "shortcut[bot]");
        assert_eq!(c["user_type"], "Bot");
        assert!(c["body"].as_str().unwrap().ends_with("…[truncated]"));
        let small = project_issue_comment(&json!({"user": {"login": "octo"}, "body": "hi"}), 100);
        assert_eq!(small["body"], "hi");
    }

    #[test]
    fn project_commit_detail_caps_file_patches() {
        let raw = json!({
            "sha": "deadbeef",
            "commit": {"message": "fix", "author": {"name": "Octo"}, "committer": {"name": "Octo"}},
            "stats": {"additions": 5, "deletions": 1, "total": 6},
            "files": [
                {"filename": "a.rs", "status": "modified", "patch": "p".repeat(50)},
                {"filename": "b.rs", "status": "added", "patch": "small"},
            ],
        });
        let c = project_commit_detail(&raw, 10);
        assert_eq!(c["sha"], "deadbeef");
        assert_eq!(c["message"], "fix");
        assert_eq!(c["files_count"], 2);
        assert_eq!(c["files"][0]["patch_truncated"], true);
        assert_eq!(c["files"][1]["patch"], "small");
    }
}

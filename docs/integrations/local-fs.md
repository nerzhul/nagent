# Local filesystem analysis (`local_fs`)

The `local_fs` agent family (plan 1795894436141 residual §2) lets
the chat agent analyse a **local checkout** of a project directly
on the server's disk — no need to upload files one by one through
the Documents flow (which stays the fallback for files outside the
allowed roots).

## Wire surface

| Tool | Kind | Confirmation | Args | Feature |
| --- | --- | --- | --- | --- |
| `local_list_files` | read | confirm (inline card) | `root`, `glob?` | `local-fs-agent` |
| `local_read_file` | read | confirm (inline card) | `root`, `path`, `start_line?`, `max_lines?` | `local-fs-agent` |
| `local_find` | read | confirm (inline card) | `root`, `pattern`, `max?` | `local-fs-agent` |
| `local_grep` | read | confirm (inline card) | `root`, `pattern`, `glob?`, `max_matches?`, `context?` | `local-fs-agent` |
| `local_write_file` | write | confirm (inline card, content preview) | `root`, `path`, `content`, `overwrite?` | `local-write-agent` (in `all-agents`) |
| `local_edit_file` | write | confirm (inline card, old/new preview) | `root`, `path`, `old_string`, `new_string`, `replace_all?` | `local-write-agent` (in `all-agents`) |
| `local_delete_file` | write | confirm (inline card) | `root`, `path` | `local-write-agent` (in `all-agents`) |

The read tools only `read_dir` / `metadata` / `open`+`read`. The
write tools (`local-write-agent` cargo feature, **not** part of
`all-agents` — operator opt-in like `local-exec-agent`) add
`write`+`rename` through the same sandbox; there is no shell and
no delete. Writes are atomic (temp file in the same directory +
`rename`, preserving the original permissions on overwrite), capped
at `max_write_bytes`, refused on binary extensions, and
`local_write_file` only replaces an existing file when
`overwrite: true` is passed explicitly.

Every call triggers the inline approval card (it touches the user's
disk); the session-wide override applies. Read output is wrapped in
the untrusted-input fence, because a file in a cloned repo can carry
prompt-injection content. Write results are metadata-only envelopes
(path, sizes, replacement count — never file contents) and are not
fenced.

## The sandbox (security model)

The tools can **never read outside the configured roots**:

1. `root` is a RELATIVE path resolved against the active sandbox root
   (without a sandbox: against the operator-configured `allowed_roots`,
   exactly one match required). Absolute paths are refused — they would
   leak server-side layout into tool calls and UI cards. The resolved
   path is canonicalised and must stay inside the allowed roots.
2. `path` is validated lexically first: absolute paths, `..`
   components and control characters are rejected before any
   filesystem access.
3. With `follow_symlinks = false` (default), every path component
   is checked with `symlink_metadata` and any symlink is refused —
   even one whose target stays inside the root.
4. The joined path is canonicalised and must `starts_with` the
   canonical root (`Path::starts_with` is component-wise, so
   `/srv/root2` does not match `/srv/root`). A path that escapes
   after canonicalisation — e.g. a symlink planted inside the root
   pointing to `/etc` — is refused with `SandboxDenied`, even when
   `follow_symlinks = true`.

Write targets that do not exist yet go through
`FsSandbox::resolve_new_target` instead: the canonical check anchors
on the deepest *existing* ancestor (so new nested paths work), the
anchor must stay inside the root, and the final component must never
be a symlink — a write never goes through a symlink, even one
pointing inside the root.

Error strings never contain file contents — only the caller-supplied
path and metadata (sizes). Binary extensions (images, archives,
`.so`, `.exe`, databases, …) are on a skip list: listings count
them under `skipped_binary`, and `local_read_file` refuses them.

## Configuration

### `[agents.local_fs]` (operator, optional)

```toml
[agents.local_fs]
allowed_roots   = ["/srv/repos", "/home/alice/projects"]  # empty = feature disabled
max_file_bytes  = 262_144     # 256 KiB cap on one file's content
max_total_bytes = 2_097_152   # 2 MiB cap per call
max_files       = 500         # cap on one listing's entries
follow_symlinks = false       # refuse any symlinked path component
max_write_bytes = 262_144     # 256 KiB cap on one write/edit (local-write-agent)
skip_dirs       = []          # extra dir names/globs the walkers always skip
detect_project_dirs = true    # skip target/ under a Cargo.toml, node_modules/ under a package.json, .gitignore patterns
```

Env equivalents (`env > TOML > default`):

| TOML field                    | Env var                  |
| ---                           | ---                      |
| `agents.local_fs.allowed_roots` | `LOCAL_FS_ALLOWED_ROOTS` (comma-separated) |
| `agents.local_fs.max_file_bytes` | `LOCAL_FS_MAX_FILE_BYTES` |
| `agents.local_fs.max_total_bytes` | `LOCAL_FS_MAX_TOTAL_BYTES` |
| `agents.local_fs.max_files`   | `LOCAL_FS_MAX_FILES`     |
| `agents.local_fs.follow_symlinks` | `LOCAL_FS_FOLLOW_SYMLINKS` |
| `agents.local_fs.max_write_bytes` | `LOCAL_FS_MAX_WRITE_BYTES` |
| `agents.local_fs.skip_dirs`   | `LOCAL_FS_SKIP_DIRS` (comma-separated) |
| `agents.local_fs.detect_project_dirs` | `LOCAL_FS_DETECT_PROJECT_DIRS` |

The read tools are compiled in with the `local-fs-agent` cargo
feature (part of `all-agents`); the write tools need the
`local-write-agent` feature on top (also part of `all-agents`). All
of them are only registered when
`allowed_roots` is non-empty — an empty list disables the feature
(the descriptor table refuses to register the tools, so the LLM
never sees them) **unless `[sandboxes].enabled` is true**: the tools
then register for sandbox-only use, and the per-call enabled check
runs on the extended sandbox (operator `allowed_roots` ∪ the active
dev sandbox root), so a sandbox path never needs to be listed in
`allowed_roots`. See `docs/integrations/sandboxes.md`.

## Behaviour notes

- **Listing** — `local_list_files` walks the root recursively (depth
  cap 16), applies the optional `glob`
  (`*`/`?` stay in one segment, `**` crosses segments, `[abc]` is a
  char class), sorts by path and caps at `max_files` entries with a
  `truncated` flag. Directories are always descended into so a glob
  like `**/*.rs` still matches files inside them. The walk skips
  `.git` always, plus — when `detect_project_dirs` is on (default) —
  the build/dependency dirs of detected projects (`target/` under a
  `Cargo.toml`, `node_modules/` under a `package.json`,
  `__pycache__`/`.venv` under Python markers) and the slash-less
  `.gitignore` directory patterns found along the way, plus any
  operator `skip_dirs`. Skipped entries are counted under
  `skipped_entries`. The skip applies to walking only: an explicit
  `path` under `target/` passed to `local_read_file` is still
  readable. `local_find` (basename glob, mtime-sorted) and
  `local_grep` (literal content search) share the same walker.
- **Reading** — `local_read_file` returns the content as lossy
  UTF-8 capped at `min(max_file_bytes, max_total_bytes)`, with
  `size_bytes` / `returned_bytes` / `truncated` in the envelope. A
  file over the cap is an error naming only its size — never its
  contents — unless you pass `start_line` / `max_lines`: the tool then
  returns only that 1-based line window (the byte cap applies to the
  window, not the whole file), with `returned_lines` and `total_lines`
  (null when the file was larger than the scanned prefix).
- **Searching** — `local_grep` matches a LITERAL substring (no regex)
  and returns `path` / `line` / `text` per match; `context: N` adds N
  lines around each match, merged into blocks like `rg -C N`
  (`context_lines: [{line, text, is_match}]`).
- **Writing** — `local_write_file` creates the file (parent
  directories included) or refuses an existing one unless
  `overwrite: true`; the content is capped at `max_write_bytes` and
  the write is atomic. `local_edit_file` requires `old_string` to
  occur in the file — uniquely, unless `replace_all: true` — and
  aborts before writing if the result would exceed
  `max_write_bytes`. Both return `{path, size_bytes, …}` envelopes
  with no content.
- The `root` argument shown to the LLM in the tool schema is the
  list of canonical allowed roots, so the model knows what exists
  without a discovery call.

## See also

- `examples/local-fs.toml` — copy-paste config block.
- `docs/architecture.md` §2.4 — agent table entry.
- `crates/nagent-agents/src/agents/local_fs/sandbox.rs` — the
  confinement code (four layers) and its unit tests.

# Local filesystem analysis (`local_fs`)

The `local_fs` agent family (plan 1795894436141 residual §2) lets
the chat agent analyse a **local checkout** of a project directly
on the server's disk — no need to upload files one by one through
the Documents flow (which stays the fallback for files outside the
allowed roots).

## Wire surface

| Tool | Kind | Confirmation | Args |
| --- | --- | --- | --- |
| `local_list_files` | read | confirm (inline card) | `root`, `glob?` |
| `local_read_file` | read | confirm (inline card) | `root`, `path` |

Both tools are **read-only**: they only `read_dir` / `metadata` /
`open`+`read`. There is deliberately no shell, no write, no delete.

Every call triggers the inline approval card (it reads the user's
disk); the "Toujours pour cette session" override applies. Tool
output is wrapped in the untrusted-input fence, because a file in
a cloned repo can carry prompt-injection content.

## The sandbox (security model)

The tools can **never read outside the configured roots**:

1. `root` must canonicalise to exactly one of the
   operator-configured `allowed_roots` — anything else is refused.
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
```

Env equivalents (`env > TOML > default`):

| TOML field                    | Env var                  |
| ---                           | ---                      |
| `agents.local_fs.allowed_roots` | `LOCAL_FS_ALLOWED_ROOTS` (comma-separated) |
| `agents.local_fs.max_file_bytes` | `LOCAL_FS_MAX_FILE_BYTES` |
| `agents.local_fs.max_total_bytes` | `LOCAL_FS_MAX_TOTAL_BYTES` |
| `agents.local_fs.max_files`   | `LOCAL_FS_MAX_FILES`     |
| `agents.local_fs.follow_symlinks` | `LOCAL_FS_FOLLOW_SYMLINKS` |

The agents are compiled in with the `local-fs-agent` cargo feature
(part of `all-agents`) and are only registered when
`allowed_roots` is non-empty — an empty list disables the feature
(the descriptor table refuses to register the tools, so the LLM
never sees them).

## Behaviour notes

- **Listing** — `local_list_files` walks the root recursively (depth
  cap 16), skips `.git`, applies the optional `glob`
  (`*`/`?` stay in one segment, `**` crosses segments, `[abc]` is a
  char class), sorts by path and caps at `max_files` entries with a
  `truncated` flag. Directories are always descended into so a glob
  like `**/*.rs` still matches files inside them.
- **Reading** — `local_read_file` returns the content as lossy
  UTF-8 capped at `min(max_file_bytes, max_total_bytes)`, with
  `size_bytes` / `returned_bytes` / `truncated` in the envelope. A
  file over the cap is an error naming only its size — never its
  contents.
- The `root` argument shown to the LLM in the tool schema is the
  list of canonical allowed roots, so the model knows what exists
  without a discovery call.

## See also

- `examples/local-fs.toml` — copy-paste config block.
- `docs/architecture.md` §2.4 — agent table entry.
- `crates/nagent-agents/src/agents/local_fs/sandbox.rs` — the
  confinement code (four layers) and its unit tests.

-- 0033_project_maps.up.sql — cached per-project-root project maps
-- (plan 1797854520000 phase 2, H2). One row per (user_id, canonical
-- project_root), where a project root is one clone
-- `<sandbox_root>/git/<dest>` or any containment-checked subdir of a
-- sandbox. `map` is the full detected ProjectMap JSON (ecosystem +
-- suggested commands, with `not_allowed` flags for commands outside
-- the exec allowlist); `manifests` is the fingerprint list
-- (path/sha256/mtime) used to invalidate the cache when a manifest
-- changes. Detection never widens the exec allowlist — suggestions
-- only. Paths stored here are the user's own sandbox paths, never
-- logged, never visible cross-user (every read is for_user-scoped).
-- Rows are dropped when their sandbox is deleted (root-prefix sweep).
--
-- Reversed by 0033_project_maps.down.sql; keep the two siblings in
-- sync (sqlx 0.8.6 pairs them via the `<version>_<name>.up.sql` /
-- `<version>_<name>.down.sql` filename convention).

CREATE TABLE IF NOT EXISTS project_maps (
    id              TEXT        NOT NULL PRIMARY KEY,
    user_id       TEXT        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    project_root  TEXT        NOT NULL,
    repo          TEXT,
    ecosystem     TEXT        NOT NULL,
    map           TEXT        NOT NULL,
    manifests     TEXT        NOT NULL,
    detected_at   TEXT        NOT NULL DEFAULT (to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.FF3"Z"')),
    expires_at    TEXT        NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS project_maps_user_root_idx
    ON project_maps (user_id, project_root);

CREATE INDEX IF NOT EXISTS project_maps_user_idx
    ON project_maps (user_id);

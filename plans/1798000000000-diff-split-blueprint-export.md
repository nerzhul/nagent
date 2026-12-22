# Plan — U8 diff side-by-side view + S3 blueprint export/import

> Status: proposed 2026-12-22. Plan ID `1798000000000-diff-split-blueprint-export`.
> Self-contained: execute top-to-bottom. Every path, line number, code snippet is exact.
> Target: implementable by a mid-tier LLM with careful reading. Two independent features:
> **Part A (U8)** is frontend-only. **Part B (S3)** is backend + frontend. They can land
> in separate commits.
>
> Reference: consolidated plan `1797281405596` §2.2 (S3) and §2.3 (U8).

---

## Part A — U8: Diff side-by-side view (frontend-only)

### A.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/sandboxes-view.js` | 1749 | `diffLineClass` (608), `buildDiffCounts` (612), `buildDiffMeta` (622), `renderDiffBody` (630), `openDiffDrawer` (939), `makeDrawer` (874) |
| `crates/nagent-server/src/static/style.css` | 11094 | `.sandbox-diff-*` rules at 10418–10600, `.diff-add`/`.diff-del` at 9339–9347 |
| `crates/nagent-server/src/sandboxes/diff.rs` | 452 | `DiffLine{prefix,text}` (22), `DiffHunk{header,lines}` (29), `DiffFile{path,status,added,deleted,hunks}` (35) |

The diff drawer renders a **unified** view: each line is a `<span class="sandbox-diff-line diff-add|diff-del|diff-ctx">`
with `prefix + text` as content. The JSON payload from `GET …/diff?format=json` carries
`files[].hunks[].lines[]` where each line has `prefix` (`' '`, `'+'`, `'-'`) and `text`.

**Goal**: add a "Unified / Split" toggle button in the diff drawer header. Split view
renders two side-by-side columns (old left, new right) with per-line alignment:
- `' '` (context) line → appears in BOTH columns
- `'-'` (deletion) line → appears ONLY in the LEFT column
- `'+'` (addition) line → appears ONLY in the RIGHT column

The split rendering is a pure frontend transformation of the existing JSON payload.
No backend change. No new HTTP endpoint.

### A.1 Step 1 — Add the split-render helper functions in `sandboxes-view.js`

Insert these functions **after** `diffLineClass` (after line 610, before `buildDiffCounts` at line 612):

```javascript
function buildSplitRows(hunk) {
  const rows = [];
  let pendingDels = [];
  for (const l of hunk.lines || []) {
    if (l.prefix === "-") {
      pendingDels.push(l.text);
    } else if (l.prefix === "+") {
      if (pendingDels.length > 0) {
        rows.push({ left: pendingDels.shift(), right: l.text, kind: "change" });
      } else {
        rows.push({ left: null, right: l.text, kind: "add" });
      }
    } else {
      while (pendingDels.length > 0) {
        rows.push({ left: pendingDels.shift(), right: null, kind: "del" });
      }
      rows.push({ left: l.text, right: l.text, kind: "ctx" });
    }
  }
  while (pendingDels.length > 0) {
    rows.push({ left: pendingDels.shift(), right: null, kind: "del" });
  }
  return rows;
}

function renderSplitHunks(file) {
  const container = document.createElement("div");
  container.className = "sandbox-diff-split";
  for (const h of file.hunks || []) {
    const hHeader = document.createElement("div");
    hHeader.className = "sandbox-diff-hunk-header";
    hHeader.textContent = h.header;
    container.appendChild(hHeader);
    const table = document.createElement("div");
    table.className = "sandbox-diff-split-table";
    for (const row of buildSplitRows(h)) {
      const rowEl = document.createElement("div");
      rowEl.className = "sandbox-diff-split-row";
      const left = document.createElement("span");
      left.className = "sandbox-diff-split-cell sandbox-diff-split-left";
      if (row.left !== null) {
        left.textContent = row.left;
        if (row.kind === "del" || row.kind === "change") left.classList.add("diff-del-bg");
      } else {
        left.classList.add("sandbox-diff-split-empty");
      }
      const right = document.createElement("span");
      right.className = "sandbox-diff-split-cell sandbox-diff-split-right";
      if (row.right !== null) {
        right.textContent = row.right;
        if (row.kind === "add" || row.kind === "change") right.classList.add("diff-add-bg");
      } else {
        right.classList.add("sandbox-diff-split-empty");
      }
      rowEl.append(left, right);
      table.appendChild(rowEl);
    }
    container.appendChild(table);
  }
  return container;
}
```

### A.2 Step 2 — Add a view-mode toggle in `renderDiffBody`

In `renderDiffBody` (line 630), after the `header.appendChild(stats);` line (line 639),
insert a view-toggle button **before** the `dlBtn` creation (line 641):

Find this exact code (lines 639-648):
```javascript
  header.appendChild(stats);
  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "ghost";
  dlBtn.textContent = "Download patch";
  dlBtn.addEventListener("click", download);
  header.appendChild(dlBtn);
```

Replace with:
```javascript
  header.appendChild(stats);
  let viewMode = "unified";
  const toggleBtn = document.createElement("button");
  toggleBtn.type = "button";
  toggleBtn.className = "ghost";
  toggleBtn.textContent = "Split view";
  toggleBtn.title = "Toggle unified / side-by-side diff";
  header.appendChild(toggleBtn);
  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "ghost";
  dlBtn.textContent = "Download patch";
  dlBtn.addEventListener("click", download);
  header.appendChild(dlBtn);
```

Then, in the same `renderDiffBody` function, find the file-loop body (lines 653-690)
where each file's hunks are rendered into a `<pre class="sandbox-diff-hunks">`.
The current code is:

```javascript
    const pre = document.createElement("pre");
    pre.className = "sandbox-diff-hunks";
    for (const h of f.hunks || []) {
      const hSpan = document.createElement("span");
      hSpan.className = "sandbox-diff-hunk-header";
      hSpan.textContent = h.header;
      pre.appendChild(hSpan);
      for (const l of h.lines || []) {
        const lSpan = document.createElement("span");
        lSpan.className = `sandbox-diff-line ${diffLineClass(l.prefix)}`;
        lSpan.textContent = `${l.prefix}${l.text}`;
        pre.appendChild(lSpan);
      }
    }
    fileDiv.appendChild(pre);
```

Replace with a function that can render either mode, and store both renderers
so the toggle can re-render without refetching:

```javascript
    const unifiedPre = document.createElement("pre");
    unifiedPre.className = "sandbox-diff-hunks";
    for (const h of f.hunks || []) {
      const hSpan = document.createElement("span");
      hSpan.className = "sandbox-diff-hunk-header";
      hSpan.textContent = h.header;
      unifiedPre.appendChild(hSpan);
      for (const l of h.lines || []) {
        const lSpan = document.createElement("span");
        lSpan.className = `sandbox-diff-line ${diffLineClass(l.prefix)}`;
        lSpan.textContent = `${l.prefix}${l.text}`;
        unifiedPre.appendChild(lSpan);
      }
    }
    const splitDiv = renderSplitHunks(f);
    splitDiv.style.display = "none";
    fileDiv.appendChild(unifiedPre);
    fileDiv.appendChild(splitDiv);
    toggleBtn.addEventListener("click", () => {
      viewMode = viewMode === "unified" ? "split" : "unified";
      toggleBtn.textContent = viewMode === "unified" ? "Split view" : "Unified view";
      for (const fd of host.querySelectorAll(".sandbox-diff-file")) {
        const u = fd.querySelector(".sandbox-diff-hunks");
        const s = fd.querySelector(".sandbox-diff-split");
        if (u) u.style.display = viewMode === "unified" ? "" : "none";
        if (s) s.style.display = viewMode === "split" ? "" : "none";
      }
    });
```

### A.3 Step 3 — Add CSS for the split view

Append these rules at the **end** of `crates/nagent-server/src/static/style.css`
(after line 11094):

```css
.sandbox-diff-split { font-family: var(--font-mono); font-size: 0.75rem; line-height: 1.35; background: var(--code-bg); overflow-x: auto; }
.sandbox-diff-split-table { display: table; width: 100%; border-collapse: collapse; }
.sandbox-diff-split-row { display: table-row; }
.sandbox-diff-split-cell { display: table-cell; width: 50%; padding: 0 0.5rem; white-space: pre-wrap; word-break: break-all; vertical-align: top; }
.sandbox-diff-split-left { border-right: 1px solid var(--border); }
.sandbox-diff-split-empty { background: var(--bg-elev); }
.diff-del-bg { background: color-mix(in srgb, var(--error) 12%, transparent); }
.diff-add-bg { background: color-mix(in srgb, var(--ok) 12%, transparent); }
```

### A.4 Step 4 — Tests

Add these test cases to `crates/nagent-server/tests/static_assets.rs`.
Find the test `index_html_mounts_shortcuts_modal` (line 1729) and add a new test
**after** it:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandboxes_view_has_split_diff_toggle() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("buildSplitRows"),
        "sandboxes-view.js is missing buildSplitRows — the split diff renderer was not added."
    );
    assert!(
        js.contains("renderSplitHunks"),
        "sandboxes-view.js is missing renderSplitHunks — the split diff renderer was not added."
    );
    assert!(
        js.contains("Split view"),
        "sandboxes-view.js is missing the Split view toggle button."
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains("sandbox-diff-split"),
        "style.css is missing .sandbox-diff-split rules."
    );
}
```

### A.5 Step 5 — Build + verify

```bash
cargo fmt
cargo build --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: zero warnings"
cargo clippy --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: clippy clean"
cargo test -p nagent-server --test static_assets sandboxes_view_has_split_diff_toggle 2>&1
cargo audit
```

Manual verification:
1. Open Sandboxes tab → click "Diff" on any repo with changes
2. Click "Split view" button in the diff drawer header
3. Verify: deletions appear only on the left (red background), additions only on the right (green background), context lines appear on both sides
4. Click "Unified view" to toggle back
5. Verify the collapse/expand per-file still works in both modes

---

## Part B — S3: Blueprint export/import

### B.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/blueprints/routes.rs` | 2796 | `BlueprintBody` (99), `validate_blueprint_body` (114), `blueprint_to_json` (199), `list_blueprints_handler` (216), `create_blueprint_handler` (230), `get_blueprint_handler` (263), `duplicate_blueprint_handler` (360), `build_blueprints_router` (2722), `record_audit` (2328), `is_valid_name` (48), `parse_and_validate_graph` (78) |
| `crates/nagent-server/src/static/blueprints-view.js` | 257 | `BlueprintsView` component, `createBlueprint`, `deleteBlueprint`, `installTemplate`, `openEditor` |
| `crates/nagent-server/src/static/index.html` | 2667 | `#bp-list-view` (1168), `#bp-import-menu` (1172), `#bp-editor-view` (1235), `#bp-dup-btn` (1241) |
| `crates/nagent-server/tests/blueprints_e2e.rs` | — | E2E test patterns: `temp_store`, `boot`, `Harness` |

**Goal**: two new HTTP endpoints + two UI buttons.
- `GET /api/blueprints/{name}/export` → portable JSON (name, description, graph, skills). No `id`, no `created_at`, no `updated_at`, no `position`.
- `POST /api/blueprints/import` → creates a blueprint from the exported JSON shape. Validates through the existing `validate_blueprint_body` path. Returns 409 if the name already exists.

### B.1 Step 1 — Backend: add the export handler

In `crates/nagent-server/src/blueprints/routes.rs`, insert this handler
**after** `get_blueprint_handler` (after line 285, before `update_blueprint_handler` at line 289):

```rust
pub async fn export_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<NamePath>,
) -> Result<Response, AuthError> {
    let store = auth_store(&state)?;
    let row = store
        .for_user(user.id)
        .blueprints()
        .get(path.name.trim())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let graph: Value = serde_json::from_str(&row.graph).unwrap_or(json!({}));
    let skills: Option<Value> = row
        .skills
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let body = json!({
        "name": row.name,
        "description": row.description,
        "graph": graph,
        "skills": skills,
    });
    record_audit(&store, user.id, "blueprint_export_ok");
    Ok(Json(body).into_response())
}
```

### B.2 Step 2 — Backend: add the import handler

Insert this handler **after** `export_blueprint_handler` (after the code above,
before `update_blueprint_handler`):

```rust
pub async fn import_blueprint_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<BlueprintBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let bp = blueprints_state(&state)?;
    let store = auth_store(&state)?;
    let req = validate_blueprint_body(bp, &store, user.id, &body).await?;
    let created = store
        .for_user(user.id)
        .blueprints()
        .create(req)
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "blueprint_import_ok");
    Ok((StatusCode::CREATED, Json(blueprint_to_json(&created))).into_response())
}
```

### B.3 Step 3 — Backend: register the routes

In `build_blueprints_router` (line 2722), find this block (lines 2735-2744):

```rust
        .route(
            "/api/blueprints/{name}",
            get(get_blueprint_handler)
                .put(update_blueprint_handler)
                .delete(delete_blueprint_handler),
        )
        .route(
            "/api/blueprints/{name}/duplicate",
            post(duplicate_blueprint_handler),
        )
```

Replace with:

```rust
        .route(
            "/api/blueprints/{name}",
            get(get_blueprint_handler)
                .put(update_blueprint_handler)
                .delete(delete_blueprint_handler),
        )
        .route(
            "/api/blueprints/{name}/export",
            get(export_blueprint_handler),
        )
        .route(
            "/api/blueprints/import",
            post(import_blueprint_handler),
        )
        .route(
            "/api/blueprints/{name}/duplicate",
            post(duplicate_blueprint_handler),
        )
```

### B.4 Step 4 — Frontend: add Export button in the editor header

In `crates/nagent-server/src/static/index.html`, find the editor header (line 1235-1243):

```html
      <header class="bp-editor-header">
        <button id="bp-back" type="button" class="ghost">&larr; All blueprints</button>
        <select id="bp-select" aria-label="Blueprint"></select>
        <span id="bp-editor-title" class="bp-editor-title">{{ bpTitle }}</span>
        <span class="bp-editor-spacer"></span>
        <button id="bp-run-btn" type="button" class="primary">Run</button>
        <button id="bp-dup-btn" type="button" class="ghost">Duplicate</button>
        <button id="bp-save-btn" type="button" class="primary">Save</button>
        <button id="bp-del-btn" type="button" class="ghost danger">Delete</button>
      </header>
```

Add an Export button **after** the Duplicate button (after line 1241):

```html
        <button id="bp-export-btn" type="button" class="ghost">Export</button>
```

### B.5 Step 5 — Frontend: add Import button in the list header

In `crates/nagent-server/src/static/index.html`, find the `#bp-list-view` header
(line 1168-1187). After the `</details>` tag that closes `#bp-import-menu` (line 1187),
add a file-input based import button:

```html
          <button id="bp-import-file-btn" type="button" class="ghost" title="Import a blueprint from a JSON file">Import file</button>
          <input id="bp-import-file-input" type="file" accept=".json,application/json" hidden>
```

### B.6 Step 6 — Frontend: wire the Export button in `blueprints-view.js`

In `crates/nagent-server/src/static/blueprints-view.js`, find the `mountBlueprintsView`
function (near line 240). After the `select` wiring block (after the `if (select && !select.__bpWired)` block),
add:

```javascript
  const exportBtn = document.getElementById("bp-export-btn");
  if (exportBtn && !exportBtn.__bpWired) {
    exportBtn.__bpWired = true;
    exportBtn.addEventListener("click", async () => {
      const name = document.getElementById("bp-select")?.value;
      if (!name) return;
      try {
        const data = await apiFetch(`/api/blueprints/${encodeURIComponent(name)}/export`);
        const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `${name}.blueprint.json`;
        a.click();
        URL.revokeObjectURL(url);
      } catch (err) {
        setStatus(`Export failed: ${err.message}`, "error");
      }
    });
  }
```

### B.7 Step 7 — Frontend: wire the Import button in `blueprints-view.js`

In the same `mountBlueprintsView` function, after the export wiring above, add:

```javascript
  const importBtn = document.getElementById("bp-import-file-btn");
  const importInput = document.getElementById("bp-import-file-input");
  if (importBtn && importInput && !importBtn.__bpWired) {
    importBtn.__bpWired = true;
    importBtn.addEventListener("click", () => importInput.click());
    importInput.addEventListener("change", async () => {
      const file = importInput.files?.[0];
      if (!file) return;
      importInput.value = "";
      try {
        const text = await file.text();
        const body = JSON.parse(text);
        await apiFetch("/api/blueprints/import", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        await loadList(true);
        document.dispatchEvent(new CustomEvent("blueprints-changed"));
        setStatus(`Imported ${body.name || file.name}.`, "ok");
      } catch (err) {
        setStatus(
          err.status === 409
            ? `A blueprint named ${err.message || "that name"} already exists.`
            : `Import failed: ${err.message}`,
          "error",
        );
      }
    });
  }
```

Note: `setStatus` and `loadList` are already in scope inside `setup()` — but
`mountBlueprintsView` is outside `setup()`. The simplest approach: move the
import/export wiring **inside** `setup()` where `setStatus` and `loadList` are
accessible, using `onMounted` from Vue. Alternatively, expose them through the
`impl` object. The recommended approach: add the wiring inside `setup()` using
Vue's `onMounted` lifecycle hook. Add this import at the top of the file:

```javascript
import { reactive, ref, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
```

Then inside `setup()`, after the `impl = { ... }` assignment, add:

```javascript
    onMounted(() => {
      const exportBtn = document.getElementById("bp-export-btn");
      if (exportBtn && !exportBtn.__bpWired) {
        exportBtn.__bpWired = true;
        exportBtn.addEventListener("click", async () => {
          const name = currentName;
          if (!name) return;
          try {
            const data = await apiFetch(`/api/blueprints/${encodeURIComponent(name)}/export`);
            const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
            const url = URL.createObjectURL(blob);
            const a = document.createElement("a");
            a.href = url;
            a.download = `${name}.blueprint.json`;
            a.click();
            URL.revokeObjectURL(url);
            setStatus(`Exported ${name}.`, "ok");
          } catch (err) {
            setStatus(`Export failed: ${err.message}`, "error");
          }
        });
      }
      const importBtn = document.getElementById("bp-import-file-btn");
      const importInput = document.getElementById("bp-import-file-input");
      if (importBtn && importInput && !importBtn.__bpWired) {
        importBtn.__bpWired = true;
        importBtn.addEventListener("click", () => importInput.click());
        importInput.addEventListener("change", async () => {
          const file = importInput.files?.[0];
          if (!file) return;
          importInput.value = "";
          try {
            const text = await file.text();
            const body = JSON.parse(text);
            await apiFetch("/api/blueprints/import", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(body),
            });
            await loadList(true);
            document.dispatchEvent(new CustomEvent("blueprints-changed"));
            setStatus(`Imported ${body.name || file.name}.`, "ok");
          } catch (err) {
            setStatus(
              err.status === 409
                ? "A blueprint with that name already exists — rename the file or delete the existing blueprint."
                : `Import failed: ${err.message}`,
              "error",
            );
          }
        });
      }
    });
```

### B.8 Step 7b — IMPORTANT: `apiFetch` CSRF header

The `apiFetch` helper in `blueprints-view.js` is `(path, options) => api.request(path, options)`.
Check that `api.request` (from `vue-support.js`) automatically includes the CSRF header
for POST requests. If it does not, the import POST will fail with 403. In that case,
pass the CSRF header explicitly:

```javascript
        const headers = { "Content-Type": "application/json" };
        const csrf = window.nagentAuth?.csrfHeaders?.();
        if (csrf) Object.assign(headers, csrf);
        await apiFetch("/api/blueprints/import", {
          method: "POST",
          headers,
          body: JSON.stringify(body),
        });
```

### B.9 Step 8 — E2E tests

Add these tests to `crates/nagent-server/tests/blueprints_e2e.rs`.
Find the last test in the file and append:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blueprint_export_returns_portable_json() {
    let (h, _store, _uid) = boot("bp_export").await;
    // Create a blueprint first.
    let create_body = serde_json::json!({
        "name": "export-test",
        "description": "test blueprint for export",
        "graph": { "version": 1, "nodes": [], "edges": [] },
    });
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::post("/api/blueprints")
                .header("authorization", &h.bearer)
                .header("content-type", "application/json")
                .header("x-csrf-token", "test")
                .body(Body::from(serde_json::to_string(&create_body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Export it.
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::get("/api/blueprints/export-test/export")
                .header("authorization", &h.bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["name"], "export-test");
    assert_eq!(body["description"], "test blueprint for export");
    assert!(body["graph"].is_object());
    // Portable format: no server-side fields.
    assert!(body.get("id").is_none(), "export must not carry the internal id");
    assert!(body.get("created_at").is_none(), "export must not carry created_at");
    assert!(body.get("updated_at").is_none(), "export must not carry updated_at");
    assert!(body.get("position").is_none(), "export must not carry position");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blueprint_import_creates_from_exported_json() {
    let (h, _store, _uid) = boot("bp_import").await;
    let import_body = serde_json::json!({
        "name": "imported-bp",
        "description": "imported from file",
        "graph": { "version": 1, "nodes": [], "edges": [] },
    });
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::post("/api/blueprints/import")
                .header("authorization", &h.bearer)
                .header("content-type", "application/json")
                .header("x-csrf-token", "test")
                .body(Body::from(serde_json::to_string(&import_body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["name"], "imported-bp");

    // Importing the same name again → 409.
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::post("/api/blueprints/import")
                .header("authorization", &h.bearer)
                .header("content-type", "application/json")
                .header("x-csrf-token", "test")
                .body(Body::from(serde_json::to_string(&import_body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blueprint_export_cross_user_is_404() {
    let (h, store, _uid) = boot("bp_export_xuser").await;
    // Create a second user.
    let other_id = store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"hash"))
        .await
        .expect("create other user");
    let other_session = store
        .admin()
        .sessions
        .create(other_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create other session");
    let other_bearer = format!(
        "Bearer {}",
        other_session.plaintext_token.clone().expect("plaintext token")
    );

    // First user creates a blueprint.
    let create_body = serde_json::json!({
        "name": "private-bp",
        "description": "secret",
        "graph": { "version": 1, "nodes": [], "edges": [] },
    });
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::post("/api/blueprints")
                .header("authorization", &h.bearer)
                .header("content-type", "application/json")
                .header("x-csrf-token", "test")
                .body(Body::from(serde_json::to_string(&create_body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Second user tries to export it → 404.
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::get("/api/blueprints/private-bp/export")
                .header("authorization", &other_bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blueprint_import_validates_graph() {
    let (h, _store, _uid) = boot("bp_import_badgraph").await;
    let bad_body = serde_json::json!({
        "name": "bad-graph",
        "description": "invalid graph",
        "graph": { "version": 1, "nodes": "not-an-array", "edges": [] },
    });
    let resp = h.app
        .clone()
        .oneshot(
            HttpRequest::post("/api/blueprints/import")
                .header("authorization", &h.bearer)
                .header("content-type", "application/json")
                .header("x-csrf-token", "test")
                .body(Body::from(serde_json::to_string(&bad_body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
```

Note: check the existing test file for the exact CSRF header value used in tests
(`x-csrf-token: test` is a placeholder — look at how existing tests in
`blueprints_e2e.rs` pass CSRF and match that pattern exactly). The `oneshot`
pattern and `h.app.clone()` may also differ — copy the exact pattern from an
existing test in the same file.

### B.10 Step 9 — Static assets test

Add to `crates/nagent-server/tests/static_assets.rs` (after the U8 test from Part A):

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_blueprint_export_import_buttons() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"bp-export-btn\""),
        "index.html is missing #bp-export-btn in the blueprint editor header."
    );
    assert!(
        html.contains("id=\"bp-import-file-btn\""),
        "index.html is missing #bp-import-file-btn in the blueprint list header."
    );
    assert!(
        html.contains("id=\"bp-import-file-input\""),
        "index.html is missing #bp-import-file-input (hidden file input)."
    );
}
```

### B.11 Step 10 — Build + verify

```bash
cargo fmt
cargo build --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: zero warnings"
cargo clippy --all-targets 2>&1 | grep -E "^(error|warning)" && echo "FAIL" || echo "OK: clippy clean"
cargo test -p nagent-server --test blueprints_e2e 2>&1
cargo test -p nagent-server --test static_assets 2>&1
cargo audit
```

Manual verification:
1. Open Blueprints tab → open any blueprint in the editor
2. Click "Export" → a `.blueprint.json` file downloads
3. Go back to the list → click "Import file" → select the downloaded file
4. If the name clashes: error message. Rename the `name` field in the JSON and retry → success
5. Verify the imported blueprint appears in the list and opens correctly in the editor

---

## Part C — Documentation sync (AGENTS.md §5, same commit)

### C.1 `docs/architecture.md`

In the `mount_blueprints` bullet (§1.1), after the `POST …/duplicate` route mention,
add: `` `GET /api/blueprints/{name}/export` (portable JSON: name/description/graph/skills,
no internal id/timestamps) `` and `` `POST /api/blueprints/import` (create from exported
JSON, same validation as create) ``.

In the `mount_sandboxes` bullet, after the diff route mention, add:
"the diff drawer (run view + sandbox explorer) offers a Unified/Split toggle
(plan `1798000000000`) — split view is a frontend-only transformation of the
existing JSON diff payload".

### C.2 `docs/ui_features.md`

In the Blueprints tab section, add a bullet: "Export button in the editor header
downloads a portable `.blueprint.json` (name/description/graph/skills). Import file
button in the list header creates a blueprint from such a file (409 on name clash)."

In the Sandboxes section (diff drawer description), add: "Unified/Split toggle
switches between the unified diff and a side-by-side two-column view."

---

## Effort summary

| Part | Content | Effort | Depends on |
| --- | --- | --- | --- |
| A (U8) | Split diff view — frontend only | S | Nothing |
| B (S3) | Blueprint export/import — backend + frontend | S | Nothing |
| C | Doc sync | XS | A + B |

Parts A and B are fully independent and can land in separate commits.

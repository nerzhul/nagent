import { createApp, ref, watch } from "/static/vendor/vue/vue.esm-browser.prod.js";

// Reactive localStorage ref: reads once on creation (JSON round-trip
// when the default is not a string, raw string otherwise so legacy
// keys like `nagent.mode = "transcript"` or `"1"`/`"0"` keep their
// exact on-disk format), writes back on every change. All storage
// access is try/catch'd — private mode / disabled storage degrades
// to an in-memory ref instead of throwing.
export function useLocalStorage(key, defaultValue) {
  const isJson = typeof defaultValue !== "string";
  let initial = defaultValue;
  try {
    const raw = localStorage.getItem(key);
    if (raw !== null) {
      initial = isJson ? JSON.parse(raw) : raw;
    }
  } catch (_e) {
    initial = defaultValue;
  }
  const value = ref(initial);
  watch(value, (v) => {
    try {
      localStorage.setItem(key, isJson ? JSON.stringify(v) : String(v));
    } catch (_e) { /* storage unavailable: keep the in-memory value */ }
  });
  return value;
}

// One composable for the `setStatus(text, cls)` pattern duplicated in
// ~12 files: two refs plus a watcher that paints the element. `mode:
// "class"` (default) writes `className = "status " + cls` (app.js /
// audio.js shape); `mode: "data"` writes `dataset.state` instead
// (blueprint-editor.js / shortcut-stories.js shape). The element is
// re-queried on every write so the composable survives shell
// re-clones and Vue mounts replacing the node.
export function useStatus(elOrId, { mode = "class", initial = "", initialState = "" } = {}) {
  const text = ref(initial);
  const state = ref(initialState);
  watch([text, state], ([t, s]) => {
    const el = typeof elOrId === "string" ? document.getElementById(elOrId) : elOrId;
    if (!el) return;
    el.textContent = t;
    if (mode === "data") el.dataset.state = s || "";
    else el.className = "status " + (s || "");
  });
  function set(t, s) {
    text.value = t;
    state.value = s;
  }
  return { text, state, set };
}

export function mountApp(selector, rootComponent, props = {}) {
  const el = typeof selector === "string" ? document.querySelector(selector) : selector;
  if (!el) return null;
  if (el.__vue_app__) return el.__vue_app__;
  const app = createApp(rootComponent, props);
  app.mount(el);
  return app;
}

export function currentUser() {
  return window.nagentAuth?.getUser?.() || null;
}

export function isAuthenticated() {
  return currentUser() != null;
}

export function useApi() {
  async function request(path, { method = "GET", body, headers = {} } = {}) {
    const mutating = method !== "GET" && method !== "HEAD" && method !== "OPTIONS";
    const resp = await fetch(path, {
      method,
      credentials: "same-origin",
      cache: "no-store",
      headers: {
        ...(body !== undefined ? { "Content-Type": "application/json" } : {}),
        ...(mutating ? window.nagentAuth?.csrfHeaders?.() || {} : {}),
        ...headers,
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    if (!resp.ok) {
      const err = new Error(`request to ${path} failed (HTTP ${resp.status})`);
      err.status = resp.status;
      try {
        err.data = await resp.json();
      } catch (_) {}
      throw err;
    }
    if (resp.status === 204) return null;
    const ct = resp.headers.get("content-type") || "";
    return ct.includes("json") ? resp.json() : resp.text();
  }
  return {
    request,
    get: (path, opts = {}) => request(path, { ...opts, method: "GET" }),
    post: (path, body, opts = {}) => request(path, { ...opts, method: "POST", body }),
    put: (path, body, opts = {}) => request(path, { ...opts, method: "PUT", body }),
    patch: (path, body, opts = {}) => request(path, { ...opts, method: "PATCH", body }),
    del: (path, opts = {}) => request(path, { ...opts, method: "DELETE" }),
  };
}

export function fieldInputType(kind) {
  if (kind === "password") return "password";
  if (kind === "url") return "url";
  if (kind === "number") return "number";
  if (kind === "email") return "email";
  return "text";
}

export function savedSecretPlaceholder() {
  return "••• already saved — leave empty to keep";
}

export function readFormValues(formEl) {
  const out = {};
  if (!formEl) return out;
  for (const el of formEl.querySelectorAll("[data-key]")) {
    const key = el.dataset.key;
    if (el.type === "checkbox") {
      out[key] = el.checked ? "true" : "false";
    } else if (el.type === "password" && el.value === "") {
      continue;
    } else {
      out[key] = el.value;
    }
  }
  return out;
}

export function openModal(dialogEl) {
  if (!dialogEl) return;
  if (!dialogEl.open) dialogEl.showModal();
  const focusable = dialogEl.querySelector("input, select, textarea, button");
  focusable?.focus();
}

export function closeModal(dialogEl) {
  if (dialogEl?.open) dialogEl.close();
}

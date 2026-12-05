import {
  createApp,
  reactive,
  ref,
  computed,
  nextTick,
  onMounted,
  onUnmounted,
} from "/static/vendor/vue/vue.esm-browser.prod.js";

// Shared `<dialog>`-based modal: slots title/body/actions, `open`
// prop drives showModal()/close(), backdrop click and Esc emit
// `close`. Used by the settings export dialog (settings-export-view.js)
// and available to later phases (6c chat approval card, login).
export const Modal = {
  props: {
    open: { type: Boolean, default: false },
    dialogClass: { type: String, default: "" },
    labelledBy: { type: String, default: "" },
  },
  emits: ["close"],
  template: `
    <dialog ref="dlg" :class="dialogClass" :aria-labelledby="labelledBy || null"
            @cancel.prevent="$emit('close')" @click.self="$emit('close')">
      <form method="dialog" class="nagent-modal-form" @submit.prevent>
        <header class="nagent-modal-header">
          <h2 class="nagent-modal-title"><slot name="title" /></h2>
          <button type="button" class="nagent-modal-close" aria-label="Close"
                  @click="$emit('close')">×</button>
        </header>
        <div class="nagent-modal-body"><slot /></div>
        <div class="nagent-modal-actions"><slot name="actions" /></div>
      </form>
    </dialog>`,
  watch: {
    open: {
      immediate: true,
      handler(v) {
        const d = this.$refs.dlg;
        if (!d) return;
        if (v && !d.open) d.showModal();
        else if (!v && d.open) d.close();
      },
    },
  },
};

// ---- Shared HTML / markdown pipeline ---------------------------------------
//
// Single choke point for anything that reaches the DOM as HTML.
// `v-html` must only ever be fed through `sanitizeHtml` (DOMPurify);
// the `SafeHtml` / `Markdown` components below do exactly that.
// Also exposed as `window.nagentMarkdown` because classic (non-module)
// scripts like blueprint-run.js / shortcut-stories.js cannot import.

export function escapeHtml(text) {
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

const LATEX_CMD = /\\[a-zA-Z]+/;

// Rewrite `[ ... ]`-wrapped LaTeX into `\\[...\\]` so KaTeX has
// delimiters to match. The closing-`]` lookahead keeps real markdown
// links `[label](url)` intact; the single-line pass's lookbehind skips
// blocks already wrapped by the multi-line pass. Same rules as the
// historical chat.js implementation.
export function normalizeMathDelimiters(text) {
  text = text.replace(
    /\[\s*\n([\s\S]*?)\n\s*\](?!\s*\()/g,
    (m, inner) => (LATEX_CMD.test(inner) ? `\\[\n${inner}\n\\]` : m),
  );
  text = text.replace(
    /(?<!\\)\[(\s*\\[a-zA-Z][\s\S]*?)\](?!\s*\()/g,
    (_m, inner) => `\\[${inner}\\]`,
  );
  return text;
}

export function sanitizeHtml(html) {
  if (typeof window.DOMPurify?.sanitize === "function") {
    return window.DOMPurify.sanitize(String(html), { ADD_ATTR: ["target", "rel"] });
  }
  return escapeHtml(html);
}

// marked (gfm + breaks) → DOMPurify, the one pipeline every markdown
// surface must use. Vendor scripts missing → escaped plain text.
export function markdownToHtml(text) {
  if (!text) return "";
  const normalized = normalizeMathDelimiters(String(text));
  if (
    typeof window.marked?.parse === "function" &&
    typeof window.DOMPurify?.sanitize === "function"
  ) {
    const raw = window.marked.parse(normalized, { breaks: true, gfm: true });
    return window.DOMPurify.sanitize(raw, { ADD_ATTR: ["target", "rel"] });
  }
  return escapeHtml(normalized).replace(/\n/g, "<br>");
}

// Force every link inside `root` to open in a new tab. Runs AFTER
// sanitization on the live DOM so DOMPurify's URL checks are not
// bypassed for unsafe hrefs.
export function decorateSafeLinks(root) {
  for (const a of root.querySelectorAll("a[href]")) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
}

const KATEX_RENDER_OPTIONS = {
  delimiters: [
    { left: "$$", right: "$$", display: true },
    { left: "$", right: "$", display: false },
    { left: "\\\\(", right: "\\\\)", display: false },
    { left: "\\\\[", right: "\\\\]", display: true },
  ],
  throwOnError: false,
};

export function renderMathInDom(root) {
  if (typeof window.renderMathInElement !== "function" || !root) return;
  try {
    window.renderMathInElement(root, KATEX_RENDER_OPTIONS);
  } catch (e) {
    console.warn("KaTeX render failed:", e);
  }
}

// Renders a pre-sanitized HTML string via v-html — the ONLY sanctioned
// v-html path. `html` is sanitized in a computed, never trust the prop.
export const SafeHtml = {
  props: {
    html: { type: String, default: "" },
    tag: { type: String, default: "div" },
  },
  computed: {
    sanitized() {
      return sanitizeHtml(this.html);
    },
  },
  template: `<component :is="tag" v-html="sanitized"></component>`,
};

// Markdown source → sanitized HTML → optional KaTeX pass on the live
// DOM. Absorbs renderMarkdown/applyMarkdown/scheduleMarkdownRender in
// 6c; until then the imperative callers use `markdownToHtml` directly.
export const Markdown = {
  props: {
    source: { type: String, default: "" },
    tag: { type: String, default: "div" },
    math: { type: Boolean, default: true },
  },
  computed: {
    html() {
      return markdownToHtml(this.source);
    },
  },
  watch: {
    html: {
      immediate: true,
      handler() {
        nextTick(() => {
          if (this.math) renderMathInDom(this.$el);
          decorateSafeLinks(this.$el);
        });
      },
    },
  },
  template: `<component :is="tag" v-html="html"></component>`,
};

// Shared `<details class="download-menu">` dropdown: options as v-for,
// close-on-outside-click and close-after-pick handled once here.
// Mount it on a wrapper host (its template root is the <details> itself,
// so the rendered node carries `menuId`). Option clicks still bubble,
// so imperative delegated listeners on the details root keep working.
export const DropdownMenu = {
  props: {
    menuId: { type: String, default: "" },
    summary: { type: String, default: "Menu ▾" },
    items: { type: Array, default: () => [] },
    disabled: { type: Boolean, default: false },
  },
  emits: ["select"],
  template: `
    <details :id="menuId || null" ref="root" class="download-menu" :disabled="disabled || null">
      <summary class="download-menu-summary">{{ summary }}</summary>
      <ul class="download-menu-list" role="menu" @click="onPick">
        <li v-for="(it, i) in items" :key="i">
          <button type="button" role="menuitem"
                  :data-format="it.format ?? null" :data-value="it.value ?? null">{{ it.label }}</button>
        </li>
      </ul>
    </details>`,
  mounted() {
    this._outside = (e) => {
      const root = this.$refs.root;
      if (root?.open && !root.contains(e.target)) root.open = false;
    };
    document.addEventListener("click", this._outside);
  },
  beforeUnmount() {
    document.removeEventListener("click", this._outside);
  },
  methods: {
    onPick(e) {
      const btn = e.target.closest("button[data-format], button[data-value]");
      if (!btn) return;
      this.$emit("select", {
        format: btn.dataset.format ?? null,
        value: btn.dataset.value ?? null,
      });
      const root = this.$refs.root;
      if (root) root.open = false;
    },
  },
};

// Shared form field: label + control + hint + error, v-model capable.
// `type: "textarea"` renders a <textarea>; anything else is an <input>.
// All control attributes are declared props so they do NOT fall through
// onto the root <label>.
export const Field = {
  props: {
    label: { type: String, default: "" },
    labelClass: { type: String, default: "" },
    modelValue: { type: [String, Number], default: "" },
    type: { type: String, default: "text" },
    inputId: { type: String, default: "" },
    placeholder: { type: String, default: "" },
    hint: { type: String, default: "" },
    error: { type: String, default: "" },
    rows: { type: [Number, String], default: 2 },
    min: { type: [Number, String], default: undefined },
    max: { type: [Number, String], default: undefined },
    step: { type: [Number, String], default: undefined },
    required: { type: Boolean, default: false },
  },
  emits: ["update:modelValue"],
  template: `
    <label :class="labelClass || null">
      {{ label }}
      <textarea v-if="type === 'textarea'" :id="inputId || null" :rows="rows"
                :placeholder="placeholder || null" :required="required || null"
                :value="modelValue"
                @input="$emit('update:modelValue', $event.target.value)"></textarea>
      <input v-else :id="inputId || null" :type="type" :placeholder="placeholder || null"
             :required="required || null" :min="min" :max="max" :step="step"
             :value="modelValue"
             @input="$emit('update:modelValue', $event.target.value)" />
      <small v-if="hint">{{ hint }}</small>
      <p v-if="error" class="field-error" role="alert">{{ error }}</p>
    </label>`,
};

window.nagentMarkdown = {
  escapeHtml,
  normalizeMathDelimiters,
  sanitizeHtml,
  markdownToHtml,
  decorateSafeLinks,
  renderMathInDom,
};

let dialogApi = null;

const DialogHost = {
  template: `
    <dialog ref="dlg" class="confirm-dialog" @close="onClose" @click="onBackdrop">
      <p class="confirm-dialog-message">{{ st.message }}</p>
      <input v-if="st.mode === 'prompt'" ref="promptInput" class="confirm-dialog-input"
             type="text" autocomplete="off" :spellcheck="false" v-model="st.input"
             @keydown.enter.prevent="accept">
      <div class="confirm-dialog-actions">
        <button type="button" class="ghost" @click="cancel">Cancel</button>
        <button type="button" :class="st.mode === 'prompt' ? 'primary' : 'danger'"
                @click="accept">{{ st.confirmLabel }}</button>
      </div>
    </dialog>`,
  setup() {
    const dlg = ref(null);
    const promptInput = ref(null);
    const st = reactive({
      mode: "confirm",
      message: "",
      confirmLabel: "Confirm",
      input: "",
      ret: "",
      resolve: null,
    });
    function onClose() {
      const r = st.resolve;
      st.resolve = null;
      if (!r) return;
      if (st.mode === "prompt") r(st.ret === "ok" ? st.input : null);
      else r(st.ret === "confirm");
    }
    function onBackdrop(e) {
      if (e.target === dlg.value) cancel();
    }
    function cancel() {
      st.ret = "cancel";
      if (dlg.value && dlg.value.open) dlg.value.close();
    }
    function accept() {
      st.ret = st.mode === "prompt" ? "ok" : "confirm";
      if (dlg.value && dlg.value.open) dlg.value.close();
    }
    function open(opts) {
      st.mode = opts.mode;
      st.message = String(opts.message ?? "");
      st.confirmLabel = opts.confirmLabel || (opts.mode === "prompt" ? "OK" : "Confirm");
      st.input = opts.defaultValue != null ? String(opts.defaultValue) : "";
      st.ret = "";
      return new Promise((resolve) => {
        st.resolve = resolve;
        if (!dlg.value.open) dlg.value.showModal();
        nextTick(() => {
          if (st.mode === "prompt" && promptInput.value) {
            promptInput.value.focus();
            promptInput.value.select();
          }
        });
      });
    }
    dialogApi = { open };
    return { dlg, promptInput, st, onClose, onBackdrop, cancel, accept };
  },
};

function mountDialogHost() {
  const el = document.getElementById("vue-dialog-host");
  if (!el || el.__vue_app__) return;
  const app = createApp(DialogHost);
  app.mount(el);
}

export function nagentConfirm(message, opts = {}) {
  return dialogApi.open({ mode: "confirm", message, confirmLabel: opts.confirmLabel });
}

export function nagentPrompt(message, defaultValue, opts = {}) {
  return dialogApi.open({ mode: "prompt", message, defaultValue, confirmLabel: opts.confirmLabel });
}

const FILTER_THRESHOLD = 8;

function labelOf(select) {
  const opt = select.selectedOptions && select.selectedOptions[0];
  return opt ? opt.textContent : select.value || "";
}

function groupOf(opt) {
  if (opt.dataset && opt.dataset.group) return opt.dataset.group;
  const p = opt.parentNode;
  if (p && p.tagName === "OPTGROUP") return p.label || "";
  return "";
}

function scrollLimits(el) {
  let p = el;
  while (p && p !== document.body) {
    const s = getComputedStyle(p);
    if (/(auto|scroll|clip)/.test(s.overflowY)) return p.getBoundingClientRect();
    p = p.parentElement;
  }
  return { top: 0, bottom: window.innerHeight, left: 0, width: window.innerWidth };
}

let openComboApi = null;

const ComboBox = {
  props: ["select", "options", "host"],
  template: `
    <button ref="btn" type="button" class="combo-btn" aria-haspopup="listbox"
            :aria-expanded="open ? 'true' : 'false'" :disabled="disabled" :title="label"
            @click.stop="onBtn">{{ label }}</button>
    <Teleport to="body">
      <div v-if="open" ref="dropdown" class="combo-dropdown" :style="ddStyle">
        <input v-if="showFilter" ref="filter" type="text" v-model="query"
               :placeholder="filterPlaceholder" autocomplete="off" :spellcheck="false"
               @keydown.enter.prevent="pickFirst" @keydown.esc.stop="closeFocus">
        <ul class="combo-options" role="listbox">
          <template v-for="(g, gi) in grouped" :key="gi">
            <li v-if="g.group" class="combo-group">{{ g.group }}</li>
            <li v-for="o in g.items" :key="o.value" class="combo-option"
                :class="{ 'combo-option--selected': o.value === value }" role="option"
                :data-value="o.value" @click="pick(o.value)">{{ o.label }}</li>
          </template>
        </ul>
      </div>
    </Teleport>`,
  setup(props) {
    const select = props.select;
    const opts = props.options || {};
    const open = ref(false);
    const query = ref("");
    const tick = ref(0);
    const ddStyle = ref({});
    const btn = ref(null);
    const dropdown = ref(null);
    const filter = ref(null);
    let observer = null;

    const disabled = computed(() => { tick.value; return select.disabled; });
    const value = computed(() => { tick.value; return select.value; });
    const label = computed(() => {
      tick.value;
      return labelOf(select) || opts.placeholder || "—";
    });
    const showFilter = computed(() => {
      tick.value;
      return select.options.length > FILTER_THRESHOLD;
    });
    const filterPlaceholder = computed(() => opts.filterPlaceholder || "Filter…");
    const grouped = computed(() => {
      tick.value;
      const q = query.value.trim().toLowerCase();
      const groups = new Map();
      for (const opt of Array.from(select.options)) {
        if (opt.disabled) continue;
        const g = groupOf(opt);
        if (q && !`${opt.textContent} ${g}`.toLowerCase().includes(q)) continue;
        if (!groups.has(g)) groups.set(g, []);
        groups.get(g).push({ value: opt.value, label: opt.textContent });
      }
      return Array.from(groups, ([group, items]) => ({ group, items }));
    });

    function close() {
      open.value = false;
      if (openComboApi === api) openComboApi = null;
    }
    function computeStyle() {
      const limits = scrollLimits(props.host);
      const r = btn.value.getBoundingClientRect();
      const viewRight = limits.width ? limits.left + limits.width : window.innerWidth;
      const spaceAbove = r.top - limits.top;
      const spaceBelow = limits.bottom - r.bottom;
      const openUp = spaceBelow < 200 && spaceAbove > spaceBelow;
      const maxH = Math.max(120, Math.min(352, (openUp ? spaceAbove : spaceBelow) - 8));
      const st = {
        position: "fixed",
        minWidth: "0px",
        maxHeight: `${Math.floor(maxH)}px`,
        maxWidth: `${Math.floor(Math.min(384, limits.width - 8))}px`,
        width: `${Math.floor(Math.max(r.width, 160))}px`,
        left: `${Math.floor(Math.max(limits.left || 0, Math.min(r.left, viewRight - r.width)))}px`,
      };
      if (openUp) {
        st.top = "auto";
        st.bottom = `${Math.floor(window.innerHeight - r.top + 4)}px`;
      } else {
        st.bottom = "auto";
        st.top = `${Math.floor(r.bottom + 4)}px`;
      }
      ddStyle.value = st;
    }
    function doOpen() {
      if (openComboApi && openComboApi !== api) openComboApi.close();
      openComboApi = api;
      query.value = "";
      computeStyle();
      open.value = true;
      nextTick(() => {
        if (showFilter.value && filter.value) filter.value.focus();
      });
    }
    function onBtn(ev) {
      ev.stopPropagation();
      if (select.disabled) return;
      if (open.value) close();
      else doOpen();
    }
    function pick(v) {
      select.value = v;
      tick.value++;
      close();
      select.dispatchEvent(new Event("change", { bubbles: true }));
    }
    function pickFirst() {
      const first = grouped.value[0] && grouped.value[0].items[0];
      if (!first && grouped.value.length) {
        const g = grouped.value.find((g) => g.items.length);
        if (g) pick(g.items[0].value);
        return;
      }
      if (first) pick(first.value);
    }
    function closeFocus() {
      close();
      btn.value?.focus();
    }
    function onDocClick(ev) {
      if (!open.value) return;
      const t = ev.target;
      if (props.host.contains(t)) return;
      if (dropdown.value && dropdown.value.contains(t)) return;
      close();
    }
    function onDocKey(ev) {
      if (ev.key === "Escape" && open.value) closeFocus();
    }
    function onScroll(ev) {
      if (!open.value) return;
      if (dropdown.value && dropdown.value.contains(ev.target)) return;
      close();
    }
    function onResize() {
      if (open.value) close();
    }
    function onSelectChange() {
      tick.value++;
    }

    onMounted(() => {
      if (typeof MutationObserver === "function") {
        observer = new MutationObserver(() => { tick.value++; });
        observer.observe(select, {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["disabled"],
        });
      }
      select.addEventListener("change", onSelectChange);
      document.addEventListener("click", onDocClick);
      document.addEventListener("keydown", onDocKey);
      window.addEventListener("scroll", onScroll, true);
      window.addEventListener("resize", onResize);
    });
    onUnmounted(() => {
      observer?.disconnect();
      select.removeEventListener("change", onSelectChange);
      document.removeEventListener("click", onDocClick);
      document.removeEventListener("keydown", onDocKey);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
      if (openComboApi === api) openComboApi = null;
    });

    const api = {
      select,
      wrap: props.host,
      refresh() { tick.value++; },
      close,
    };
    select.__comboApi = api;
    return {
      open, query, ddStyle, btn, dropdown, filter,
      disabled, value, label, showFilter, filterPlaceholder, grouped,
      onBtn, pick, pickFirst, close, closeFocus,
    };
  },
};

export function mountCombo(select, opts = {}) {
  if (!select || select.tagName !== "SELECT") return null;
  if (select.dataset.comboEnhanced) return select.__comboApi || null;
  if (select.id === "chat-model" || select.hasAttribute("data-combo-skip")) return null;
  const wrap = document.createElement("span");
  wrap.className = "combo";
  const host = document.createElement("span");
  if (select.parentNode) select.parentNode.insertBefore(wrap, select);
  wrap.appendChild(host);
  wrap.appendChild(select);
  select.dataset.comboEnhanced = "1";
  select.hidden = true;
  const app = createApp(ComboBox, { select, options: opts, host: wrap });
  app.mount(host);
  return select.__comboApi || null;
}

export function enhanceAll(root) {
  const scope = root || document;
  for (const sel of scope.querySelectorAll("select")) {
    mountCombo(sel, { filter: true });
  }
}

let pickerApi = null;

const RepoPicker = {
  template: `
    <div v-if="open" class="gh-picker-overlay" @click.self="close">
      <div class="gh-picker-modal" role="dialog" aria-modal="true" aria-labelledby="gh-picker-title">
        <button type="button" class="gh-picker-close" aria-label="Close" @click="close">×</button>
        <header class="gh-picker-header" id="gh-picker-title">
          <h3>Dashboard repositories</h3>
          <p class="gh-picker-sub">Tick the repositories shown in the PRs tab. Owners and repos are merged across every configured GitHub account.</p>
        </header>
        <p class="gh-picker-status" role="status" aria-live="polite" :data-state="statusState">{{ status }}</p>
        <div class="gh-picker-body">
          <div class="gh-picker-owners">
            <h4>Organizations &amp; you</h4>
            <div class="gh-picker-owners-list">
              <div v-if="ownersLoading" class="nagent-loader" role="status">Loading owners…</div>
              <div v-else-if="ownersError" class="gh-picker-empty">Could not load owners.</div>
              <button v-for="o in ownerEntries" :key="o.login" type="button"
                      class="gh-picker-owner" :class="{ active: o.login === selectedOwner }"
                      @click="pickOwner(o.login)">{{ o.self ? "Your repositories (@" + o.login + ")" : o.login }}<span v-if="!o.self" class="gh-picker-owner-account">{{ o.account }}</span></button>
            </div>
          </div>
          <div class="gh-picker-repos-pane">
            <div class="gh-picker-repos-toolbar">
              <input type="search" class="gh-picker-search" placeholder="Filter repositories…"
                     autocomplete="off" :spellcheck="false" v-model="query">
              <label class="gh-picker-archived-toggle">
                <input type="checkbox" v-model="showArchived" @change="reloadOwnerRepos">
                Show archived
              </label>
            </div>
            <ul class="gh-picker-repos" :aria-busy="reposBusy ? 'true' : null">
              <li v-if="reposBusy" class="gh-picker-loader">
                <div class="nagent-loader" role="status">Loading {{ selectedOwner }}'s repositories…</div>
              </li>
              <template v-else>
                <li v-for="repo in filteredRepos" :key="repo.full_name" class="gh-picker-repo">
                  <label>
                    <input type="checkbox" :checked="selected.has(repo.full_name)"
                           @change="toggleRepo(repo.full_name, $event)">
                    <span class="gh-picker-repo-name" :title="repo.description || ''">{{ repo.full_name }}</span>
                    <span v-if="repo.private" class="gh-picker-badge">private</span>
                    <span v-if="repo.archived" class="gh-picker-badge">archived</span>
                  </label>
                </li>
                <li v-if="!filteredRepos.length" class="gh-picker-empty">No repositories here.</li>
              </template>
            </ul>
          </div>
        </div>
        <div class="gh-picker-footer">
          <span class="gh-picker-count">{{ selected.size }} selected</span>
          <button type="button" class="ghost" @click="close">Cancel</button>
          <button type="button" class="primary" :disabled="saving" @click="save">Save</button>
        </div>
      </div>
    </div>`,
  setup() {
    const INTEGRATION_PATH = "/api/integrations/github";
    const OWNERS_PATH = "/api/integrations/github/owners";
    const open = ref(false);
    const owners = ref(null);
    const ownersLoading = ref(false);
    const ownersError = ref(false);
    const selectedOwner = ref("");
    const ownerAccounts = reactive({});
    const ownerRepos = ref([]);
    const reposBusy = ref(false);
    const query = ref("");
    const showArchived = ref(false);
    const selected = ref(new Set());
    const saving = ref(false);
    const status = ref("");
    const statusState = ref("");

    function setStatus(msg, state) {
      status.value = msg || "";
      statusState.value = state || "";
    }

    async function apiFetch(path, options) {
      const resp = await fetch(path, {
        credentials: "same-origin",
        ...(options || {}),
        headers: {
          ...((options && options.headers) || {}),
          ...(window.nagentAuth?.csrfHeaders?.() || {}),
        },
      });
      if (!resp.ok) {
        let msg = `HTTP ${resp.status}`;
        try {
          const body = await resp.json();
          if (body && typeof body.error === "string") msg = body.error;
        } catch (_e) { /* keep the status */ }
        const err = new Error(msg);
        err.status = resp.status;
        throw err;
      }
      if (resp.status === 204) return null;
      const text = await resp.text();
      return text ? JSON.parse(text) : null;
    }

    async function loadSavedRepos() {
      const svc = await apiFetch(INTEGRATION_PATH);
      const field = (svc.fields || []).find((f) => f.key === "dashboard_repos");
      if (!field || typeof field.value !== "string" || !field.value) return [];
      try {
        const parsed = JSON.parse(field.value);
        return Array.isArray(parsed) ? parsed.filter((r) => typeof r === "string") : [];
      } catch (_e) {
        return [];
      }
    }

    const ownerEntries = computed(() => {
      const list = (owners.value && owners.value.owners) || [];
      return list
        .map((o) => ({ login: o.login, account: o.account || "default", self: o.via === "self" }))
        .filter((o) => !!o.login);
    });

    const filteredRepos = computed(() => {
      const q = query.value.trim().toLowerCase();
      if (!q) return ownerRepos.value;
      return ownerRepos.value.filter((r) => (r.full_name || "").toLowerCase().includes(q));
    });

    async function loadOwnerRepos(owner) {
      setStatus(`Loading ${owner}'s repositories…`, "pending");
      reposBusy.value = true;
      try {
        const qs = new URLSearchParams({ account: ownerAccounts[owner] || "default" });
        if (showArchived.value) qs.set("include_archived", "true");
        const body = await apiFetch(
          `${OWNERS_PATH}/${encodeURIComponent(owner)}/repos?${qs.toString()}`,
        );
        ownerRepos.value = (body.data && body.data.repos) || [];
        setStatus("", "");
      } catch (e) {
        ownerRepos.value = [];
        setStatus(
          e.status === 404
            ? `No configured account covers ${owner} — add the org to an account first.`
            : `Failed to load ${owner}'s repositories: ${e.message}`,
          "error",
        );
      } finally {
        reposBusy.value = false;
      }
    }

    function reloadOwnerRepos() {
      if (selectedOwner.value) loadOwnerRepos(selectedOwner.value);
    }

    function pickOwner(login) {
      selectedOwner.value = login;
      loadOwnerRepos(login);
    }

    function toggleRepo(name, ev) {
      const next = new Set(selected.value);
      if (ev.target.checked) next.add(name);
      else next.delete(name);
      selected.value = next;
    }

    async function save() {
      if (saving.value) return;
      saving.value = true;
      setStatus("Saving…", "pending");
      try {
        const payload = JSON.stringify([...selected.value]);
        await apiFetch(`${INTEGRATION_PATH}/credentials`, {
          method: "PUT",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ fields: { dashboard_repos: payload } }),
        });
        for (const input of document.querySelectorAll('[data-key="dashboard_repos"]')) {
          input.value = payload;
        }
        document.dispatchEvent(
          new CustomEvent("integrationsupdated", { detail: { service: "github" } }),
        );
        close();
      } catch (e) {
        setStatus(`Save failed: ${e.message}`, "error");
      } finally {
        saving.value = false;
      }
    }

    async function openPicker() {
      open.value = true;
      owners.value = null;
      ownersLoading.value = true;
      ownersError.value = false;
      selectedOwner.value = "";
      ownerRepos.value = [];
      query.value = "";
      showArchived.value = false;
      selected.value = new Set();
      saving.value = false;
      setStatus("Loading…", "pending");
      try {
        const saved = await loadSavedRepos();
        for (const r of saved) selected.value.add(r);
        const body = await apiFetch(OWNERS_PATH);
        owners.value = body.data;
        for (const k of Object.keys(ownerAccounts)) delete ownerAccounts[k];
        for (const o of owners.value.owners || []) {
          if (o.login) ownerAccounts[o.login] = o.account || "default";
        }
        const ownerList = owners.value.owners || [];
        selectedOwner.value = owners.value.user || (ownerList[0] && ownerList[0].login) || "";
        ownersLoading.value = false;
        setStatus("", "");
        if (selectedOwner.value) await loadOwnerRepos(selectedOwner.value);
      } catch (e) {
        ownersLoading.value = false;
        ownersError.value = true;
        setStatus(
          e.status === 400
            ? "The GitHub integration is not configured — save a personal access token first."
            : `Failed to load: ${e.message}`,
          "error",
        );
      }
    }

    function close() {
      open.value = false;
    }

    function onKey(e) {
      if (e.key === "Escape" && open.value) close();
    }
    document.addEventListener("keydown", onKey);

    pickerApi = { open: openPicker };

    return {
      open, ownersLoading, ownersError, ownerEntries, selectedOwner, query,
      showArchived, reposBusy, filteredRepos, selected, saving, status, statusState,
      pickOwner, reloadOwnerRepos, toggleRepo, save, close,
    };
  },
};

function mountPickerHost() {
  const el = document.getElementById("vue-picker-host");
  if (!el || el.__vue_app__) return;
  const app = createApp(RepoPicker);
  app.mount(el);
}

mountDialogHost();
mountPickerHost();

window.nagentConfirm = nagentConfirm;
window.nagentPrompt = nagentPrompt;
window.nagentCombo = { enhance: mountCombo, enhanceAll };
window.__nagentGithubRepoPicker = { open: () => pickerApi?.open() };

function boot() { enhanceAll(document); }
if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
else boot();
window.addEventListener("app-shell-mounted", boot);

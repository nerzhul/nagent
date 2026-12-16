import { ref, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

function safeHttpsUrl(url) {
  if (typeof url !== "string" || !url) return null;
  try {
    const u = new URL(url);
    if (u.protocol !== "https:") return null;
    return u.href;
  } catch {
    return null;
  }
}

function fmtDate(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "" : d.toLocaleDateString();
}

function dateTimeTitle(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "" : d.toLocaleString();
}

const CI_LABELS = {
  success: "passing",
  failure: "failing",
  pending: "pending",
  none: "no checks",
  unknown: "n/a",
};

// Module-level table state: github-prs.js (the data layer) pushes rows and
// enrichment through `prsView` without going through a window bridge, and
// the state survives an app-shell re-clone.
const rows = ref([]);
const tableState = ref("rows");
const loaderLabel = ref("");
const errorMessage = ref("");
const ciEnabled = ref(false);
const storiesEnabled = ref(false);
const sortUi = ref(null);
const selectedKeys = ref(new Set());

function rowKey(pr) {
  return `${pr.repo || ""}#${pr.number ?? ""}`;
}

export const prsView = {
  setRows(list) {
    rows.value = Array.isArray(list) ? list : [];
    tableState.value = rows.value.length ? "rows" : "empty";
  },
  setTableState(state, label) {
    tableState.value = state;
    if (state === "loader") loaderLabel.value = label || "";
    if (state === "error") errorMessage.value = label || "";
  },
  setEnrich(flags) {
    ciEnabled.value = Boolean(flags?.ci);
    storiesEnabled.value = Boolean(flags?.stories);
  },
  setSortUi(spec) {
    sortUi.value = spec;
  },
  updateRow(key, patch) {
    const row = rows.value.find((p) => rowKey(p) === key);
    if (row) Object.assign(row, patch);
  },
  setSelected(keys) {
    selectedKeys.value = new Set(keys || []);
  },
};

const PrsTable = {
  setup() {
    const colSpan = computed(() => (ciEnabled.value ? 10 : 9));

    function sortAria(key) {
      const s = sortUi.value;
      if (!s || s.key !== key) return null;
      return s.dir === "asc" ? "ascending" : "descending";
    }

    function prHref(pr) {
      return safeHttpsUrl(pr.html_url);
    }

    function branchOf(pr) {
      return pr.head_ref && pr.base_ref ? `${pr.head_ref} → ${pr.base_ref}` : pr.head_ref || "";
    }

    function labelText(l) {
      return l && l.name ? l.name : String(l);
    }

    function metaLines(pr) {
      return [pr.user ? `by ${pr.user}` : "", branchOf(pr)].filter(Boolean).join("\n");
    }

    function metaAria(pr) {
      return `Author, branch and labels of #${pr.number ?? ""}: ${[pr.user, branchOf(pr)]
        .filter(Boolean)
        .concat((pr.labels || []).map(labelText))
        .join(", ")}`;
    }

    function ciStateOf(ci) {
      return (ci && ci.state) || "none";
    }

    function ciText(ci) {
      const state = ciStateOf(ci);
      return CI_LABELS[state] || state;
    }

    function ciHref(ci) {
      return ci ? safeHttpsUrl(ci.url) : null;
    }

    function storyList(sc) {
      return (sc && sc.stories) || [];
    }

    function storyHref(st) {
      return safeHttpsUrl(st.app_url);
    }

    function storyTitle(st) {
      return [
        `Story #${st.id}${st.name ? `: ${st.name}` : ""}`,
        `found via: ${(st.sources || []).join(", ") || "—"}`,
        st.verified
          ? "verified: this PR is attached to the story"
          : st.error || "not verified against the story",
      ].join("\n");
    }

    function onAction(action, pr, ev) {
      document.dispatchEvent(new CustomEvent("nagent:prs-action", {
        detail: { action, pr, button: ev?.currentTarget || null },
      }));
    }

    function isSelected(pr) {
      return selectedKeys.value.has(rowKey(pr));
    }

    function onToggleSelect(pr, ev) {
      document.dispatchEvent(new CustomEvent("nagent:prs-select", {
        detail: { key: rowKey(pr), checked: ev.target.checked },
      }));
    }

    function onToggleAll(ev) {
      document.dispatchEvent(new CustomEvent("nagent:prs-select-all", {
        detail: { checked: ev.target.checked, keys: rows.value.map(rowKey) },
      }));
    }

    function onRowClick(pr, ev) {
      if (ev.target.closest("a, button, input, select, label")) return;
      onAction("detail", pr, ev);
    }

    return {
      rows, tableState, loaderLabel, errorMessage, ciEnabled, storiesEnabled, colSpan,
      rowKey, sortAria, prHref, branchOf, labelText, metaLines, metaAria,
      ciStateOf, ciText, ciHref, storyList, storyHref, storyTitle,
      fmtDate, dateTimeTitle, onAction,
      isSelected, onToggleSelect, onToggleAll, onRowClick,
    };
  },
};

function mountPrsTable() {
  // Fresh state per mount: the shell may have been re-cloned after a
  // logout/login, and the previous user's rows must not linger.
  rows.value = [];
  tableState.value = "rows";
  loaderLabel.value = "";
  errorMessage.value = "";
  ciEnabled.value = false;
  storiesEnabled.value = false;
  sortUi.value = null;
  selectedKeys.value = new Set();
  mountApp("#view-prs .prs-table-wrap", PrsTable);
}

window.addEventListener("app-shell-mounted", mountPrsTable);
mountPrsTable();

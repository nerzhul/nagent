import { ref, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, formatDate, safeHttpsUrl } from "/static/vue-support.js";

const fmtDate = formatDate;
const safeAppUrl = safeHttpsUrl;

// Module-level state: shortcut-stories.js (the data layer) pushes stories
// through `storiesView` without a window bridge, and the state survives an
// app-shell re-clone.
const stories = ref([]);
const listState = ref("rows");
const selected = ref(new Set());
const sortMode = ref("updated_desc");
const groupMode = ref("");

export const storiesView = {
  setListState(state) {
    listState.value = state;
  },
  setStories(list) {
    stories.value = Array.isArray(list) ? list : [];
    listState.value = "rows";
    const live = new Set(stories.value.map((s) => String(s.id)));
    const kept = new Set([...selected.value].filter((id) => live.has(id)));
    if (kept.size !== selected.value.size) selected.value = kept;
  },
  setView(opts) {
    if (opts && typeof opts.sort === "string") sortMode.value = opts.sort;
    if (opts && typeof opts.group === "string") groupMode.value = opts.group;
  },
};

const StoriesView = {
  setup() {
    function metaText(s) {
      const bits = [];
      if (s.story_type) bits.push(s.story_type);
      if (s.estimate != null) bits.push(`est. ${s.estimate}`);
      const when = fmtDate(s.updated_at);
      if (when) bits.push(when);
      return bits.join(" · ");
    }

    function appHref(url) {
      return safeAppUrl(url);
    }

    function onOpen(id) {
      document.dispatchEvent(new CustomEvent("nagent:stories-open", { detail: { id } }));
    }

    function sortValue(s) {
      switch (sortMode.value) {
        case "updated_asc":
          return Date.parse(s.updated_at || "") || 0;
        case "created_desc":
          return -(Date.parse(s.created_at || "") || 0);
        case "created_asc":
          return Date.parse(s.created_at || "") || 0;
        case "estimate_desc":
          return -(s.estimate == null ? -1 : s.estimate);
        default:
          return -(Date.parse(s.updated_at || "") || 0);
      }
    }

    function labelName(l) {
      return typeof l === "string" ? l : (l && l.name) || "";
    }

    const groupedStories = computed(() => {
      const sorted = [...stories.value].sort((a, b) => sortValue(a) - sortValue(b));
      if (!groupMode.value) return [{ label: "", items: sorted }];
      const buckets = new Map();
      for (const s of sorted) {
        const keys = groupMode.value === "type"
          ? [s.story_type || "—"]
          : (s.labels || []).map(labelName).filter(Boolean);
        const groupKeys = keys.length ? keys : ["—"];
        for (const k of groupKeys) {
          if (!buckets.has(k)) buckets.set(k, []);
          buckets.get(k).push(s);
        }
      }
      return [...buckets.entries()]
        .sort((a, b) => a[0].localeCompare(b[0]))
        .map(([label, items]) => ({ label, items }));
    });

    function isSelected(s) {
      return selected.value.has(String(s.id));
    }

    function onToggleSelect(s, ev) {
      const id = String(s.id);
      if (ev && ev.target && ev.target.checked) selected.value.add(id);
      else selected.value.delete(id);
      selected.value = new Set(selected.value);
    }

    return {
      stories,
      listState,
      groupedStories,
      isSelected,
      onToggleSelect,
      metaText,
      appHref,
      onOpen,
    };
  },
};

function mountStoriesView() {
  // Fresh state per mount: the shell may have been re-cloned after a
  // logout/login, and the previous user's stories must not linger.
  stories.value = [];
  listState.value = "rows";
  selected.value = new Set();
  sortMode.value = "updated_desc";
  groupMode.value = "";
  mountApp("#stories-list", StoriesView);
}

window.addEventListener("app-shell-mounted", mountStoriesView);
mountStoriesView();

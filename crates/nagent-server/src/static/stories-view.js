import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

function safeAppUrl(url) {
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

const StoriesView = {
  setup() {
    const stories = ref([]);
    const listState = ref("rows");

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

    window.__nagentStories = {
      setListState(state) {
        listState.value = state;
      },
      setStories(list) {
        stories.value = Array.isArray(list) ? list : [];
        listState.value = "rows";
      },
    };

    return { stories, listState, metaText, appHref, onOpen };
  },
};

function mountStoriesView() {
  mountApp("#stories-list", StoriesView);
}

window.addEventListener("app-shell-mounted", mountStoriesView);
mountStoriesView();

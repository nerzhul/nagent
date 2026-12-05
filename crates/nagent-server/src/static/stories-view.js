import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, formatDate, safeHttpsUrl } from "/static/vue-support.js";

const fmtDate = formatDate;
const safeAppUrl = safeHttpsUrl;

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

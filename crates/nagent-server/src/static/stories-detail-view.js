import { ref, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, formatDate, safeHttpsUrl } from "/static/vue-support.js";
import { Markdown } from "/static/vue-components.js";
// Benign import cycle: shortcut-stories.js imports `storyDetail` from this
// module while this module imports `storiesNav` from it. shortcut-stories.js
// always finishes evaluating before this module's body runs (dependency
// order), and every cross-module call happens after evaluation anyway.
import { storiesNav } from "/static/shortcut-stories.js";

const detail = ref({ story: {}, comments: [] });

const StoryDetail = {
  components: { Markdown },
  setup() {
    const story = computed(() => detail.value.story || {});
    const comments = computed(() =>
      (detail.value.comments || []).map((c) => ({
        date: formatDate(c.created_at),
        text: c.text || "",
      })),
    );
    const title = computed(() => story.value.name || `Story #${story.value.id}`);
    const metaBits = computed(() => {
      const s = story.value;
      const bits = [];
      if (s.story_type) bits.push(s.story_type);
      if (s.estimate != null) bits.push(`estimate ${s.estimate}`);
      const when = formatDate(s.updated_at);
      if (when) bits.push(`updated ${when}`);
      return bits;
    });
    const appUrl = computed(() => safeHttpsUrl(story.value.app_url));
    const labels = computed(() => story.value.labels || []);
    const canPrev = computed(() => !!storiesNav.peek(-1));
    const canNext = computed(() => !!storiesNav.peek(1));
    function labelName(l) {
      return l && l.name ? l.name : String(l);
    }
    function onClose() {
      document.dispatchEvent(new CustomEvent("nagent:stories-close"));
    }
    function onNav(delta) {
      document.dispatchEvent(new CustomEvent("nagent:stories-nav", { detail: { delta } }));
    }
    function onChat() {
      document.dispatchEvent(new CustomEvent("nagent:stories-chat", { detail: { story: story.value } }));
    }
    return { title, metaBits, appUrl, labels, labelName, comments, description: computed(() => story.value.description || ""), onClose, onNav, onChat, canPrev, canNext };
  },
};

export const storyDetail = {
  setDetail(data) {
    detail.value = {
      story: (data && data.story) || {},
      comments: (data && data.comments) || [],
    };
  },
};

function mountStoryDetailView() {
  mountApp("#stories-detail", StoryDetail);
}

window.addEventListener("app-shell-mounted", mountStoryDetailView);
mountStoryDetailView();

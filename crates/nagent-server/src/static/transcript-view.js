import { reactive, computed, watch, nextTick, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { DropdownMenu } from "/static/vue-components.js";

const EXPORT_ITEMS = [
  { label: "Plain text (.txt)", format: "txt" },
  { label: "SubRip (.srt)", format: "srt" },
  { label: "WebVTT (.vtt)", format: "vtt" },
  { label: "JSON (.json)", format: "json" },
];

const state = reactive({
  lines: [],
  banner: false,
});
let seq = 0;

const TranscriptList = {
  setup() {
    watch(
      () => state.lines.length,
      () => {
        nextTick(() => {
          const list = document.getElementById("transcript-list");
          if (list) list.scrollTop = list.scrollHeight;
        });
      },
    );
    return { lines: computed(() => state.lines) };
  },
};

const UpdateBanner = {
  setup() {
    onMounted(() => {
      watch(
        () => state.banner,
        (v) => {
          const el = document.getElementById("update-banner");
          if (!el) return;
          if (v) el.removeAttribute("hidden");
          else el.setAttribute("hidden", "");
        },
        { immediate: true },
      );
    });
    return {};
  },
};

window.__nagentTranscript = {
  push(line) {
    state.lines.push({ id: ++seq, ...line });
  },
  clear() {
    state.lines.length = 0;
  },
  setBanner(v) {
    state.banner = !!v;
  },
};

function mountTranscriptView() {
  mountApp("#view-transcript .transcript", TranscriptList);
  mountApp("#update-banner", UpdateBanner);
  mountApp("#download-menu-host", DropdownMenu, {
    menuId: "download-menu",
    summary: "Download ▾",
    items: EXPORT_ITEMS,
    disabled: true,
  });
}

window.addEventListener("app-shell-mounted", mountTranscriptView);
mountTranscriptView();

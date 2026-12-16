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
  partial: "",
  banner: false,
});
let seq = 0;

const TranscriptList = {
  setup() {
    watch(
      () => state.lines.length + (state.partial ? 1 : 0),
      () => {
        nextTick(() => {
          const list = document.getElementById("transcript-list");
          if (list) list.scrollTop = list.scrollHeight;
        });
      },
    );
    return { lines: computed(() => state.lines), partial: computed(() => state.partial) };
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

export const transcriptView = {
  push(line) {
    state.partial = "";
    state.lines.push({ id: ++seq, ...line });
  },
  pushPartial(text) {
    state.partial = String(text || "");
  },
  clearPartial() {
    state.partial = "";
  },
  clear() {
    state.lines.length = 0;
    state.partial = "";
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

import { ref, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, formatDate, safeHttpsUrl } from "/static/vue-support.js";
import { Markdown } from "/static/vue-components.js";

const detail = ref({ state: "idle", pr: {}, ci: null, shortcut: null, error: "" });

const CI_LABELS = {
  success: "passing",
  failure: "failing",
  pending: "pending",
  none: "no checks",
  unknown: "n/a",
};

const PrDetail = {
  components: { Markdown },
  setup() {
    const pr = computed(() => detail.value.pr || {});
    const state = computed(() => detail.value.state || "idle");
    const errorMessage = computed(() => detail.value.error || "");
    const title = computed(() => {
      const p = pr.value;
      return p.title ? `#${p.number ?? ""} ${p.title}` : `PR #${p.number ?? ""}`;
    });
    const metaBits = computed(() => {
      const p = pr.value;
      const bits = [];
      if (p.draft) bits.push("draft");
      else if (p.state) bits.push(p.state);
      if (p.merged) bits.push("merged");
      if (p.user) bits.push(`by ${p.user}`);
      if (p.head_ref) bits.push(`${p.head_ref} → ${p.base_ref || ""}`);
      const created = formatDate(p.created_at);
      const updated = formatDate(p.updated_at);
      if (created) bits.push(`created ${created}`);
      if (updated) bits.push(`updated ${updated}`);
      if (p.account) bits.push(`via ${p.account}`);
      return bits;
    });
    const prUrl = computed(() => safeHttpsUrl(pr.value.html_url));
    const labels = computed(() => pr.value.labels || []);
    const statsText = computed(() => {
      const p = pr.value;
      const bits = [];
      if (p.additions != null) bits.push(`+${p.additions}`);
      if (p.deletions != null) bits.push(`-${p.deletions}`);
      if (p.changed_files != null) bits.push(`${p.changed_files} files`);
      if (p.comments != null) bits.push(`${p.comments} comments`);
      return bits.join(" · ");
    });
    const ciState = computed(() => (detail.value.ci && detail.value.ci.state) || "none");
    const ciText = computed(() => {
      const ci = detail.value.ci;
      if (!ci) return "";
      return CI_LABELS[ci.state] || ci.state;
    });
    const storyIds = computed(() => {
      const sc = detail.value.shortcut;
      return ((sc && sc.stories) || []).map((s) => s.id).filter((id) => id != null);
    });
    function labelName(l) {
      return l && l.name ? l.name : String(l);
    }
    function onClose() {
      document.dispatchEvent(new CustomEvent("nagent:prs-close-detail"));
    }
    return {
      state, errorMessage, title, metaBits, prUrl, labels, labelName,
      statsText, ciState, ciText, storyIds,
      body: computed(() => pr.value.body || "No description."),
      onClose,
    };
  },
};

window.__nagentPrDetail = {
  setDetail(data) {
    detail.value = data || { state: "idle", pr: {}, ci: null, shortcut: null, error: "" };
  },
};

function mountPrDetailView() {
  mountApp("#prs-detail", PrDetail);
}

window.addEventListener("app-shell-mounted", mountPrDetailView);
mountPrDetailView();

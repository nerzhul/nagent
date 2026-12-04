import { ref, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const RecordButton = {
  setup() {
    const recordLabel = ref("Record");
    onMounted(() => {
      const el = document.getElementById("record-btn");
      if (el) el.__recordLabel = recordLabel;
    });
    return { recordLabel };
  },
};

window.__nagentRecordButtons = {
  set(el, label, dataState) {
    if (!el) return;
    el.dataset.state = dataState;
    if (el.__recordLabel) el.__recordLabel.value = label;
    else if (el.childElementCount === 0) el.textContent = label;
  },
};

function mountRecordButton() {
  mountApp("#record-btn", RecordButton);
}

window.addEventListener("app-shell-mounted", mountRecordButton);
mountRecordButton();

import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { humanSize, mimeBadgeClass, mimeLabel } from "/static/composer-attachments.js";

const AttachmentsView = {
  setup() {
    const slots = ref([]);

    function onRemove(slot) {
      document.dispatchEvent(new CustomEvent("nagent:attach-remove", {
        detail: { uid: slot.uid },
      }));
    }

    window.__nagentAttachmentsView = {
      setSlots(list) {
        slots.value = Array.isArray(list) ? list.map((s) => ({ ...s })) : [];
      },
    };

    return { slots, onRemove, humanSize, mimeBadgeClass, mimeLabel };
  },
};

function mountAttachmentsView() {
  mountApp("#chat-attach-chips", AttachmentsView);
}

window.addEventListener("app-shell-mounted", mountAttachmentsView);
mountAttachmentsView();

import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { humanSize, mimeBadgeClass, mimeLabel, renderChips } from "/static/attachment-format.js";

const slots = ref([]);
let viewReady = false;

export function isAttachViewReady() {
  return viewReady;
}

export function setAttachSlots(list) {
  slots.value = Array.isArray(list) ? list.map((s) => ({ ...s })) : [];
}

const AttachmentsView = {
  setup() {
    viewReady = true;

    function onRemove(slot) {
      document.dispatchEvent(new CustomEvent("nagent:attach-remove", {
        detail: { uid: slot.uid },
      }));
    }

    return { slots, onRemove, humanSize, mimeBadgeClass, mimeLabel };
  },
};

export const AttachmentsTray = {
  props: {
    attachments: { type: Array, default: () => [] },
  },
  mounted() {
    renderChips(this.$el, this.attachments);
  },
  template: `<ul class="chat-message-attachments"></ul>`,
};

function mountAttachmentsView() {
  slots.value = [];
  mountApp("#chat-attach-chips", AttachmentsView);
}

window.addEventListener("app-shell-mounted", mountAttachmentsView);
mountAttachmentsView();

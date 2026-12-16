import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { humanSize, mimeBadgeClass, mimeLabel, renderChips } from "/static/attachment-format.js";

// Module-level so the attachments logic can push slot updates without
// importing this module's component instances, and so the slots survive
// an app-shell re-clone.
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

// Message-attachment chips tray (used inside chat messages). Lives here
// rather than in vue-components.js so the chips renderer stays a leaf
// import and the generic component module does not depend on the
// attachments feature.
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
  // Fresh slot display per mount: the shell may have been re-cloned after a
  // logout/login and the previous user's pending files must not linger.
  slots.value = [];
  mountApp("#chat-attach-chips", AttachmentsView);
}

window.addEventListener("app-shell-mounted", mountAttachmentsView);
mountAttachmentsView();
import { ref, watch, onMounted, onUpdated } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { truncateNameIfOverflowing } from "/static/documents.js";

const DEFAULT_EMPTY = "Drag a PDF or text file here, or paste one.";

function badgeFromMime(mime) {
  if (!mime) return "?";
  if (mime === "text/plain") return "TXT";
  if (mime === "application/pdf") return "PDF";
  return mime.split("/").pop().toUpperCase();
}

function mimeSuffix(mime) {
  return (mime || "").split("/").pop() || "bin";
}

function formatSize(bytes) {
  const n = Number(bytes) || 0;
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function metaText(doc) {
  const sizeStr = formatSize(doc.size_bytes);
  return doc.page_count ? `${sizeStr} · ${doc.page_count} pages` : sizeStr;
}

function truncateNames() {
  const list = document.getElementById("documents-list");
  if (!list) return;
  for (const el of list.querySelectorAll(".documents-item-name")) {
    truncateNameIfOverflowing(el);
  }
}

const DocumentsView = {
  setup() {
    const docs = ref([]);
    const emptyText = ref(DEFAULT_EMPTY);
    const removingIds = ref([]);

    function syncEmpty() {
      const empty = document.getElementById("documents-empty");
      if (!empty) return;
      if (docs.value.length > 0) {
        empty.remove();
        return;
      }
      empty.textContent = emptyText.value || DEFAULT_EMPTY;
      const list = document.getElementById("documents-list");
      if (list && !empty.isConnected) list.after(empty);
    }

    watch(docs, syncEmpty);
    watch(emptyText, syncEmpty);
    onMounted(() => {
      syncEmpty();
      truncateNames();
    });
    onUpdated(truncateNames);

    function onDelete(doc) {
      document.dispatchEvent(new CustomEvent("nagent:documents-delete", {
        detail: { id: doc.id, name: doc.name },
      }));
    }

    window.__nagentDocuments = {
      setDocs(list, message) {
        docs.value = Array.isArray(list) ? list.slice() : [];
        if (message) emptyText.value = message;
      },
      prepend(doc) {
        docs.value = [doc, ...docs.value];
      },
      removeAnimated(id) {
        if (!removingIds.value.includes(id)) removingIds.value = [...removingIds.value, id];
        setTimeout(() => {
          docs.value = docs.value.filter((d) => d.id !== id);
          removingIds.value = removingIds.value.filter((r) => r !== id);
        }, 150);
      },
    };

    return { docs, removingIds, onDelete, badge: badgeFromMime, mimeSuffix, metaText };
  },
};

function mountDocumentsView() {
  mountApp("#documents-list", DocumentsView);
}

window.addEventListener("app-shell-mounted", mountDocumentsView);
mountDocumentsView();

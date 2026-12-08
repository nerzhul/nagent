import { mountApp } from "/static/vue-support.js";

function isMacLike() {
  const p = (navigator.platform || "").toLowerCase();
  return p.includes("mac") || p.includes("iphone") || p.includes("ipad");
}

const MOD = isMacLike() ? "\u2318" : "Ctrl";

function kbd(parts) {
  return parts
    .map((p) => {
      if (Array.isArray(p)) {
        return p
          .map((k) => `<kbd${k === "mod" ? ' class="shortcuts-modal-mod"' : ""}>${k === "mod" ? MOD : k}</kbd>`)
          .join("+");
      }
      return p;
    })
    .join(" ");
}

function sanitize(html) {
  if (window.DOMPurify?.sanitize) return window.DOMPurify.sanitize(html);
  return html;
}

function item(keys, desc) {
  return { keysHtml: sanitize(kbd(keys)), descHtml: sanitize(desc) };
}

const groups = [
  {
    title: "Global",
    items: [
      item([["?"]], "Open this help"),
      item([["mod", "K"]], "Open the command palette (views, chats, tasks, blueprints, settings)"),
      item([["Esc"]], "Close this help, or stop an in-flight chat reply"),
      item([["mod", "S"]], "Export the current transcript as <code>.txt</code>"),
    ],
  },
  {
    title: "Transcript mode",
    items: [item([["mod", "Shift", "R"]], "Toggle recording")],
  },
  {
    title: "Discussion mode",
    items: [
      item([["Enter"]], "Send the current message"),
      item([["mod", "Enter"], "/", ["Shift", "Enter"]], "Insert a newline in the message"),
      item([["mod", "Shift", "D"]], "Toggle voice recording"),
      item([["Esc"]], "Stop an in-flight reply"),
    ],
  },
];

const ShortcutsBody = {
  setup() {
    return { groups };
  },
};

function mountShortcutsView() {
  mountApp("#shortcuts-modal .shortcuts-modal-body", ShortcutsBody);
}

window.addEventListener("app-shell-mounted", mountShortcutsView);
mountShortcutsView();

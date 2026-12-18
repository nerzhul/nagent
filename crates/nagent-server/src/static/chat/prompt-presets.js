import { lsGet, lsSet, lsRemove } from "/static/chat/prefs.js";

export const ACTIVE_PRESET_KEY = "nagent.chat.activePreset";

let catalogPromise = null;
const contentCache = new Map();

export function getActivePreset() {
  return lsGet(ACTIVE_PRESET_KEY) || "";
}

export function setActivePreset(name) {
  if (name) lsSet(ACTIVE_PRESET_KEY, name);
  else lsRemove(ACTIVE_PRESET_KEY);
}

export function loadPresetCatalog() {
  if (!catalogPromise) {
    catalogPromise = (async () => {
      try {
        const resp = await fetch("/api/prompt-presets", { cache: "no-store" });
        if (!resp.ok) return [];
        const body = await resp.json();
        const rows = Array.isArray(body && body.data) ? body.data : [];
        return rows.filter((r) => r && typeof r.name === "string" && r.name);
      } catch (_e) {
        return [];
      }
    })();
  }
  return catalogPromise;
}

export async function fetchPresetContent(name) {
  if (!name) return "";
  if (contentCache.has(name)) return contentCache.get(name);
  try {
    const resp = await fetch(`/api/prompt-presets/${encodeURIComponent(name)}`, {
      cache: "no-store",
    });
    if (!resp.ok) return "";
    const text = await resp.text();
    contentCache.set(name, text);
    return text;
  } catch (_e) {
    return "";
  }
}

function renderSelect(select, presets, activeName) {
  select.innerHTML = "";
  const none = document.createElement("option");
  none.value = "";
  none.textContent = "None";
  select.appendChild(none);
  for (const p of presets) {
    const opt = document.createElement("option");
    opt.value = p.name;
    opt.textContent = p.name;
    if (p.name === activeName) opt.selected = true;
    select.appendChild(opt);
  }
  const wrap = document.getElementById("chat-preset-wrap");
  if (wrap) wrap.hidden = presets.length === 0;
}

async function populate() {
  const select = document.getElementById("chat-prompt-preset");
  if (!select || select.dataset.presetsLoaded === "1") return;
  const presets = await loadPresetCatalog();
  select.dataset.presetsLoaded = "1";
  renderSelect(select, presets, getActivePreset());
  select.addEventListener("change", () => {
    setActivePreset(select.value);
  });
}

function initPromptPresets() {
  void populate();
}

window.addEventListener("app-shell-mounted", initPromptPresets);
window.addEventListener("nagent:composer-mounted", initPromptPresets);
initPromptPresets();
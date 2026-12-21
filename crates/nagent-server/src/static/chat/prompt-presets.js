import { lsGet, lsSet, lsRemove } from "/static/chat/prefs.js";

export const ACTIVE_PRESET_KEY = "nagent.chat.activePreset";

let catalogPromise = null;
const contentCache = new Map();
let dropdownOpen = false;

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

function closeDropdown() {
  dropdownOpen = false;
  const dropdown = document.getElementById("chat-preset-dropdown");
  if (dropdown) dropdown.hidden = true;
  const btn = document.getElementById("chat-preset-btn");
  if (btn) btn.setAttribute("aria-expanded", "false");
}

function toggleDropdown() {
  dropdownOpen = !dropdownOpen;
  const dropdown = document.getElementById("chat-preset-dropdown");
  const btn = document.getElementById("chat-preset-btn");
  if (dropdown) dropdown.hidden = !dropdownOpen;
  if (btn) btn.setAttribute("aria-expanded", dropdownOpen ? "true" : "false");
}

function pickPreset(name) {
  const select = document.getElementById("chat-prompt-preset");
  if (select) {
    select.value = name;
    select.dispatchEvent(new Event("change"));
  }
  setActivePreset(name);
  closeDropdown();
  renderComboButton();
}

function renderComboButton() {
  const btn = document.getElementById("chat-preset-btn");
  if (!btn) return;
  const active = getActivePreset();
  btn.textContent = active || "None";
}

function renderDropdown(presets) {
  const container = document.getElementById("chat-preset-combo");
  if (!container) return;
  container.textContent = "";

  const btn = document.createElement("button");
  btn.type = "button";
  btn.id = "chat-preset-btn";
  btn.className = "chat-model-btn";
  btn.setAttribute("aria-haspopup", "listbox");
  btn.setAttribute("aria-expanded", "false");
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    toggleDropdown();
  });

  const dropdown = document.createElement("div");
  dropdown.id = "chat-preset-dropdown";
  dropdown.className = "chat-model-dropdown";
  dropdown.hidden = true;

  const list = document.createElement("ul");
  list.className = "chat-model-options";
  list.setAttribute("role", "listbox");

  const noneItem = document.createElement("li");
  noneItem.className = "chat-model-option";
  noneItem.setAttribute("role", "option");
  noneItem.dataset.value = "";
  const noneName = document.createElement("span");
  noneName.className = "chat-model-option-name";
  noneName.textContent = "None";
  noneItem.appendChild(noneName);
  noneItem.addEventListener("click", () => pickPreset(""));
  list.appendChild(noneItem);

  for (const p of presets) {
    const item = document.createElement("li");
    item.className = "chat-model-option";
    item.setAttribute("role", "option");
    item.dataset.value = p.name;
    const name = document.createElement("span");
    name.className = "chat-model-option-name";
    name.textContent = p.name;
    item.appendChild(name);
    item.addEventListener("click", () => pickPreset(p.name));
    list.appendChild(item);
  }

  dropdown.appendChild(list);
  container.append(btn, dropdown);
  renderComboButton();
  updateSelectedOption();
}

function updateSelectedOption() {
  const active = getActivePreset();
  const options = document.querySelectorAll("#chat-preset-dropdown .chat-model-option");
  for (const opt of options) {
    opt.classList.toggle("chat-model-option--selected", opt.dataset.value === active);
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
  renderDropdown(presets);
  select.addEventListener("change", () => {
    setActivePreset(select.value);
    renderComboButton();
    updateSelectedOption();
  });
}

function onDocClick(ev) {
  if (!dropdownOpen) return;
  const wrap = document.getElementById("chat-preset-wrap");
  if (wrap && wrap.contains(ev.target)) return;
  closeDropdown();
}

function onDocKey(ev) {
  if (ev.key === "Escape" && dropdownOpen) closeDropdown();
}

function initPromptPresets() {
  void populate();
  document.addEventListener("click", onDocClick);
  document.addEventListener("keydown", onDocKey);
}

window.addEventListener("app-shell-mounted", initPromptPresets);
window.addEventListener("nagent:composer-mounted", initPromptPresets);
initPromptPresets();

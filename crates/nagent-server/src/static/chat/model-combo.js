import { lazyEl } from "/static/chat/dom.js";
import { saveSelectedModel } from "/static/chat-sessions.js";

const modelEl = lazyEl("chat-model");
export const modelBtnEl = lazyEl("chat-model-btn");
export const modelDropdownEl = lazyEl("chat-model-dropdown");
export const modelFilterEl = lazyEl("chat-model-filter");
export const modelOptionsEl = lazyEl("chat-model-options");
let _modelComboWired = false;

function modelLabelFor(fullId) {
  const opt = Array.from(modelEl.options).find((o) => o.value === fullId);
  return opt ? opt.textContent : fullId;
}

export function syncModelButton() {
  if (window.__nagentModelCombo) {
    window.__nagentModelCombo.sync();
    return;
  }
  if (modelBtnEl) modelBtnEl.textContent = modelEl.value ? modelLabelFor(modelEl.value) : "(no models)";
}

function closeModelDropdown() {
  if (window.__nagentModelCombo) {
    window.__nagentModelCombo.close();
    return;
  }
  if (modelDropdownEl) modelDropdownEl.hidden = true;
  if (modelBtnEl) modelBtnEl.setAttribute("aria-expanded", "false");
}

function filterModelOptions() {
  const q = (modelFilterEl?.value || "").trim().toLowerCase();
  if (!modelOptionsEl) return;
  for (const item of Array.from(modelOptionsEl.querySelectorAll("li.chat-model-option"))) {
    const hay = `${item.textContent} ${item.dataset.provider || ""} ${item.dataset.providerLabel || ""}`.toLowerCase();
    item.hidden = q !== "" && !hay.includes(q);
  }
  for (const gh of Array.from(modelOptionsEl.querySelectorAll("li.chat-model-group"))) {
    const groupItems = Array.from(modelOptionsEl.querySelectorAll(`li.chat-model-option[data-group="${gh.dataset.group}"]`));
    gh.hidden = groupItems.every((i) => i.hidden);
  }
}

function selectModel(fullId) {
  modelEl.value = fullId;
  saveSelectedModel(fullId);
  syncModelButton();
  closeModelDropdown();
  modelEl.dispatchEvent(new Event("change"));
}

export function wireModelCombo() {
  if (window.__nagentModelCombo || _modelComboWired || !modelBtnEl || !modelDropdownEl) return;
  _modelComboWired = true;
  modelBtnEl.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const open = modelDropdownEl.hidden;
    modelDropdownEl.hidden = !open;
    modelBtnEl.setAttribute("aria-expanded", String(open));
    if (open && modelFilterEl) {
      modelFilterEl.value = "";
      filterModelOptions();
      modelFilterEl.focus();
    }
  });
  document.addEventListener("click", (ev) => {
    if (!modelDropdownEl.hidden && !modelDropdownEl.contains(ev.target) && ev.target !== modelBtnEl) {
      closeModelDropdown();
    }
  });
  if (modelFilterEl) modelFilterEl.addEventListener("input", filterModelOptions);
  if (modelOptionsEl) {
    modelOptionsEl.addEventListener("click", (ev) => {
      const item = ev.target?.closest?.("li.chat-model-option");
      if (item && item.dataset.fullId) selectModel(item.dataset.fullId);
    });
  }
}

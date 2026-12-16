import { exportCurrentTranscript } from "/static/app.js";
import { feature } from "/static/chat/features.js";
import { mode } from "/static/mode.js";

const $ = (id) => document.getElementById(id);

const modal       = $("shortcuts-modal");
const modalClose  = $("shortcuts-modal-close");
const modalBody   = modal ? modal.querySelector(".shortcuts-modal-body") : null;

const recordBtn   = $("record-btn");

let closeTimer = null;

function openModal() {
  if (!modal) return;

  if (closeTimer) {
    clearTimeout(closeTimer);
    closeTimer = null;
  }
  modal.classList.remove("is-closing");
  modal.removeAttribute("hidden");
  modal.setAttribute("aria-hidden", "false");

  (modalClose || modalBody)?.focus?.();
}

function closeModal() {
  if (!modal || modal.hasAttribute("hidden")) return;

  if (modal.classList.contains("is-closing")) return;
  const finish = () => {
    closeTimer = null;
    modal.setAttribute("hidden", "");
    modal.classList.remove("is-closing");
    modal.setAttribute("aria-hidden", "true");
  };
  if (globalThis.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    finish();
    return;
  }
  modal.classList.add("is-closing");
  closeTimer = setTimeout(finish, 260);
}

function isTypingTarget(target) {
  if (!target) return false;
  const tag = target.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (target.isContentEditable) return true;
  return false;
}

document.addEventListener("keydown", (e) => {
  if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey
      && !e.isComposing && !isTypingTarget(e.target)) {
    e.preventDefault();
    openModal();
    return;
  }

  if (e.key === "Escape" && modal && !modal.hasAttribute("hidden")) {
    const active = document.activeElement;
    const inTextarea = active && active.tagName === "TEXTAREA";
    if (!inTextarea) {
      e.preventDefault();
      closeModal();
      return;
    }
  }

  if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey
      && (e.key === "s" || e.key === "S")
      && !isTypingTarget(e.target)) {
    e.preventDefault();
    exportCurrentTranscript();
    return;
  }

  if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey
      && (e.key === "R" || e.key === "r")
      && !isTypingTarget(e.target)) {
    const current = mode.current();
    if (current !== "transcript") return;
    if (!feature("stt")) return;
    e.preventDefault();
    recordBtn?.click();
    return;
  }
});

if (modal) {
  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeModal();
  });
  modalClose?.addEventListener("click", closeModal);
}

export const shortcuts = { open: openModal, close: closeModal };
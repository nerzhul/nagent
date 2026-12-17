import { getPlanMode, setPlanMode } from "/static/chat/plan-mode.js";
import { isWired, markWired } from "/static/wired.js";

const $ = (id) => document.getElementById(id);

function closeModeMenu() {
  const menu = $("chat-mode-menu");
  const btn = $("chat-mode-btn");
  if (menu) menu.hidden = true;
  if (btn) btn.setAttribute("aria-expanded", "false");
}

function renderMode() {
  const plan = getPlanMode();
  const btn = $("chat-mode-btn");
  if (btn) {
    const applyIcon = $("chat-mode-icon-apply");
    const planIcon = $("chat-mode-icon-plan");
    if (applyIcon) applyIcon.hidden = plan;
    if (planIcon) planIcon.hidden = !plan;
    btn.title = plan
      ? "Plan mode — the toolset is read-only until you switch back to Apply"
      : "Apply mode — switch to Plan to restrict the toolset to read-only tools";
    btn.classList.toggle("chat-icon-btn--active", plan);
  }
  const menu = $("chat-mode-menu");
  if (!menu) return;
  for (const item of menu.querySelectorAll("[data-mode]")) {
    const active = (item.dataset.mode === "plan") === plan;
    item.setAttribute("aria-checked", active ? "true" : "false");
    item.classList.toggle("is-active", active);
  }
}

function wireMode() {
  const btn = $("chat-mode-btn");
  if (!btn || isWired(btn)) return;
  markWired(btn);
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const menu = $("chat-mode-menu");
    if (!menu) return;
    const open = menu.hidden;
    menu.hidden = !open;
    btn.setAttribute("aria-expanded", open ? "true" : "false");
  });
  const menu = $("chat-mode-menu");
  if (menu) {
    for (const item of menu.querySelectorAll("[data-mode]")) {
      item.addEventListener("click", async () => {
        closeModeMenu();
        const wantPlan = item.dataset.mode === "plan";
        if (wantPlan === getPlanMode()) return;
        if (!wantPlan) {
          const ok = await window.nagentConfirm(
            "Switch to Apply mode? The model will be able to write files, run commands and mutate external services. Plan mode keeps the session read-only.",
            { confirmLabel: "Switch to Apply" },
          );
          if (!ok) return;
        }
        setPlanMode(wantPlan);
      });
    }
  }
  document.addEventListener("click", (ev) => {
    const wrap = $("chat-mode-wrap");
    if (wrap && !wrap.contains(ev.target)) closeModeMenu();
  });
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") closeModeMenu();
  });
  document.addEventListener("nagent:plan-mode-changed", renderMode);
  renderMode();
}

if (document.getElementById("chat-mode-btn")) wireMode();
window.addEventListener("app-shell-mounted", wireMode);

import { watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store } from "/static/store.js";
import { isWired, markWired } from "/static/wired.js";
import { HISTORY_CAP, loadHistory } from "/static/chat-sessions.js";
import { searchServerMessages } from "/static/chat/server-sync.js";

let barEl = null;
let inputEl = null;
let countEl = null;
let prevBtn = null;
let nextBtn = null;
let fullBtn = null;
let closeBtn = null;
let toggleBtn = null;
let matches = [];
let matchIndex = -1;
let applying = false;

function host() {
  return document.getElementById("chat-messages");
}

function currentQuery() {
  return (inputEl?.value || "").trim().toLowerCase();
}

function bubbleText(el) {
  return (el.textContent || "").toLowerCase();
}

function clearFilterClasses() {
  const h = host();
  if (!h) return;
  for (const el of h.querySelectorAll(".chat-message")) {
    el.classList.remove("chat-message--dimmed", "chat-message--match", "chat-message--current-match");
  }
}

function applyFilter() {
  const h = host();
  if (!h) return;
  const q = currentQuery();
  matches = [];
  matchIndex = -1;
  clearFilterClasses();
  if (!q) {
    updateCount();
    updateNav();
    updateFullButton();
    return;
  }
  applying = true;
  for (const el of h.querySelectorAll(".chat-message")) {
    if (bubbleText(el).includes(q)) {
      el.classList.add("chat-message--match");
      matches.push(el);
    } else {
      el.classList.add("chat-message--dimmed");
    }
  }
  applying = false;
  if (matches.length > 0) {
    matchIndex = matches.length - 1;
    highlightCurrent();
  }
  updateCount();
  updateNav();
  updateFullButton();
}

function highlightCurrent() {
  const h = host();
  if (!h) return;
  for (const el of h.querySelectorAll(".chat-message--current-match")) {
    el.classList.remove("chat-message--current-match");
  }
  const el = matches[matchIndex];
  if (!el) return;
  el.classList.add("chat-message--current-match");
  el.scrollIntoView({ block: "center", behavior: "smooth" });
}

function updateCount() {
  if (!countEl) return;
  const q = currentQuery();
  if (!q) {
    countEl.textContent = "";
    return;
  }
  if (matches.length === 0) {
    countEl.textContent = "No matches";
    return;
  }
  countEl.textContent = `${matchIndex + 1}/${matches.length}`;
}

function updateNav() {
  const has = matches.length > 0;
  if (prevBtn) prevBtn.disabled = !has;
  if (nextBtn) nextBtn.disabled = !has;
}

function updateFullButton() {
  if (!fullBtn) return;
  const q = currentQuery();
  if (!q) {
    fullBtn.hidden = true;
    return;
  }
  const sid = store.chat.sessionId || "";
  const atCap = sid && loadHistory(sid).length >= HISTORY_CAP;
  fullBtn.hidden = !(atCap || matches.length === 0);
}

function step(delta) {
  if (matches.length === 0) return;
  matchIndex = (matchIndex + delta + matches.length) % matches.length;
  highlightCurrent();
  updateCount();
}

function closeFilter() {
  if (!inputEl) return;
  inputEl.value = "";
  if (closeBtn) closeBtn.hidden = true;
  applyFilter();
  inputEl.focus();
}

function setToggleState(open) {
  if (toggleBtn) toggleBtn.setAttribute("aria-expanded", open ? "true" : "false");
}

function openFilter() {
  if (!barEl) return;
  barEl.hidden = false;
  setToggleState(true);
  if (inputEl) {
    inputEl.focus();
    inputEl.select();
  }
}

function hideFilter() {
  closeFilter();
  if (barEl) barEl.hidden = true;
  setToggleState(false);
}

function toggleFilter() {
  if (barEl && !barEl.hidden) hideFilter();
  else openFilter();
}

function mergeServerMatches(records) {
  const h = host();
  if (!h || !Array.isArray(records) || records.length === 0) return false;
  const byId = new Map();
  for (const m of store.chat.messages) {
    if (m && m.id) byId.set(m.id, m);
  }
  let added = 0;
  for (const r of records) {
    if (!r || !r.id || byId.has(r.id)) continue;
    byId.set(r.id, {
      id: r.id,
      role: r.role,
      content: r.content,
      ts: Date.parse(r.ts) || Date.now(),
      model: r.model ?? undefined,
      version: r.version ?? 1,
      reasoning: r.reasoning ?? undefined,
      sessionId: store.chat.sessionId || null,
    });
    added += 1;
  }
  if (added === 0) return false;
  const merged = [...byId.values()].sort((a, b) => (a.ts || 0) - (b.ts || 0));
  store.chat.messages = merged;
  store.chat.rev += 1;
  return true;
}

async function searchFullHistory() {
  const q = currentQuery();
  const sid = store.chat.sessionId || "";
  if (!q || !sid) return;
  fullBtn.disabled = true;
  const records = await searchServerMessages(sid, q);
  fullBtn.disabled = false;
  const merged = mergeServerMatches(records || []);
  if (!merged) return;
  await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  applyFilter();
}

function wireOnce() {
  barEl = document.getElementById("chat-filter-bar");
  if (!barEl || isWired(barEl)) return;
  markWired(barEl);
  inputEl = document.getElementById("chat-filter-input");
  countEl = document.getElementById("chat-filter-count");
  prevBtn = document.getElementById("chat-filter-prev");
  nextBtn = document.getElementById("chat-filter-next");
  fullBtn = document.getElementById("chat-filter-full");
  closeBtn = document.getElementById("chat-filter-close");

  let debounce = null;
  inputEl.addEventListener("input", () => {
    if (closeBtn) closeBtn.hidden = inputEl.value.trim() === "";
    if (debounce) clearTimeout(debounce);
    debounce = setTimeout(applyFilter, 120);
  });
  inputEl.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === "Escape") {
      e.preventDefault();
      hideFilter();
    }
  });
  if (prevBtn) prevBtn.addEventListener("click", () => step(-1));
  if (nextBtn) nextBtn.addEventListener("click", () => step(1));
  if (fullBtn) fullBtn.addEventListener("click", () => void searchFullHistory());
  if (closeBtn) closeBtn.addEventListener("click", closeFilter);

  toggleBtn = document.getElementById("chat-filter-toggle");
  if (toggleBtn) {
    toggleBtn.addEventListener("click", toggleFilter);
    setToggleState(!barEl.hidden);
  }

  document.addEventListener("keydown", (e) => {
    if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey) return;
    const active = document.activeElement;
    const tag = active ? active.tagName : "";
    if (tag === "INPUT" || tag === "TEXTAREA" || (active && active.isContentEditable)) return;
    const view = document.getElementById("view-discussion");
    if (!view || view.hidden) return;
    e.preventDefault();
    openFilter();
  });

  const h = host();
  if (h && typeof MutationObserver === "function") {
    let raf = null;
    const observer = new MutationObserver(() => {
      if (!currentQuery() || applying) return;
      if (raf) cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        raf = null;
        applyFilter();
      });
    });
    observer.observe(h, { childList: true, subtree: true });
  }

  watch(
    () => store.chat.sessionId,
    () => {
      if (inputEl) inputEl.value = "";
      if (closeBtn) closeBtn.hidden = true;
      if (barEl) barEl.hidden = true;
      setToggleState(false);
      matches = [];
      matchIndex = -1;
      updateCount();
      updateNav();
      updateFullButton();
    },
  );
}

window.addEventListener("app-shell-mounted", wireOnce);
wireOnce();
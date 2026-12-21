import { watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store } from "/static/store.js";
import { markdownToHtml } from "/static/vue-components.js";
import { getPlanMode, setPlanMode } from "/static/chat/plan-mode.js";
import { streamReply } from "/static/chat/stream.js";
import { appendTurnChild } from "/static/chat/turn-blocks.js";

let specs = [];
let sid = null;
let openId = null;
const docs = new Map();

const REVIEW_STAGES = new Set(["spec_review", "plan_review", "tasks_review"]);

function specsBtn() {
  return document.getElementById("chat-specs-btn");
}
function popEl() {
  return document.getElementById("chat-specs-pop");
}

function pendingGates() {
  return specs.filter((s) => REVIEW_STAGES.has(s.stage));
}

function stageText(stage) {
  return String(stage || "").replace(/_/g, " ");
}

function render() {
  const gates = pendingGates();
  specsBtn()?.classList.toggle("has-items", Boolean(sid) && specs.length > 0);
  const badge = document.getElementById("chat-specs-btn-badge");
  if (badge) {
    badge.textContent = String(gates.length);
    badge.hidden = !(sid && gates.length > 0);
  }
  renderPop();
}

function buildList() {
  const target = document.getElementById("chat-specs-pop-list");
  if (!target) return;
  target.textContent = "";
  if (!specs.length) {
    const li = document.createElement("li");
    li.className = "chat-specs-item is-empty";
    const text = document.createElement("span");
    text.textContent =
      "No spec in this session yet — ask the assistant to spec out a feature (spec → plan → tasks, each gate yours).";
    li.append(text);
    target.append(li);
    return;
  }
  for (const s of specs) {
    const li = document.createElement("li");
    li.className = "chat-specs-item";
    const title = document.createElement("button");
    title.type = "button";
    title.className = "chat-specs-item-title";
    title.textContent = s.title || "(untitled)";
    title.addEventListener("click", () => openDoc(s.id));
    const stage = document.createElement("span");
    stage.className = "chat-specs-stage";
    if (REVIEW_STAGES.has(s.stage)) stage.classList.add("is-gate");
    stage.textContent = stageText(s.stage);
    li.append(title, stage);
    target.append(li);
  }
}

async function openDoc(id) {
  openId = id;
  renderPop();
  if (docs.has(id)) return;
  docs.set(id, null);
  try {
    const resp = await fetch(`/api/specs/${encodeURIComponent(id)}/document`, {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (resp.ok) {
      docs.set(id, await resp.json());
    } else {
      docs.set(id, { error: `document unavailable (${resp.status})` });
    }
  } catch (_e) {
    docs.set(id, { error: "document unavailable" });
  }
  renderPop();
}

function showError(text) {
  const api = window.nagentAuth;
  if (api && typeof api.showError === "function") api.showError(text);
  else console.warn(text);
}

async function decide(spec, decision) {
  try {
    const resp = await fetch(`/api/specs/${encodeURIComponent(spec.id)}/decide`, {
      method: "POST",
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/json",
        ...(window.nagentAuth?.csrfHeaders?.() || {}),
      },
      body: JSON.stringify({ decision }),
    });
    if (!resp.ok) {
      const body = await resp.json().catch(() => ({}));
      showError(body?.error || `decision failed (${resp.status})`);
      return false;
    }
    document
      .querySelectorAll(`.chat-spec-gate-card[data-spec-id="${CSS.escape(spec.id || "")}"]`)
      .forEach((el) => el.remove());
    await hydrate();
    return true;
  } catch (e) {
    showError(String((e && e.message) || e));
    return false;
  }
}

async function approveAndContinue(spec) {
  const ok = await decide(spec, "approve");
  if (!ok) return;
  if (!specs.find((s) => s.id === spec.id)) return;
  if (spec.stage === "tasks_review") {
    setPlanMode(false);
    void streamReply(
      sid,
      "The human approved the task list — this spec is now tasked. Implement the approved tasks in the session worktree, step by step.",
    );
  } else {
    setPlanMode(true);
    void streamReply(
      sid,
      "The human approved the spec gate. Continue the spec-first loop: draft the next section now with spec_write, then request_review when it is ready.",
    );
  }
}

function renderGateActions(container, spec) {
  if (!container) return;
  container.textContent = "";
  if (!REVIEW_STAGES.has(spec.stage)) {
    container.hidden = true;
    return;
  }
  container.hidden = false;
  const mk = (label, cls, fn) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = cls;
    b.textContent = label;
    b.addEventListener("click", fn);
    return b;
  };
  const continueLabel =
    spec.stage === "tasks_review"
      ? "Approve & start implementation"
      : "Approve & continue";
  container.append(
    mk(continueLabel, "primary", () => approveAndContinue(spec)),
    mk("Approve", "ghost", () => decide(spec, "approve")),
    mk("Reject", "danger", () => decide(spec, "reject")),
  );
}

export function buildSpecGateCard(spec) {
  const card = document.createElement("div");
  card.className = "chat-spec-gate-card";
  card.dataset.specId = spec.id || "";

  const header = document.createElement("div");
  header.className = "chat-spec-gate-card__header";
  const glyph = document.createElement("span");
  glyph.className = "chat-spec-gate-card__glyph";
  glyph.textContent = "📋";
  const title = document.createElement("span");
  title.className = "chat-spec-gate-card__title";
  title.textContent = spec.title || "(untitled)";
  const stage = document.createElement("span");
  stage.className = "chat-spec-gate-card__stage";
  stage.textContent = stageText(spec.stage);
  header.append(glyph, title, stage);

  const actions = document.createElement("div");
  actions.className = "chat-spec-gate-card__actions";
  renderGateActions(actions, spec);

  card.append(header, actions);
  return card;
}

export function renderSpecGateCard(assistantEl, spec) {
  if (!assistantEl || !spec) return null;
  const existing = assistantEl.querySelector(
    `.chat-spec-gate-card[data-spec-id="${CSS.escape(spec.id || "")}"]`,
  );
  if (existing) existing.remove();
  const card = buildSpecGateCard(spec);
  appendTurnChild(assistantEl, card);
  return card;
}

function renderPop() {
  const pop = popEl();
  if (!pop || pop.hidden) return;
  const list = document.getElementById("chat-specs-pop-list");
  const doc = document.getElementById("chat-specs-pop-doc");
  const titleEl = document.getElementById("chat-specs-pop-title");
  const stageEl = document.getElementById("chat-specs-pop-stage");
  if (openId) {
    const spec = specs.find((s) => s.id === openId);
    if (!spec) {
      openId = null;
      renderPop();
      return;
    }
    if (list) list.hidden = true;
    if (doc) doc.hidden = false;
    const docTitle = document.getElementById("chat-specs-doc-title");
    if (docTitle) docTitle.textContent = spec.title || "";
    const body = document.getElementById("chat-specs-doc-body");
    if (body) {
      const cached = docs.get(openId);
      body.textContent = "";
      if (cached === undefined || cached === null) {
        const p = document.createElement("p");
        p.className = "chat-specs-doc-loading";
        p.textContent = "Loading…";
        body.append(p);
      } else if (cached.error) {
        const p = document.createElement("p");
        p.className = "chat-specs-doc-error";
        p.textContent = cached.error;
        body.append(p);
      } else {
        const div = document.createElement("div");
        div.innerHTML = markdownToHtml(cached.content || "");
        body.append(div);
      }
    }
    renderGateActions(document.getElementById("chat-specs-doc-gate"), spec);
    if (titleEl) titleEl.textContent = "Spec document";
    if (stageEl) {
      stageEl.textContent = stageText(spec.stage);
      stageEl.classList.toggle("is-gate", REVIEW_STAGES.has(spec.stage));
    }
  } else {
    if (doc) doc.hidden = true;
    if (list) list.hidden = false;
    buildList();
    if (titleEl) titleEl.textContent = `Specs (${specs.length})`;
    if (stageEl) {
      stageEl.textContent = "";
      stageEl.classList.remove("is-gate");
    }
  }
}

async function hydrate() {
  if (!sid) {
    specs = [];
    openId = null;
    docs.clear();
    if (specsBtn()) specsBtn().hidden = true;
    render();
    return;
  }
  const requested = sid;
  try {
    const resp = await fetch(
      `/api/specs?session_id=${encodeURIComponent(requested)}`,
      { credentials: "same-origin", headers: { Accept: "application/json" } },
    );
    if (sid !== requested) return;
    if (!resp.ok) {
      if (specsBtn()) specsBtn().hidden = true;
      specs = [];
      render();
      return;
    }
    const body = await resp.json();
    specs = Array.isArray(body && body.data) ? body.data : [];
    if (specsBtn()) specsBtn().hidden = false;
  } catch (_e) {
    if (sid !== requested) return;
    specs = [];
    if (specsBtn()) specsBtn().hidden = true;
  }
  const ids = new Set(specs.map((s) => s.id));
  for (const key of [...docs.keys()]) if (!ids.has(key)) docs.delete(key);
  if (openId && !ids.has(openId)) openId = null;
  render();
}

function onSessionChanged(next) {
  sid = next || null;
  openId = null;
  docs.clear();
  void hydrate();
}

function openPop() {
  const btn = specsBtn();
  const pop = popEl();
  if (!btn || !pop) return;
  pop.hidden = false;
  btn.setAttribute("aria-expanded", "true");
  void hydrate().then(() => renderPop());
}

function closePop() {
  const pop = popEl();
  const btn = specsBtn();
  if (pop) pop.hidden = true;
  if (btn) btn.setAttribute("aria-expanded", "false");
}

specsBtn()?.addEventListener("click", (ev) => {
  ev.stopPropagation();
  const pop = popEl();
  if (pop && !pop.hidden) closePop();
  else openPop();
});

document.getElementById("chat-specs-doc-back")?.addEventListener("click", () => {
  openId = null;
  renderPop();
});

document.addEventListener("click", (ev) => {
  const pop = popEl();
  if (!pop || pop.hidden) return;
  const btn = specsBtn();
  if (pop.contains(ev.target) || (btn && btn.contains(ev.target))) return;
  closePop();
});

document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Escape") return;
  const pop = popEl();
  if (!pop || pop.hidden) return;
  if (openId) openId = null;
  else closePop();
});

document.addEventListener("nagent:spec-stage", (ev) => {
  const detail = ev?.detail;
  if (!detail) return;
  if (detail.session_id && sid && detail.session_id !== sid) return;
  void hydrate();
  if (REVIEW_STAGES.has(detail.stage) && !getPlanMode()) setPlanMode(true);
});

document.addEventListener("nagent:session-switch", (ev) => {
  onSessionChanged(ev?.detail?.id || null);
});

watch(
  () => store.chat.sessionId,
  (next) => onSessionChanged(next),
);

window.addEventListener("app-shell-mounted", () => {
  onSessionChanged(store.chat.sessionId || null);
});

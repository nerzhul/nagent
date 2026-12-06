import { store, chatRuntime } from "/static/store.js";
import { messagesEl, findViewMessageByToolCall, bumpRev } from "/static/chat/messages.js";
import { loadHistory, saveHistory } from "/static/chat-sessions.js";
import {
  conditionEmoji,
  detectWeatherMode,
  extractCountFromSummary,
  formatDate,
  formatDayShort,
  formatLocal,
  formatLocalTimestamp,
  pickWeatherDays,
  safeNum,
  safeStr,
  sanitizeDenyReason,
  toolIcon,
  truncateSummary,
} from "/static/chat/text.js";
import { renderStoryPreviewCard } from "/static/chat/slash.js";

// Tool-call rendering cluster (6c-2): tool entries under the per-bubble
// footer, the inline approval card + deny popover, the paused-round UI,
// and the weather / story-preview widgets. Cross-module calls (stream
// state, session id, bubble buttons) go through the `chatRuntime.deps`
// wiring table filled by chat.js at boot, so this module has no
// circular imports.

const setStreamState = (...a) => chatRuntime.deps.setStreamState(...a);
const enqueueTurn = (...a) => chatRuntime.deps.enqueueTurn(...a);
const streamReply = (...a) => chatRuntime.deps.streamReply(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const ensureReplayButton = (...a) => chatRuntime.deps.ensureReplayButton(...a);
function inflight() { return chatRuntime.inflight; }

// 6c-3: the committed-bubble approval card dispatches this event; one
// listener here routes it to the decision path (which updates the
// history row AND the live store record so the view re-renders).
if (!document.__nagentToolDecisionWired) {
  document.__nagentToolDecisionWired = true;
  document.addEventListener("nagent:tool-decision", (e) => {
    const { toolCallId, toolName, kind, reason } = e.detail || {};
    if (toolCallId && kind) sendPermissionDecision(toolCallId, toolName || "", kind, reason || null);
  });
}

function syncToolResultToRecord(toolCallId, patch) {
  const rec = findViewMessageByToolCall(toolCallId);
  if (!rec) return;
  if (!rec.tool_results) rec.tool_results = {};
  rec.tool_results[toolCallId] = { ...(rec.tool_results[toolCallId] || {}), ...patch };
  bumpRev();
}

let denyPopoverSeq = 0;

function closeDenyReasonPopover() {
  document
    .querySelectorAll(".chat-approval-card__deny-popover")
    .forEach((el) => {
      if (typeof el._cleanup === "function") el._cleanup();
      el.remove();
    });
}

function openDenyReasonPopover(anchorEl, onConfirm) {
  closeDenyReasonPopover();
  const host =
    anchorEl.closest(".chat-approval-card, .chat-approval-modal") ||
    anchorEl.parentElement;
  if (!host) return;
  const seq = (denyPopoverSeq += 1);
  const popover = document.createElement("div");
  popover.className = "chat-approval-card__deny-popover";
  const choices = ["Données sensibles", "Mauvais moment", "Demander autrement"];
  const radios = choices.map((label) => {
    const row = document.createElement("label");
    row.className = "chat-approval-card__deny-option";
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = `deny-reason-${seq}`;
    radio.value = label;
    const text = document.createElement("span");
    text.textContent = label;
    row.appendChild(radio);
    row.appendChild(text);
    popover.appendChild(row);
    return radio;
  });
  const freeText = document.createElement("input");
  freeText.type = "text";
  freeText.className = "chat-approval-card__deny-input";
  freeText.maxLength = 500;
  freeText.placeholder = "Précision facultative…";
  popover.appendChild(freeText);
  const actions = document.createElement("div");
  actions.className = "chat-approval-card__deny-actions";
  const confirmBtn = document.createElement("button");
  confirmBtn.type = "button";
  confirmBtn.className =
    "chat-approval-card__button chat-approval-card__button--deny";
  confirmBtn.textContent = "Confirmer le refus";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "chat-approval-card__button";
  cancelBtn.textContent = "Annuler";
  actions.appendChild(confirmBtn);
  actions.appendChild(cancelBtn);
  popover.appendChild(actions);
  host.appendChild(popover);
  const anchorRect = anchorEl.getBoundingClientRect();
  const hostRect = host.getBoundingClientRect();
  popover.style.left = `${Math.max(0, anchorRect.left - hostRect.left)}px`;
  popover.style.top = `${anchorRect.bottom - hostRect.top + 4}px`;
  const onKeyDown = (e) => {
    if (e.key === "Escape") closeDenyReasonPopover();
  };
  const onDocClick = (e) => {
    if (popover.contains(e.target) || anchorEl.contains(e.target)) return;
    closeDenyReasonPopover();
  };
  popover._cleanup = () => {
    document.removeEventListener("keydown", onKeyDown);
    document.removeEventListener("click", onDocClick);
  };
  setTimeout(() => {
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("click", onDocClick);
  }, 0);
  confirmBtn.addEventListener("click", () => {
    const checked = radios.find((r) => r.checked);
    const free = freeText.value.trim();
    let reason = "";
    if (checked && free) reason = `${checked.value} — ${free}`;
    else if (checked) reason = checked.value;
    else if (free) reason = free;
    closeDenyReasonPopover();
    onConfirm(reason);
  });
  cancelBtn.addEventListener("click", () => {
    closeDenyReasonPopover();
  });
  freeText.focus();
}

export function appendApprovalCard(assistantEl, { toolCallId, toolName, prompt, args }) {
  if (!assistantEl) return null;
  // Replace any prior card for the same tool call (the `tool_result`
  // event can re-fire on rehydration; we don't want stacked cards).
  const existing = assistantEl.querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (existing) existing.remove();
  const card = document.createElement("div");
  card.className = "chat-approval-card";
  card.dataset.toolId = toolCallId;
  card.dataset.state = "pending";
  // The prompt payload carries a danger level; default to "low" so a
  // missing field still produces a visible (neutral) card.
  const danger = (prompt && prompt.danger) || "low";
  card.dataset.danger = danger;
  // Header line: icon + title + tool-name chip.
  const header = document.createElement("div");
  header.className = "chat-approval-card__header";
  const icon = document.createElement("span");
  icon.className = "chat-approval-card__icon";
  icon.textContent = danger === "high" ? "⛔" : (danger === "medium" ? "⚠️" : "🔐");
  const title = document.createElement("span");
  title.className = "chat-approval-card__title";
  title.textContent = (prompt && prompt.title) || "Autorisation requise";
  const toolChip = document.createElement("code");
  toolChip.className = "chat-approval-card__tool";
  toolChip.textContent = toolName;
  header.appendChild(icon);
  header.appendChild(title);
  header.appendChild(toolChip);
  card.appendChild(header);
  // Body — the human-readable explanation from the agent.
  if (prompt && prompt.body) {
    const body = document.createElement("p");
    body.className = "chat-approval-card__body";
    body.textContent = prompt.body;
    card.appendChild(body);
  }
  // Arguments (collapsed by default — the card stays compact and the
  // curious user can still inspect the call).
  if (args && Object.keys(args).length > 0) {
    const argsDetails = document.createElement("details");
    argsDetails.className = "chat-approval-card__args";
    const argsSummary = document.createElement("summary");
    argsSummary.textContent = "Arguments";
    argsDetails.appendChild(argsSummary);
    const argsPre = document.createElement("pre");
    argsPre.className = "chat-approval-card__args-pre";
    argsPre.textContent = JSON.stringify(args, null, 2);
    argsDetails.appendChild(argsPre);
    card.appendChild(argsDetails);
  }
  // Three action buttons — green / blue / red, matching the modal.
  const buttons = document.createElement("div");
  buttons.className = "chat-approval-card__buttons";
  const allow = document.createElement("button");
  allow.type = "button";
  allow.className = "chat-approval-card__button chat-approval-card__button--allow";
  allow.textContent = "✓ Autoriser";
  allow.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "allow");
  });
  const always = document.createElement("button");
  always.type = "button";
  always.className = "chat-approval-card__button chat-approval-card__button--always";
  always.textContent = "✓ Toujours pour cette session";
  always.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "always");
  });
  const forever = document.createElement("button");
  forever.type = "button";
  forever.className = "chat-approval-card__button chat-approval-card__button--forever";
  forever.textContent = "✓ Toujours autoriser";
  if (prompt && prompt.permanent_allowed === false) forever.hidden = true;
  forever.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "permanent");
  });
  const deny = document.createElement("button");
  deny.type = "button";
  deny.className = "chat-approval-card__button chat-approval-card__button--deny";
  deny.textContent = "✕ Refuser";
  deny.addEventListener("click", () => {
    openDenyReasonPopover(deny, (reason) => {
      sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
    });
  });
  buttons.appendChild(allow);
  buttons.appendChild(always);
  buttons.appendChild(forever);
  buttons.appendChild(deny);
  card.appendChild(buttons);
  // Post-decision summary line (hidden until the card flips to
  // `[data-state="decided"]`).
  const result = document.createElement("span");
  result.className = "chat-approval-card__result";
  card.appendChild(result);
  // Track on the bubble so `applyMarkdown`'s innerHTML reset can
  // re-mount the card (same pattern as `_weatherCards`). Drop any
  // replaced card from the tracker first so it is not re-mounted.
  assistantEl._approvalCards = (assistantEl._approvalCards || []).filter(
    (c) => c !== existing && c.dataset.toolId !== toolCallId,
  );
  assistantEl._approvalCards.push(card);
  // Insert just before the replay button so the visual flow reads
  // [tool trace] → [approval card] → [weather card] → [🔊]. When the
  // assistant bubble has no replay button yet (e.g. a paused round
  // that the user is still staring at), append to the tail.
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }
  return card;
}

export function setApprovalCardState(toolCallId, kind, toolName, reason = null) {
  closeDenyReasonPopover();
  const card = messagesEl().querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (!card) return;
  card.dataset.state = "decided";
  const result = card.querySelector(".chat-approval-card__result");
  if (!result) return;
  result.className = "chat-approval-card__result";
  if (kind === "allow") {
    result.classList.add("chat-approval-card__result--allow");
    result.textContent = "✓ Action autorisée";
  } else if (kind === "always") {
    result.classList.add("chat-approval-card__result--always");
    result.textContent = `✓ Toujours autoriser \`${toolName}\` pour cette session`;
  } else if (kind === "permanent") {
    result.classList.add("chat-approval-card__result--forever");
    result.textContent = "✓ Toujours autorisé `" + toolName + "` — révocable dans Réglages → Outils";
  } else if (kind === "deny") {
    result.classList.add("chat-approval-card__result--deny");
    if (reason) {
      const short = reason.length > 80 ? `${reason.slice(0, 80)}…` : reason;
      result.textContent = `✕ Action refusée — ${short}`;
    } else {
      result.textContent = "✕ Action refusée";
    }
  }
}

export function describeTool(name, args, resultSummary) {
  if (name === "get_datetime") {
    const iso = args && typeof args === "object" ? args.iso : null;
    const tz = args && typeof args === "object" ? args.timezone : null;
    if (iso) {
      return `Maintenant : ${formatLocal(iso, tz)}`;
    }
    return "Date / heure actuelle";
  }
  if (name === "caldav_list_events") {
    const start = args && typeof args === "object" ? args.start : null;
    const end = args && typeof args === "object" ? args.end : null;
    if (start && end) {
      const count = extractCountFromSummary(resultSummary);
      const n = count != null ? `${count} événement(s) ` : "événements ";
      return `${n}du ${formatDate(start)} au ${formatDate(end)}`;
    }
    return "Liste des événements CalDAV";
  }
  if (name === "caldav_get_event") {
    return "Lecture d'un événement CalDAV";
  }
  if (name === "caldav_create_event") {
    const summary = args && typeof args === "object" ? args.summary : null;
    return summary ? `Créer « ${summary} »` : "Créer un événement";
  }
  if (name === "web_fetch") {
    const url = args && typeof args === "object" ? args.url : null;
    return url ? String(url) : "Visiter une URL";
  }
  if (name === "wikipedia") {
    const query = args && typeof args === "object" ? args.query : null;
    return query ? `Recherche : « ${query} »` : "Recherche Wikipédia";
  }
  if (name === "calculate") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Calcul : ${expr}` : "Calcul";
  }
  if (name === "unit_convert") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Conversion : ${expr}` : "Conversion d'unités";
  }
  if (name === "get_weather") {
    const loc = args && typeof args === "object" ? args.location : null;
    return loc ? `Météo : ${loc}` : "Météo (carte ci-dessus)";
  }
  if (name === "shortcut_create_story") {
    const storyName = args && typeof args === "object" ? args.name : null;
    const isPreview = args && typeof args === "object" && args.preview === true;
    if (isPreview) return storyName ? `Aperçu : « ${storyName} »` : "Aperçu de story";
    return storyName ? `Créer : « ${storyName} »` : "Créer une story";
  }
  if (name === "dictionary") {
    const word = args && typeof args === "object" ? args.word : null;
    return word ? `Définition : ${word}` : "Définition";
  }
  if (name === "get_stock_quote") {
    const sym = args && typeof args === "object" ? args.symbol : null;
    return sym ? `Cours : ${sym}` : "Cours de bourse";
  }
  if (name === "x_timeline") {
    return "Timeline X (abonnements)";
  }
  if (name === "read_document") {
    return "Lecture d'un document";
  }
  if (name === "config_doc") {
    return "Catalogue de services";
  }
  return name || "Outil";
}

export function ensureToolsFooter(assistantEl) {
  if (!assistantEl) return null;
  let footer = assistantEl._toolsFooterEl;
  if (footer && footer.isConnected) return footer;
  footer = document.createElement("details");
  footer.className = "chat-message__tools-summary";
  footer.open = true;
  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-message__tools-icon";
  icon.textContent = "\u{1F6E0}";
  const label = document.createElement("span");
  label.className = "chat-message__tools-label";
  label.textContent = "Outils utilisés";
  const status = document.createElement("span");
  status.className = "chat-message__tools-status";
  status.textContent = "…";
  summary.appendChild(icon);
  summary.appendChild(label);
  summary.appendChild(status);
  footer.appendChild(summary);
  const list = document.createElement("div");
  list.className = "chat-message__tools-list";
  footer.appendChild(list);
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(footer, replayBtn);
  } else {
    assistantEl.appendChild(footer);
  }
  assistantEl._toolsFooterEl = footer;
  footer._listEl = list;
  return footer;
}

export function updateToolsSummaryLabel(footer) {
  if (!footer) return;
  const list = footer._listEl;
  const entries = list ? list.querySelectorAll(".chat-message__tool-entry") : [];
  let pending = 0;
  entries.forEach((entry) => {
    if (entry.dataset.state === "needs-approval" || entry.dataset.state === "pending") {
      pending += 1;
    }
  });
  const label = footer.querySelector(".chat-message__tools-label");
  const status = footer.querySelector(".chat-message__tools-status");
  const count = entries.length;
  if (label) {
    label.textContent = count <= 1
      ? "1 outil utilisé"
      : `${count} outils utilisés`;
  }
  if (status) {
    status.textContent = pending > 0
      ? `· ${pending} en attente d'autorisation`
      : (count > 0 ? "✓" : "…");
  }
}

export function appendToolBubble(
  sessionId,
  { id, name, args, index },
  assistantEl,
) {
  if (assistantEl && id) {
    const existing = assistantEl.querySelector(
      `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"]`,
    );
    if (existing) return existing;
  }
  const footer = ensureToolsFooter(assistantEl);
  const list = footer ? footer._listEl : null;
  const entry = document.createElement("details");
  entry.className = "chat-message__tool-entry chat-message__tool-usage";
  entry.dataset.toolId = id;
  entry.dataset.toolName = name;
  entry.dataset.state = "pending";
  entry.open = false;

  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-tool-icon";
  icon.textContent = toolIcon(name);
  const nameEl = document.createElement("span");
  nameEl.className = "chat-tool-name";
  nameEl.textContent = name;
  const statusEl = document.createElement("span");
  statusEl.className = "chat-tool-status";
  statusEl.textContent = "⏳";
  const captionEl = document.createElement("span");
  captionEl.className = "chat-tool-caption";
  captionEl.textContent = describeTool(name, args);
  summary.appendChild(icon);
  summary.appendChild(nameEl);
  summary.appendChild(statusEl);
  summary.appendChild(captionEl);
  entry.appendChild(summary);

  const body = document.createElement("div");
  body.className = "chat-tool-body";
  const argsDetails = document.createElement("details");
  argsDetails.className = "chat-tool-args";
  const argsSummary = document.createElement("summary");
  argsSummary.textContent = "Arguments";
  argsDetails.appendChild(argsSummary);
  const argsPre = document.createElement("pre");
  argsPre.textContent = JSON.stringify(args ?? {}, null, 2);
  argsDetails.appendChild(argsPre);
  body.appendChild(argsDetails);
  const resultDetails = document.createElement("details");
  resultDetails.className = "chat-tool-result";
  const resultSummary = document.createElement("summary");
  resultSummary.textContent = "Résultat";
  resultDetails.appendChild(resultSummary);
  const resultPre = document.createElement("pre");
  resultPre.textContent = "…";
  resultDetails.appendChild(resultPre);
  body.appendChild(resultDetails);
  entry.appendChild(body);

  if (list) {
    list.appendChild(entry);
  } else if (assistantEl) {
    const replayBtn = assistantEl.querySelector(".chat-message-replay");
    if (replayBtn) {
      assistantEl.insertBefore(entry, replayBtn);
    } else {
      assistantEl.appendChild(entry);
    }
  } else {
    messagesEl().appendChild(entry);
  }
  entry._resultPre = resultPre;
  entry._captionEl = captionEl;
  entry._statusEl = statusEl;
  entry._argsPre = argsPre;

  // Back-compat: many older paths still look up
  // `details.chat-message__tool-usage[data-tool-id]`. The new entry
  // carries both class names (see above) so those lookups continue
  // to find the entry. The wrapper element returned today is the
  // entry itself (NOT the assistant bubble footer), matching the
  // previous contract of the function.
  if (assistantEl && !assistantEl._toolUsageEls) {
    assistantEl._toolUsageEls = [];
  }
  if (assistantEl) {
    assistantEl._toolUsageEls.push(entry);
  }
  messagesEl().scrollTop = messagesEl().scrollHeight;
  updateToolsSummaryLabel(footer);

  const inf = inflight();
  if (sessionId && assistantEl?.classList?.contains("chat-assistant")
      && inf && inf.sessionId === sessionId) {
    setAssistantToolPending(assistantEl, true);
  }

  if (sessionId && !entry.dataset.persisted) {
    entry.dataset.persisted = "1";
    const h = loadHistory(sessionId);
    const last = h[h.length - 1];
    if (last && last.role === "assistant"
        && !last.tool_calls && (last.content == null || last.content === "")) {
      last.tool_calls = [{
        id,
        type: "function",
        function: { name, arguments: JSON.stringify(args || {}) },
      }];
      h[h.length - 1] = last;
    } else {
      h.push({
        role: "assistant",
        content: "",
        tool_calls: [{
          id,
          type: "function",
          function: { name, arguments: JSON.stringify(args || {}) },
        }],
        ts: Date.now(),
      });
    }
    saveHistory(sessionId, h);
  }
  return entry;
}

export function resolveToolBubble(
  sessionId,
  { id, name, ok, summary, content, needs_approval, prompt, decision = null },
) {
  const entries = id
    ? messagesEl().querySelectorAll(
        `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"], ` +
        `details.chat-message__tool-usage[data-tool-id="${CSS.escape(id)}"]`,
      )
    : [];
  for (const entry of entries) {
    const div = entry; // back-compat alias — old code reads "div"
    const statusEl = entry._statusEl || entry.querySelector(".chat-tool-status");
    const captionEl = entry._captionEl || entry.querySelector(".chat-tool-caption");
    const resultPre = entry._resultPre || entry.querySelector(".chat-tool-result pre");
    if (resultPre) resultPre.textContent = String(content ?? "");
    if (statusEl) {
      if (needs_approval) {
        statusEl.textContent = "⚠ Autorisation requise";
      } else if (ok) {
        statusEl.textContent = `✓ ${truncateSummary(summary)}`;
      } else {
        statusEl.textContent = `⚠ ${truncateSummary(summary)}`;
      }
    }
    if (captionEl) {
      captionEl.textContent = describeTool(name, guessArgs(entry), summary);
    }
    // If the user already decided on this tool (the entry carries a
    // `data-decision` attribute stamped by `sendPermissionDecision`),
    // honour that label instead of letting the synthetic
    // `ok=false` deny result flip the entry to "errored". A denied
    // tool is a user choice, not a tool error.
    const priorDecision = entry.dataset.decision || decision;
    if (needs_approval && !priorDecision) {
      entry.dataset.state = "needs-approval";
    } else if (priorDecision === "deny") {
      entry.dataset.state = "denied";
    } else if (priorDecision === "always") {
      entry.dataset.state = "approved-always";
    } else if (priorDecision === "permanent") {
      entry.dataset.state = "approved-permanent";
    } else {
      entry.dataset.state = ok ? "approved" : "errored";
    }

    if (needs_approval && prompt && !priorDecision) {
      // Render the inline approval card as a direct child of the
      // assistant bubble so the user does not have to expand a
      // collapsed tool trace to see the pending decision. The
      // three buttons route through `sendPermissionDecision`,
      // which dispatches the matching sentinel and collapses
      // the card. `guessArgs` reads back the JSON arguments from
      // the parent assistant `tool_calls[]` history row so the
      // card can show what the agent is about to do.
      const assistantEl = findAssistantBubble(entry);
      if (assistantEl) {
        appendApprovalCard(assistantEl, {
          toolCallId: id,
          toolName: name,
          prompt,
          args: guessArgs(entry),
        });
      }
    } else {
      // On tool error, no prose is going to stream after the tool
      // result, so collapse the wrapper now rather than waiting for
      // stream end.
      if (!ok) {
        entry.open = false;
        const assistantEl = findAssistantBubble(entry);
        if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
          setAssistantToolPending(assistantEl, false);
        }
      }
    }
    messagesEl().scrollTop = messagesEl().scrollHeight;

    if (ok && name === "get_weather") {
      try {
        const data = parseWeatherPayload(content);
        if (data) {
          const mode = detectWeatherMode(data);
          // The widget needs a "parent" node to anchor under;
          // today that was the inner `.chat-tool-bubble` div.
          // For back-compat we pass the entry itself (the new
          // layout's analogue). `renderWeatherWidget` walks up to
          // find the assistant bubble via `.closest(".chat-assistant")`,
          // so any node inside the bubble works.
          renderWeatherWidget(div, data, mode);
          const inf = inflight();
          if (inf && inf.sessionId === sessionId) {
            inf.weatherFinalizeEl = entry;
          } else if (entry?.parentElement) {
            const assistantEl = entry.parentElement.closest(".chat-assistant");
            if (assistantEl) finalizeAssistantForToolResult(entry, assistantEl);
          }
        }
      } catch (e) {
        console.warn("weather widget render failed:", e);
      }
    }

    if (ok && name === "shortcut_create_story") {
      try {
        const parsed = JSON.parse(content);
        if (parsed && parsed.data && parsed.data.preview === true) {
          renderStoryPreviewCard(div, parsed.data);
        }
      } catch (e) {
        console.warn("story preview render failed:", e);
      }
    }
    const footer = entry?.closest(".chat-message__tools-summary");
    updateToolsSummaryLabel(footer);
  }
  syncToolResultToRecord(id, {
    name: name || "",
    ok: ok === true,
    summary: summary || "",
    content: content == null ? "" : String(content),
    needs_approval: needs_approval === true,
    prompt: needs_approval ? prompt || null : null,
    decision: (entries[0] && entries[0].dataset.decision) || decision || undefined,
  });
  if (sessionId) {
    const h = loadHistory(sessionId);
    const row = {
      role: "tool",
      tool_call_id: id,
      name: name || "",
      content: content == null ? "" : String(content),
      summary: summary || "",
      needs_approval: needs_approval === true,
      prompt: needs_approval ? prompt || null : null,
      decision: (entries[0] && entries[0].dataset.decision) || decision || undefined,
      ts: Date.now(),
    };
    const idx = id
      ? h.findIndex((r) => r && r.role === "tool" && r.tool_call_id === id)
      : -1;
    if (idx !== -1) {
      if (row.decision == null) row.decision = h[idx].decision;
      h[idx] = { ...h[idx], ...row };
      if (h[idx].decision == null) delete h[idx].decision;
    } else {
      h.push(row);
    }
    saveHistory(sessionId, h);
  }
}

function guessArgs(entry) {
  if (!entry) return null;
  const id = entry.dataset.toolId;
  const name = entry.dataset.toolName;
  const assistantEl = entry.closest(".chat-assistant");
  const sid = assistantEl?.dataset?.sessionId;
  if (sid && id) {
    const h = loadHistory(sid);
    for (let i = h.length - 1; i >= 0; i -= 1) {
      const msg = h[i];
      if (msg && msg.role === "assistant" && Array.isArray(msg.tool_calls)) {
        const tc = msg.tool_calls.find((t) => t && t.id === id);
        if (tc && tc.function) {
          try {
            const parsed = JSON.parse(tc.function.arguments || "{}");
            return parsed;
          } catch (_e) {
            return null;
          }
        }
      }
    }
  }
  return name ? {} : null;
}

export function sendPermissionDecision(toolCallId, toolName, kind, reason = null) {
  let sentinel;
  if (kind === "allow") sentinel = `[APPROVE:${toolCallId}]`;
  else if (kind === "always") sentinel = `[APPROVE_ALWAYS:${toolName}]`;
  else if (kind === "permanent") sentinel = `[APPROVE_PERMANENT:${toolName}]`;
  else if (kind === "deny") {
    const cleanReason = reason ? sanitizeDenyReason(reason) : "";
    sentinel = cleanReason
      ? `[DENY:${toolCallId}|${cleanReason}]`
      : `[DENY:${toolCallId}]`;
  } else return;
  // Stamp the user's decision on the tool entry so the matching
  // `tool_result` event can preserve the decision label instead of
  // flipping the entry to "errored" when the synthetic deny result
  // arrives with `ok=false`.
  const entry = messagesEl().querySelector(
    `.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"], ` +
    `.chat-message__tool-usage[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (entry) {
    entry.dataset.decision = kind === "allow" ? "allow"
      : kind === "always" ? "always"
      : kind === "permanent" ? "permanent" : "deny";
    entry.dataset.state = kind === "deny" ? "denied"
      : kind === "always" ? "approved-always"
      : kind === "permanent" ? "approved-permanent" : "approved";
  }
  // Flip the inline approval card to its decided state so the
  // user sees an immediate visual confirmation. The card's
  // buttons are hidden by CSS once `[data-state="decided"]` is
  // set, so a double-click cannot dispatch two decisions.
  setApprovalCardState(toolCallId, kind, toolName, reason);
  // Clear the streaming UI in case the user clicked before the
  // `round_paused` SSE frame landed (or on a build where the
  // frame races the click). The loader and `--streaming` class
  // are removed here too, so a stale "..." never lingers after a
  // decision. `clearRoundPaused` is a no-op when no pause is
  // active, so calling it unconditionally is safe.
  clearRoundPaused();
  // Bypass `sendTypedMessage` / `submitUserTurn` so the sentinel
  // does NOT render a user bubble. The decision is already
  // visible on the tool entry's collapsed summary (the
  // `setApprovalCardState` flip above), so a second "✓ Action
  // autorisée" bubble would be a pure duplicate. The server
  // still receives the sentinel verbatim — `streamReply` posts
  // the raw text to `/v1/chat/completions`, and the server-side
  // parser (`llm::permission::parse_decision_prefix`) drives
  // the matching action. The LLM's follow-up reply (a one-line
  // "OK" or the tool's result) lands in a fresh assistant
  // bubble, which is the only chat-level feedback the user sees.
  const sid = activeSessionId();
  if (!sid) return;
  const h = loadHistory(sid);
  let decided = false;
  for (const row of h) {
    if (row && row.role === "tool" && row.tool_call_id === toolCallId) {
      row.needs_approval = false;
      row.decision = kind;
      decided = true;
    }
  }
  if (decided) saveHistory(sid, h);
  syncToolResultToRecord(toolCallId, { needs_approval: false, decision: kind });
  enqueueTurn(() => streamReply(sid, sentinel));
}

export function openApprovalModal(prompt, toolCallId, toolName) {
  const dialog = document.getElementById("chat-approval-modal");
  if (!dialog) return;
  // Populate the modal from the cached prompt payload.
  const titleEl = dialog.querySelector(".chat-approval-modal__title");
  const bodyEl = dialog.querySelector(".chat-approval-modal__body");
  if (titleEl) titleEl.textContent = prompt.title;
  if (bodyEl) bodyEl.textContent = prompt.body;
  // Danger level is carried in the prompt payload.
  const dangerEl = dialog.querySelector(".chat-approval-modal__danger");
  if (dangerEl) {
    dangerEl.textContent = prompt.danger;
  }
  dialog.classList.add("dialog");
  dialog.classList.add("chat-approval-modal");
  // Set the data attributes the render handlers read.
  dialog.dataset.promptTitle = prompt.title;
  dialog.dataset.promptBody = prompt.body;
  dialog.dataset.danger = prompt.danger;
  dialog.querySelector(".chat-approval-modal__tool-name").textContent =
    toolName;
  dialog.querySelector(".chat-approval-modal__button--allow").textContent =
    "✓ Autoriser";
  dialog.querySelector(".chat-approval-modal__button--always").textContent =
    "✓ Toujours pour cette session";
  dialog.querySelector(".chat-approval-modal__button--deny").textContent =
    "✕ Refuser";
  // Set the entry to pending before dispatching so the buttons are
  // visible and the modal stays open.
  const entry = document.querySelector(
    `.details.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"]`
  );
  if (entry) {
    entry.dataset.state = "pending";
    dialog.classList.add("dialog");
  }
  // Wire the three buttons to sendPermissionDecision and close on
  // ESC / backdrop click.
  const closeBtn = dialog.querySelector(".chat-approval-modal__button--deny");
  if (closeBtn) {
    closeBtn.addEventListener("click", () => {
      openDenyReasonPopover(closeBtn, (reason) => {
        dialog.dataset.state = "closed";
        dialog.classList.remove("dialog");
        sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
      });
    });
  }
  // The ESC key is handled by the browser's dialog default behavior
  // (close when the user presses Escape). We also intercept the
  // backdrop click so that the modal closes and a plain DENY
  // decision is sent (the deny button itself opens the reason
  // popover via its own listener above).
  dialog.addEventListener("click", (e) => {
    if (e.target === dialog) {
      sendPermissionDecision(toolCallId, toolName, "deny");
    }
  });
}
export function applyRoundPaused(evt) {
  const root = document.getElementById("chat-root") || document.body;
  root.dataset.paused = "true";
  store.chat.paused = true;
  store.chat.pauseReason = (evt && evt.reason) || "";
  // The server pauses on the FIRST gated call and silently drops the
  // other tool_calls of the round (tool_loop.rs "dropped silently").
  // Those entries would stay `data-state="pending"` forever, keeping
  // a stale "N en attente d'autorisation" in the footer even after
  // the user decides — mark them cancelled and refresh the count.
  // The gated entry itself is already "needs-approval" (its
  // tool_result frame arrived just before this one) and is skipped.
  const streamingAssistant = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (streamingAssistant) {
    streamingAssistant
      .querySelectorAll('.chat-message__tool-entry[data-state="pending"]')
      .forEach((entry) => {
        entry.dataset.state = "cancelled";
        const statusEl = entry._statusEl
          || entry.querySelector(".chat-tool-status");
        if (statusEl) statusEl.textContent = "⏸ interrompu (round en pause)";
      });
    updateToolsSummaryLabel(streamingAssistant._toolsFooterEl);
  }
  // The assistant bubble is mid-stream when the round halts: the
  // tool loop returned before the LLM could write a single token,
  // so the `.chat-loader` (the bouncing "…") sits inside the
  // bubble forever. The model isn't thinking — the round is
  // parked on the approval card. Strip the loader, drop the
  // `--streaming` class (so the replay / regenerate buttons
  // re-attach naturally when the next round lands), and clear
  // the streaming pill so the status row falls back to idle.
  const assistantEl = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
  }
  setStreamState(null);
  const userBubbles = messagesEl().querySelectorAll(
    ".chat-message.chat-user:not(.chat-message--error)",
  );
  const latest = userBubbles[userBubbles.length - 1];
  if (latest) {
    latest.classList.add("chat-message--paused");
    // Drop any prior pill — only one pause per user turn.
    latest.querySelectorAll(".chat-message-paused-pill").forEach((p) => p.remove());
    const pill = document.createElement("span");
    pill.className = "chat-message-paused-pill";
    pill.textContent = "⏸ En attente d'autorisation";
    pill.title = (evt && evt.reason) || "En attente d'autorisation";
    latest.appendChild(pill);
  }
}

export function clearRoundPaused() {
  const root = document.getElementById("chat-root") || document.body;
  delete root.dataset.paused;
  store.chat.paused = false;
  store.chat.pauseReason = "";
  messagesEl().querySelectorAll(".chat-message--paused").forEach((el) => {
    el.classList.remove("chat-message--paused");
  });
  messagesEl().querySelectorAll(".chat-message-paused-pill").forEach((p) => p.remove());
  // Symmetric with `applyRoundPaused`: strip the per-bubble loader
  // and the `--streaming` class so a stale "..." never lingers
  // after the user resolves the pause (whether by clicking a
  // decision button or by typing a new question). The next round
  // either drops the bubble (if the decision denies and the LLM
  // writes a short acknowledgment) or re-enters the streaming
  // path (if the decision approves and the tool runs), and both
  // paths expect a clean bubble.
  const assistantEl = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
  }
}

export function renderWeatherWidget(parentEl, data, mode) {
  if (!parentEl || !messagesEl().contains(parentEl)) return null;
  // Walk up to the enclosing tool `<details>` so the card can be
  // inserted as a SIBLING of the trace, not as a child. The
  // selector is intentionally broad (entry, legacy tool-usage, and
  // the inner `.chat-tool-bubble` div from older layouts) so a
  // back-compat alias or a stale call site still finds
  // the bubble. The literal substring
  // `parentEl.closest("details.chat-message__tool-usage")` is what
  // the static_assets tests assert on; keep it as the FIRST token
  // on its own line so the substring stays byte-for-byte.
  const details = parentEl.closest("details.chat-message__tool-usage")
    || parentEl.closest("details.chat-message__tool-entry")
    || parentEl.closest(".chat-tool-bubble");
  const assistantEl = details?.parentElement?.closest(".chat-assistant");
  if (!assistantEl) {
    // No enclosing assistant bubble — bail. Shouldn't happen for a
    // live tool bubble, but a test fixture could pass a detached one.
    return null;
  }
  // Idempotency: if a previous render already attached a card to
  // this assistant bubble (e.g. a session rehydration racing the
  // live stream), replace it in place rather than stacking
  // duplicates. The card is no longer the next sibling of the
  // tool-bubble div, so we look it up by tracked reference instead.
  const tracked = (assistantEl._weatherCards || []).find((c) => c && c.isConnected);
  if (tracked) tracked.remove();
  const card = buildWeatherCard(data, mode);
  if (!card) return null;
  // Insert as a sibling of the tool trace <details>, before the
  // replay button so the visual flow reads: [prose/hint] → [tool
  // trace] → [weather card] → [🔊]. The card stays visible when the
  // tool trace is collapsed because it sits OUTSIDE the `<details>`.
  // Fall back to a plain appendChild if the replay button isn't
  // mounted yet (e.g. when called from a rehydration pass before
  // `ensureReplayButton` has run on a freshly-rehydrated bubble).
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }
  // Track the card so `applyMarkdown`'s `innerHTML = ""` reset can
  // re-mount it after every streaming tick. The array grows with
  // each new tool call that has a widget; multiple cards in a
  // single assistant bubble (e.g. weather + calculate) stay in the
  // order they were rendered.
  if (!assistantEl._weatherCards) assistantEl._weatherCards = [];
  assistantEl._weatherCards.push(card);
  messagesEl().scrollTop = messagesEl().scrollHeight;
  return card;
}

// Builds the weather card element (6c-3: also mounted by the
// `WeatherCard` component in chat-messages-view.js for committed
// bubbles — single source of truth for the markup).
export function buildWeatherCard(data, mode) {
  const location = data?.location || {};
  const current = data?.current || null;
  const days = pickWeatherDays(data, mode);

  const card = document.createElement("div");
  card.className = `chat-weather-card chat-weather-card--${mode}`;

  // Header line: city · as-of · date. Always present so the card is
  // scannable even when the forecast is empty (e.g. an unexpected
  // empty `forecast[]` from the upstream).
  const header = document.createElement("div");
  header.className = "chat-weather-card__header";
  const cityEl = document.createElement("span");
  cityEl.className = "chat-weather-card__city";
  cityEl.textContent = safeStr(location.name) || "—";
  header.appendChild(cityEl);
  const asOf = document.createElement("span");
  asOf.className = "chat-weather-card__asof";
  asOf.textContent = `· ${formatLocalTimestamp(safeStr(location.localtime))}`;
  header.appendChild(asOf);
  if (mode !== "current" && safeStr(location.localtime)) {
    const dateLabel = document.createElement("span");
    dateLabel.className = "chat-weather-card__date";
    const requested = safeStr(data.requested_date);
    dateLabel.textContent = requested
      || formatDayShort(safeStr(location.localtime), safeStr(location.timezone));
    header.appendChild(dateLabel);
  }
  card.appendChild(header);

  // Hero block: only in current mode. Skipped for historical / pure
  // forecast queries where we don't have a now-cast — the days strip
  // tells the whole story there.
  if (mode === "current" && current) {
    const hero = document.createElement("div");
    hero.className = "chat-weather-card__hero";
    const iconEl = document.createElement("span");
    iconEl.className = "chat-weather-card__icon";
    iconEl.textContent = conditionEmoji(safeNum(current.condition_code));
    hero.appendChild(iconEl);
    const body = document.createElement("div");
    body.className = "chat-weather-card__hero-body";
    const tempEl = document.createElement("div");
    tempEl.className = "chat-weather-card__temp";
    tempEl.textContent = `${safeNum(current.temp_c)} °C`;
    body.appendChild(tempEl);
    const condEl = document.createElement("div");
    condEl.className = "chat-weather-card__condition";
    condEl.textContent = safeStr(current.condition) || "—";
    body.appendChild(condEl);
    hero.appendChild(body);
    // Meta row beneath the hero: feels-like, humidity, UV.
    // Wind gets its own dedicated row below — it's the second-most
    // asked field after the temperature and visually combining it
    // with humidity/UV made it easy to miss.
    const metaEl = document.createElement("div");
    metaEl.className = "chat-weather-card__meta";
    const feelsItem = makeMetaItem("Ressenti", `${safeNum(current.feels_like_c)} °C`);
    if (feelsItem) metaEl.appendChild(feelsItem);
    if (current.humidity) {
      metaEl.appendChild(makeMetaItem("Humidité", `${safeNum(current.humidity)} %`));
    }
    if (current.uv) {
      metaEl.appendChild(makeMetaItem("UV", String(safeNum(current.uv))));
    }
    if (current.pressure_mb) {
      metaEl.appendChild(makeMetaItem("Pression", `${safeNum(current.pressure_mb)} hPa`));
    }
    card.appendChild(hero);
    if (metaEl.childElementCount > 0) card.appendChild(metaEl);

    // Dedicated wind row — visually prominent so a glance tells the
    // user the conditions include wind speed and direction. The
    // arrow rotates to match the compass heading.
    if (current.wind_kmh) {
      const windEl = document.createElement("div");
      windEl.className = "chat-weather-card__wind";
      const windIcon = document.createElement("span");
      windIcon.className = "chat-weather-card__wind-icon";
      windIcon.textContent = "\u{1F32C}"; // 🌬
      windEl.appendChild(windIcon);
      const dir = safeStr(current.wind_dir);
      if (dir && cardinalToDegrees(dir) != null) {
        const arrow = document.createElement("span");
        arrow.className = "chat-weather-card__wind-dir";
        arrow.textContent = "\u2191"; // ↑
        arrow.setAttribute("style", `transform: rotate(${cardinalToDegrees(dir)}deg); display:inline-block;`);
        windEl.appendChild(arrow);
      }
      const valEl = document.createElement("span");
      valEl.className = "chat-weather-card__wind-value";
      valEl.textContent = `${safeNum(current.wind_kmh)} km/h`;
      windEl.appendChild(valEl);
      if (dir) {
        const cardinal = document.createElement("span");
        cardinal.className = "chat-weather-card__wind-cardinal";
        cardinal.textContent = dir;
        windEl.appendChild(cardinal);
      }
      card.appendChild(windEl);
    }
  }

  // Day strip: always shown (up to 3 days) when forecast[] is non-empty.
  // Even in historical mode the strip renders the single matching day so
  // the layout doesn't shift between modes.
  if (days.length > 0) {
    const strip = document.createElement("div");
    strip.className = "chat-weather-card__days";
    for (const day of days) {
      const cell = document.createElement("div");
      cell.className = "chat-weather-card__day";
      const label = document.createElement("div");
      label.className = "chat-weather-card__day-label";
      label.textContent = formatDayShort(safeStr(day.date), safeStr(location.timezone));
      cell.appendChild(label);
      const dayIcon = document.createElement("div");
      dayIcon.className = "chat-weather-card__day-icon";
      dayIcon.textContent = conditionEmoji(safeNum(day.condition_code));
      cell.appendChild(dayIcon);
      const hi = document.createElement("div");
      hi.className = "chat-weather-card__day-hi";
      hi.textContent = `${safeNum(day.t_max_c)}° / ${safeNum(day.t_min_c)}°`;
      cell.appendChild(hi);
      const precip = document.createElement("div");
      const rainPct = safeNum(day.chance_of_rain);
      precip.className = "chat-weather-card__day-precip" + (rainPct >= 30 ? " chat-weather-card__day-precip--wet" : "");
      precip.textContent = rainPct > 0 ? `pluie ${rainPct}%` : "—";
      cell.appendChild(precip);
      strip.appendChild(cell);
    }
    card.appendChild(strip);
  }

  return card;
}

function makeMetaItem(label, value) {
  const wrap = document.createElement("span");
  wrap.className = "chat-weather-card__meta-item";
  const lbl = document.createElement("span");
  lbl.className = "chat-weather-card__meta-label";
  lbl.textContent = label;
  const val = document.createElement("span");
  val.className = "chat-weather-card__meta-value";
  val.textContent = value;
  wrap.appendChild(lbl);
  wrap.appendChild(val);
  return wrap;
}

const CARDINAL_TO_DEG = {
  N: 0, NNE: 22.5, NE: 45, ENE: 67.5,
  E: 90, ESE: 112.5, SE: 135, SSE: 157.5,
  S: 180, SSW: 202.5, SW: 225, WSW: 247.5,
  W: 270, WNW: 292.5, NW: 315, NNW: 337.5,
};
function cardinalToDegrees(s) {
  return Object.prototype.hasOwnProperty.call(CARDINAL_TO_DEG, s)
    ? CARDINAL_TO_DEG[s]
    : null;
}

export function setAssistantToolPending(assistantEl, loading) {
  if (!assistantEl) return;
  const placeholder = assistantEl.querySelector(".chat-message__tool-loading");
  if (loading) {
    // While tools run, the thinking must not dominate the bubble:
    // collapse the reasoning `<details>` (it stays visible as a pill
    // via the CSS exemption and can be re-expanded with one click).
    const reasoning = assistantEl.querySelector(".chat-message__reasoning");
    if (reasoning) reasoning.open = false;
    if (placeholder) return;
    assistantEl.classList.add("chat-message--tool-pending");
    const el = document.createElement("div");
    el.className = "chat-message__tool-loading";
    el.textContent = "Préparation de la réponse\u2026";
    assistantEl.appendChild(el);
    // Tracked so `applyMarkdown`'s innerHTML reset can re-mount it
    // while the pending state is active (cleared on the way out).
    assistantEl._toolLoadingEl = el;
    return;
  }
  assistantEl.classList.remove("chat-message--tool-pending");
  if (placeholder) placeholder.remove();
  assistantEl._toolLoadingEl = null;
}

export function findAssistantBubble(el) {
  let cur = el?.parentElement;
  while (cur && !cur.classList?.contains("chat-assistant")) {
    cur = cur.parentElement;
  }
  return cur || null;
}

export function finalizeAssistantForToolResult(toolBubble, assistantEl) {
  // When called from `resolveToolBubble`, the tool trace is a
  // `<details>` wrapper; `assistantEl` is its closest `.chat-assistant`
  // ancestor. When called from `streamReply`'s finally block with the
  // raw `.chat-tool-bubble` div from a previous layout, fall back to
  // the upward walk.
  if (!assistantEl) {
    assistantEl = findAssistantBubble(toolBubble);
  }
  if (!assistantEl) return;
  setAssistantToolPending(assistantEl, false);
  const text = (assistantEl.textContent || "").trim();
  // "Short" = non-empty, single line, ≤ 120 chars. The threshold is
  // intentionally generous — anything that fits comfortably on one
  // line is kept so the user sees a real acknowledgment.
  const isShort = text.length > 0 && text.length <= 120 && !text.includes("\n");
  if (isShort) {
    messagesEl().scrollTop = messagesEl().scrollHeight;
    return;
  }
  assistantEl.classList.add("chat-message--weather-replaced");
  // Decision C from the tool-footer plan: when the prose has been
  // replaced by a renderable widget (today: only the weather card),
  // mark the bubble as "widget-only" so CSS hides the 🔊 TTS
  // replay button. There is no prose to speak. The class is
  // renderable-tool-agnostic so future widgets get the same
  // treatment automatically.
  assistantEl.classList.add("chat-message--widget-only");
  // The weather card IS the answer, so the assistant's prose
  // (preamble + ack) has to go. We can't blindly wipe every child
  // any more — the bubble now hosts the inlined tool trace
  // `<details>`, the weather card itself, and the replay button.
  // Collect the children to keep, then drop the rest.
  const keep = new Set();
  for (const child of Array.from(assistantEl.children)) {
    if (child.classList?.contains("chat-message__tool-usage")
        || child.classList?.contains("chat-weather-card")
        || child.classList?.contains("chat-message-replay")) {
      keep.add(child);
    }
  }
  for (const child of Array.from(assistantEl.children)) {
    if (!keep.has(child)) assistantEl.removeChild(child);
  }
  const hint = document.createElement("span");
  hint.className = "chat-message__weather-hint";
  hint.textContent = "\u{1F324} Détails ci-dessous.";
  // Insert the hint directly before the weather card so the visible
  // flow reads: [tool trace] → ["Détails ci-dessous."] → [weather
  // card] → [🔊]. The user explicitly asked for the card to come
  // after the hint — appending at the end would push the card above
  // the hint, which inverts the contract. Falls back to appendChild
  // when no card is present (the hint then sits just above the 🔊).
  const card = assistantEl.querySelector(".chat-weather-card");
  if (card) {
    assistantEl.insertBefore(hint, card);
  } else {
    assistantEl.appendChild(hint);
  }
  messagesEl().scrollTop = messagesEl().scrollHeight;
}

export function parseWeatherPayload(content) {
  if (!content) return null;
  let parsed;
  try {
    parsed = JSON.parse(String(content));
  } catch (_e) {
    return null;
  }
  if (!parsed || typeof parsed !== "object") return null;
  const inner = (parsed.data && typeof parsed.data === "object")
    ? parsed.data
    : parsed;
  if (!inner.location || typeof inner.location !== "object") return null;
  return inner;
}

import { feature, featuresReady, subscribeFeatures } from "/static/chat/features.js";
import { pushViewMessage, mintMessageId, activeSessionId } from "/static/chat/messages.js";
import { lsGetBool, lsSet } from "/static/chat/prefs.js";
import { TTS_LS_ENABLED } from "/static/chat/tts.js";
import { getPlanMode, setPlanMode } from "/static/chat/plan-mode.js";
import { toast } from "/static/toast.js";
import { chat } from "/static/chat.js";

export const NOTIFICATIONS_LS_ENABLED = "nagent.notifications.enabled";

let socket = null;
let reconnectTimer = 0;
let failedAttempts = 0;
let connected = false;
const MAX_FAILED_ATTEMPTS = 8;

function eventsUrl() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}/api/events`;
}

export function notificationsEnabled() {
  return lsGetBool(NOTIFICATIONS_LS_ENABLED, false);
}

export function setNotificationsEnabled(on) {
  lsSet(NOTIFICATIONS_LS_ENABLED, on ? "true" : "false");
}

export function notificationPermission() {
  if (!("Notification" in window)) return "unsupported";
  return Notification.permission;
}

export async function requestNotificationPermission() {
  if (!("Notification" in window)) return "unsupported";
  try {
    return await Notification.requestPermission();
  } catch (e) {
    return Notification.permission;
  }
}

function speakIfEnabled(text) {
  if (!feature("tts")) return;
  if (!lsGetBool(TTS_LS_ENABLED, false)) return;
  chat.speakText(text);
}

function notifyUser(text, title = "nagent") {
  if (!notificationsEnabled()) return;
  if (!("Notification" in window) || Notification.permission !== "granted") return;
  try {
    new Notification(title, { body: text });
  } catch (e) {
    console.warn("notification failed", e);
  }
}

async function deliverBubble(id, text) {
  const sid = chat.currentSessionId() || activeSessionId();
  if (!sid) {
    toast(text, "info", 10000);
    return;
  }
  const messageId = mintMessageId();
  const record = {
    id: messageId,
    role: "system",
    content: text,
    ts: new Date().toISOString(),
    model: null,
    version: 1,
    sessionId: sid,
  };
  pushViewMessage(record);
  try {
    await window.nagentApi?.post?.(`/v1/chat/session/${sid}/messages`, {
      id: messageId,
      role: "system",
      content: text,
    });
  } catch (e) {
    console.warn("reminder bubble persist failed", e);
  }
}

function handleScheduleReport(evt) {
  const body = evt.body || "";
  const preview = body.length > 140 ? `${body.slice(0, 137)}…` : body;
  notifyUser(preview, "nagent — daily brief");
  const sid = evt.session_id;
  const active = chat.currentSessionId() || activeSessionId();
  if (sid && sid === active) {
    pushViewMessage({
      id: `brief-${evt.run_id}`,
      role: "assistant",
      content: body,
      ts: new Date().toISOString(),
      model: `blueprint:${evt.task || "brief"}`,
      version: 1,
      sessionId: sid,
    });
  }
  document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
}

// Spec-first loop (plan 1797495944528, HL6): a stage changed on one of
// the user's specs. Notify, re-assert Plan mode while a gate is open on
// the ACTIVE session (the read-only guardrail — the decision stays
// human), and let the specs popover refresh via the DOM event.
function handleSpecStage(evt) {
  const stage = String(evt.stage || "");
  const title = String(evt.title || "spec");
  const isGate = stage.endsWith("_review");
  const text = isGate
    ? `📋 spec gate — “${title}” awaits your decision`
    : `📋 spec “${title}” → ${stage.replace(/_/g, " ")}`;
  notifyUser(text);
  if (isGate) {
    const active = chat.currentSessionId() || activeSessionId();
    if (evt.session_id && evt.session_id === active && !getPlanMode()) {
      setPlanMode(true);
    }
  }
  document.dispatchEvent(new CustomEvent("nagent:spec-stage", { detail: evt }));
  document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
}

function handleEvent(evt) {
  if (!evt) return;
  if (evt.type === "schedule_report") {
    handleScheduleReport(evt);
    return;
  }
  if (evt.type === "spec_stage") {
    handleSpecStage(evt);
    return;
  }
  if (evt.type !== "reminder_due" && evt.type !== "timer_due") return;
  const isReminder = evt.type === "reminder_due";
  const text = `${isReminder ? "⏰" : "⏱"} ${isReminder ? "reminder" : "timer"}: ${evt.message || ""}`;
  void deliverBubble(evt.id, text);
  notifyUser(text);
  speakIfEnabled(text);
  document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
}

function scheduleReconnect() {
  if (reconnectTimer || connected) return;
  if (failedAttempts >= MAX_FAILED_ATTEMPTS) return;
  const delay = Math.min(30000, 1000 * 2 ** Math.min(failedAttempts, 5));
  failedAttempts += 1;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = 0;
    connect();
  }, delay);
}

export function connect() {
  if (!feature("reminders")) return;
  if (socket && (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING)) {
    return;
  }
  if (failedAttempts >= MAX_FAILED_ATTEMPTS) return;
  let sock;
  try {
    sock = new WebSocket(eventsUrl());
  } catch (e) {
    scheduleReconnect();
    return;
  }
  socket = sock;
  sock.onopen = () => {
    connected = true;
    failedAttempts = 0;
  };
  sock.onmessage = (ev) => {
    try {
      handleEvent(JSON.parse(ev.data));
    } catch (e) {
      console.warn("activity: bad event frame", e);
    }
  };
  sock.onclose = () => {
    connected = false;
    if (socket === sock) {
      socket = null;
      scheduleReconnect();
    }
  };
  sock.onerror = () => {
    try {
      sock.close();
    } catch (e) {
      void e;
    }
  };
}

function start() {
  if (!feature("reminders")) return;
  connect();
}

window.addEventListener("app-shell-mounted", () => {
  featuresReady().then(start);
});

document.addEventListener("visibilitychange", () => {
  if (document.visibilityState !== "visible") return;
  if (!feature("reminders")) return;
  failedAttempts = 0;
  if (!socket || socket.readyState === WebSocket.CLOSED) connect();
});

subscribeFeatures(() => {
  if (feature("reminders")) connect();
});

export const activity = {
  connect,
  notificationsEnabled,
  setNotificationsEnabled,
  notificationPermission,
  requestNotificationPermission,
};
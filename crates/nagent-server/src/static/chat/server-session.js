import { lsGet, lsSet, lsRemove } from "/static/chat/prefs.js";

const SERVER_SESSION_STORAGE_KEY = "nagent.chat.serverSessionId";
let serverSessionId = "";
let serverSessionPromise = null;

export async function ensureServerSessionId() {
  if (serverSessionId) return serverSessionId;
  if (serverSessionPromise) return serverSessionPromise;
  serverSessionPromise = (async () => {
    try {
      const rawCached = lsGet(SERVER_SESSION_STORAGE_KEY);
      if (rawCached) serverSessionId = rawCached;
      if (serverSessionId) return serverSessionId;
      const resp = await fetch("/v1/chat/session", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: "{}",
      });
      if (!resp.ok) {
        if (resp.status !== 404 && resp.status !== 405) {
          console.warn(
            "chat.js: POST /v1/chat/session failed",
            resp.status,
            resp.statusText
          );
        }
        return "";
      }
      const body = await resp.json();
      if (!body || typeof body.id !== "string") {
        console.warn("chat.js: POST /v1/chat/session returned no id");
        return "";
      }
      serverSessionId = body.id;
      try {
        lsSet(SERVER_SESSION_STORAGE_KEY, serverSessionId);
      } catch (e) {
        console.warn("chat.js: localStorage.setItem failed", e);
      }
      return serverSessionId;
    } catch (e) {
      console.warn("chat.js: POST /v1/chat/session network error", e);
      return "";
    } finally {
      serverSessionPromise = null;
    }
  })();
  return serverSessionPromise;
}

export async function refreshServerSessionId() {
  serverSessionId = "";
  lsRemove(SERVER_SESSION_STORAGE_KEY);
  return ensureServerSessionId();
}

export async function getServerSessionId() {
  if (serverSessionId) return serverSessionId;
  return ensureServerSessionId();
}

export function adoptServerSessionId(id) {
  serverSessionId = id;
  lsSet(SERVER_SESSION_STORAGE_KEY, id);
}

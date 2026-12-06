import { $ , lazyEl } from "/static/chat/dom.js";
import { lsGet, lsSet } from "/static/chat/prefs.js";
import {
  clearCachedLocation,
  formatLocationMessage,
  formatRelativeTime,
  getLocation,
  loadCachedLocation,
  loadLocationEnabled,
  saveCachedLocation,
} from "/static/geolocation.js";
import {
  currentFlags as acquireCurrentPreferenceFlags,
  getMemoryEnabled,
  getReplyLanguage,
  getSystem as acquireSystemPreference,
  getTemperature as acquireTemperaturePreference,
  loadFromServer as loadPreferencesFromServer,
  saveToServer as savePreferencesToServer,
  defaults as preferenceDefaults,
} from "/static/preferences.js";
import {
  detectBrowserTimezone,
  formatTimezoneMessage,
} from "/static/chat/text.js";
import { TIMEZONE_ENABLED_KEY } from "/static/chat-sessions.js";
import { preselectFromBrowser } from "/static/lang-preselect.js";

// Location / timezone / memory / reply-language / LLM-defaults UI
// cluster (6c-2). Owns the Settings-tab controls that the Discussion
// request builder reads (`maybeBuildLocationBlock` /
// `maybeBuildTimezoneBlock` are consumed by chat/stream.js through the
// deps table). No imports from the other chat clusters — this module
// is a leaf.

const locationShareBtn  = lazyEl("chat-location-share");
const locationPill      = lazyEl("chat-location-pill");
const locationPillText  = lazyEl("chat-location-pill-text");
const locationAdvBox    = lazyEl("chat-location-advanced");
const locationToggleEl  = lazyEl("chat-location-toggle");
const locationRefresh   = lazyEl("chat-location-refresh");
const locationForget    = lazyEl("chat-location-forget");
const locationStatusEl  = lazyEl("chat-location-status");
const timezoneToggleEl  = lazyEl("chat-timezone-toggle");
const timezoneStatusEl  = lazyEl("chat-timezone-status");
const memoryToggleEl = lazyEl("chat-memory-toggle");
const memoryListEl   = lazyEl("chat-memory-list");
const systemEl = lazyEl("chat-system");
const tempEl = lazyEl("chat-temperature");

export function maybeBuildLocationBlock() {
  if (!loadLocationEnabled()) return null;
  const cached = loadCachedLocation();
  if (!cached) return null;
  return {
    role: "system",
    content: formatLocationMessage(cached),
  };
}

function loadTimezoneEnabled() {
  try { return lsGet(TIMEZONE_ENABLED_KEY) === "true"; }
  catch (_) { return false; }
}

function setTimezoneEnabled(enabled) {
  if (enabled) lsSet(TIMEZONE_ENABLED_KEY, "true");
  else lsSet(TIMEZONE_ENABLED_KEY, "false");
}

export function maybeBuildTimezoneBlock() {
  if (!loadTimezoneEnabled()) return null;
  const tz = detectBrowserTimezone();
  if (!tz) return null;
  return {
    role: "system",
    content: formatTimezoneMessage(tz),
  };
}

export function renderTimezoneUi() {
  if (timezoneToggleEl) {
    timezoneToggleEl.checked = loadTimezoneEnabled();
  }
  if (timezoneStatusEl) {
    const tz = detectBrowserTimezone();
    if (tz) {
      timezoneStatusEl.textContent = `Detected: ${tz}`;
    } else {
      timezoneStatusEl.textContent =
        "Browser did not disclose a timezone — toggle has no effect.";
    }
  }
}

export function renderMemoryUi() {
  if (memoryToggleEl) {
    memoryToggleEl.checked = !!getMemoryEnabled();
  }
}

export function handleTimezoneToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    !!timezoneToggleEl?.checked,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
}

export function handleMemoryToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    !!memoryToggleEl?.checked,
  );
  refreshMemoryList();
}

export async function refreshMemoryList() {
  if (!memoryListEl) return;
  try {
    const resp = await fetch("/api/memories", {
      credentials: "same-origin",
      cache: "no-store",
      headers: window.nagentAuth?.csrfHeaders?.() || {},
    });
    if (!resp.ok) {
      if (resp.status !== 401 && resp.status !== 404) {
        console.warn("memories fetch failed:", resp.status);
      }
      memoryListEl.innerHTML = "";
      const li = document.createElement("li");
      li.className = "chat-memory-list-empty";
      li.textContent = "Memory subsystem disabled or unavailable.";
      memoryListEl.appendChild(li);
      return;
    }
    const body = await resp.json();
    const rows = Array.isArray(body?.data) ? body.data : [];
    memoryListEl.innerHTML = "";
    if (rows.length === 0) {
      const li = document.createElement("li");
      li.className = "chat-memory-list-empty";
      li.textContent = "No stored memories yet — the LLM will offer to remember durable facts as you share them.";
      memoryListEl.appendChild(li);
      return;
    }
    for (const r of rows) {
      const li = document.createElement("li");
      li.className = "chat-memory-list-row";
      li.dataset.memoryId = r.id || "";
      const label = document.createElement("span");
      label.className = "chat-memory-list-label";
      label.textContent = `${r.subject || "?"} · ${r.predicate || "?"} (${r.source_kind || "user_stated"})`;
      li.appendChild(label);
      if (r.tags) {
        const tags = document.createElement("span");
        tags.className = "chat-memory-list-tags";
        tags.textContent = ` ${r.tags}`;
        li.appendChild(tags);
      }
      const forget = document.createElement("button");
      forget.type = "button";
      forget.className = "ghost";
      forget.textContent = "Forget";
      forget.addEventListener("click", async () => {
        if (!(await window.nagentConfirm("Forget this stored memory?"))) return;
        try {
          const r2 = await fetch(
            `/api/memories/${encodeURIComponent(li.dataset.memoryId)}`,
            {
              method: "DELETE",
              credentials: "same-origin",
              headers: window.nagentAuth?.csrfHeaders?.() || {},
            },
          );
          if (!r2.ok) {
            if (r2.status === 404) {
              refreshMemoryList();
              return;
            }
            if (r2.status !== 401) {
              console.warn("memory forget failed:", r2.status);
            }
            return;
          }
          refreshMemoryList();
        } catch (e) {
          console.warn("memory forget error:", e);
        }
      });
      li.appendChild(forget);
      memoryListEl.appendChild(li);
    }
  } catch (e) {
    console.warn("memories fetch error:", e);
  }
}

export function renderLocationUi() {
  const cached = loadCachedLocation();
  const enabled = loadLocationEnabled();
  const inSecureContext = (typeof window !== "undefined"
    && window.isSecureContext !== false);

  if (locationShareBtn) {
    if (!inSecureContext) {
      locationShareBtn.hidden = true;
      locationShareBtn.title =
        "Geolocation requires HTTPS or localhost";
    } else if (cached) {
      locationShareBtn.hidden = true;
    } else {
      locationShareBtn.hidden = false;
      locationShareBtn.title =
        "Share your approximate location with the LLM";
    }
  }

  const hasLoc = !!cached;
  if (locationPill) locationPill.hidden = !hasLoc;
  if (locationAdvBox) locationAdvBox.hidden = !hasLoc;

  if (hasLoc) {
    const acc = Math.max(0, Math.round(cached.accuracy));
    const ageText = formatRelativeTime(Date.now() - cached.timestamp);
    if (locationPillText) {
      locationPillText.textContent = `±${acc} m · ${ageText} ago`;
    }
    if (locationStatusEl) {
      const captured = new Date(cached.timestamp)
        .toISOString().replace(/\.\d{3}Z$/, "Z");
      locationStatusEl.textContent =
        `Last updated: ${captured} · ±${acc} m · ${ageText} ago`;
    }
  }

  if (locationToggleEl) {
    locationToggleEl.checked = enabled;
    locationToggleEl.disabled = !hasLoc;
  }
}

export async function handleShareLocationClick() {
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      true, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
    renderLocationUi();
  } catch (err) {
    const code = err?.code;
    let msg = err?.message || String(err);
    if (code === 1) msg = "Permission denied";
    else if (code === 2) msg = "Position unavailable";
    else if (code === 3) msg = "Geolocation timed out";
    if (locationStatusEl) {
      locationStatusEl.textContent = `Could not share location: ${msg}`;
    }
  }
}

export function handleLocationToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    !!locationToggleEl?.checked,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
  renderLocationUi();
}

export async function handleLocationRefreshClick() {
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      true, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
    if (locationToggleEl) locationToggleEl.checked = true;
    renderLocationUi();
  } catch (err) {
    if (locationStatusEl) {
      locationStatusEl.textContent =
        `Refresh failed: ${err?.message || err}`;
    }
  }
}

export function handleLocationForgetClick() {
  clearCachedLocation();
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    false, flags.timezone, flags.reply_language,
    flags.additional_instructions, flags.temperature,
    flags.memory_enabled,
  );
  if (locationToggleEl) locationToggleEl.checked = false;
  renderLocationUi();
}

export async function refreshLocationOnBoot() {
  if (!loadLocationEnabled()) return;
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
  } catch (_err) {
    clearCachedLocation();
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      false, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
  }
  renderLocationUi();
}

export function openAdvancedForLocation() {
  const settingsBtn = document.getElementById("mode-settings-btn");
  if (settingsBtn) settingsBtn.click();
  if (window.__nagentMode?.showSettingsSection) {
    window.__nagentMode.showSettingsSection("privacy");
    return;
  }
  const privacy = document.getElementById("settings-privacy");
  if (privacy) privacy.scrollIntoView({ block: "start", behavior: "smooth" });
}

export function handleReplyLanguageChange() {
  const flags = acquireCurrentPreferenceFlags();
  const next = $("chat-reply-language")?.value || "";
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    next || null,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
}

export function handleSystemInput() {
  const flags = acquireCurrentPreferenceFlags();
  const next = (systemEl?.value ?? "").trim();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    next || null,
    flags.temperature,
    flags.memory_enabled,
  );
}

export function handleTemperatureInput() {
  const flags = acquireCurrentPreferenceFlags();
  const raw = tempEl?.value ?? "";
  const n = Number.parseFloat(raw);
  const next = (raw.trim() !== "" && Number.isFinite(n)) ? n : null;
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    next,
    flags.memory_enabled,
  );
}

export function handleLlmResetClick() {
  const { system, temperature } = preferenceDefaults();
  if (systemEl) systemEl.value = system;
  if (tempEl) tempEl.value = String(temperature);
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    null,
    temperature,
    flags.memory_enabled,
  );
}

export function renderReplyLanguageUi() {
  const sel = $("chat-reply-language");
  if (!sel) return;
  const cached = getReplyLanguage();
  if (cached && Array.from(sel.options).some((o) => o.value === cached)) {
    sel.value = cached;
  }
}

export function renderLlmSettingsUi() {
  const sys = acquireSystemPreference();
  const temp = acquireTemperaturePreference();
  if (window.__nagentLlmDefaults) {
    window.__nagentLlmDefaults.hydrate(sys || "", temp);
    return;
  }
  if (systemEl) {
    if (sys && !systemEl.value) systemEl.value = sys;
  }
  if (tempEl) {
    if (temp !== null && !tempEl.value) tempEl.value = String(temp);
  }
}

export function wireLocationControlsOnce() {
  const shareBtn = document.getElementById("chat-location-share");
  if (!shareBtn || shareBtn.__nagentWired) return;
  shareBtn.__nagentWired = true;
  shareBtn.addEventListener("click", handleShareLocationClick);
  document.getElementById("chat-location-pill")
    ?.addEventListener("click", openAdvancedForLocation);
  document.getElementById("chat-location-toggle")
    ?.addEventListener("change", handleLocationToggleChange);
  document.getElementById("chat-location-refresh")
    ?.addEventListener("click", handleLocationRefreshClick);
  document.getElementById("chat-location-forget")
    ?.addEventListener("click", handleLocationForgetClick);
  document.getElementById("chat-timezone-toggle")
    ?.addEventListener("change", handleTimezoneToggleChange);
  document.getElementById("chat-reply-language")
    ?.addEventListener("change", handleReplyLanguageChange);
  // When the Vue island (settings-llm.js mount on `.settings-llm-defaults`)
  // owns `#chat-system` / `#chat-temperature` / `#settings-llm-reset` via
  // v-model, it also owns persistence — wiring the imperative handlers
  // on top would double-save on every keystroke.
  if (!window.__nagentLlmDefaults) {
    document.getElementById("chat-system")
      ?.addEventListener("input", handleSystemInput);
    document.getElementById("chat-temperature")
      ?.addEventListener("input", handleTemperatureInput);
    document.getElementById("settings-llm-reset")
      ?.addEventListener("click", handleLlmResetClick);
  }
  document.getElementById("chat-memory-toggle")
    ?.addEventListener("change", handleMemoryToggleChange);
  loadPreferencesFromServer().then(() => {
    renderLocationUi();
    renderTimezoneUi();
    renderReplyLanguageUi();
    renderLlmSettingsUi();
    renderMemoryUi();
    refreshMemoryList();
  });
  renderReplyLanguageUi();
  renderLlmSettingsUi();
  renderMemoryUi();
  preselectFromBrowser($("chat-reply-language"));
  renderLocationUi();
  renderTimezoneUi();
  refreshLocationOnBoot();
}

export function bootLocationUi() {
  preselectFromBrowser($("chat-lang-select"));
}

export function refreshAllSettingsUi() {
  renderLocationUi();
  renderTimezoneUi();
  renderReplyLanguageUi();
  renderLlmSettingsUi();
  renderMemoryUi();
}

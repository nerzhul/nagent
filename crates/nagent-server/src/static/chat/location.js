import { $ } from "/static/chat/dom.js";
import { lsGet, lsSet } from "/static/chat/prefs.js";
import { llmDefaultsApi } from "/static/settings-llm.js";
import { isWired, markWired } from "/static/wired.js";
import { mode } from "/static/mode.js";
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

const locationPill      = () => $("chat-location-pill");
const locationAdvBox    = () => $("chat-location-advanced");
const locationToggleEl  = () => $("chat-location-toggle");
const locationStatusEl  = () => $("chat-location-status");
const timezoneToggleEl  = () => $("chat-timezone-toggle");
const timezoneStatusEl  = () => $("chat-timezone-status");
const memoryToggleEl = () => $("chat-memory-toggle");
const systemEl = () => $("chat-system");
const tempEl = () => $("chat-temperature");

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
  if (timezoneToggleEl()) {
    timezoneToggleEl().checked = loadTimezoneEnabled();
  }
  if (timezoneStatusEl()) {
    const tz = detectBrowserTimezone();
    if (tz) {
      timezoneStatusEl().textContent = `Detected: ${tz}`;
    } else {
      timezoneStatusEl().textContent =
        "Browser did not disclose a timezone — toggle has no effect.";
    }
  }
}

export function renderMemoryUi() {
  if (memoryToggleEl()) {
    memoryToggleEl().checked = !!getMemoryEnabled();
  }
}

export function handleTimezoneToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    !!timezoneToggleEl()?.checked,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
    flags.subtask_model,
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
    !!memoryToggleEl()?.checked,
    flags.subtask_model,
  );
}

export function renderLocationUi() {
  const cached = loadCachedLocation();
  const enabled = loadLocationEnabled();
  const inSecureContext = (typeof window !== "undefined"
    && window.isSecureContext !== false);

  const hasLoc = !!cached;
  let pillTip = "Share your approximate location with the LLM";
  if (hasLoc) {
    const acc = Math.max(0, Math.round(cached.accuracy));
    const ageText = formatRelativeTime(Date.now() - cached.timestamp);
    const captured = new Date(cached.timestamp)
      .toISOString().replace(/\.\d{3}Z$/, "Z");
    pillTip = `±${acc} m · ${ageText} ago · updated ${captured}`;
    if (locationStatusEl()) {
      locationStatusEl().textContent =
        `Last updated: ${captured} · ±${acc} m · ${ageText} ago`;
    }
  }
  if (!inSecureContext) {
    pillTip = "Geolocation requires HTTPS or localhost";
  }
  if (locationPill()) {
    locationPill().hidden = !inSecureContext;
    locationPill().dataset.tip = pillTip;
    locationPill().setAttribute(
      "aria-label",
      hasLoc && inSecureContext
        ? `Your approximate location: ${pillTip}. Activate to open location settings.`
        : pillTip,
    );
  }
  if (locationAdvBox()) locationAdvBox().hidden = !hasLoc;

  if (locationToggleEl()) {
    locationToggleEl().checked = enabled;
    locationToggleEl().disabled = !hasLoc;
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
    if (locationStatusEl()) {
      locationStatusEl().textContent = `Could not share location: ${msg}`;
    }
  }
}

export function handleLocationToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    !!locationToggleEl()?.checked,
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
    if (locationToggleEl()) locationToggleEl().checked = true;
    renderLocationUi();
  } catch (err) {
    if (locationStatusEl()) {
      locationStatusEl().textContent =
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
  if (locationToggleEl()) locationToggleEl().checked = false;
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

export async function handleLocationPillClick() {
  if (!loadCachedLocation()) {
    await handleShareLocationClick();
    return;
  }
  openAdvancedForLocation();
}

export function openAdvancedForLocation() {
  const settingsBtn = document.getElementById("mode-settings-btn");
  if (settingsBtn) settingsBtn.click();
  mode.showSettingsSection("privacy");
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
  const next = (systemEl()?.value ?? "").trim();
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
  const raw = tempEl()?.value ?? "";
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
  if (systemEl()) systemEl().value = system;
  if (tempEl()) tempEl().value = String(temperature);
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
  llmDefaultsApi.hydrate(sys || "", temp);
}

export function wireLocationControlsOnce() {
  const pill = document.getElementById("chat-location-pill");
  if (!pill || isWired(pill)) return;
  markWired(pill);
  pill.addEventListener("click", handleLocationPillClick);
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

  document.getElementById("chat-memory-toggle")
    ?.addEventListener("change", handleMemoryToggleChange);
  loadPreferencesFromServer().then(() => {
    renderLocationUi();
    renderTimezoneUi();
    renderReplyLanguageUi();
    renderLlmSettingsUi();
    renderMemoryUi();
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

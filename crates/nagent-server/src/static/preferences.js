import {
  LOCATION_ENABLED_KEY,
  TIMEZONE_ENABLED_KEY,
  SYSTEM_KEY,
  TEMPERATURE_KEY,
} from "/static/chat-sessions.js";
import { useApi } from "/static/vue-support.js";

const api = useApi();

export const REPLY_LANGUAGE_LS_KEY = "nagent.chat.replyLanguage";

export const MEMORY_ENABLED_LS_KEY = "nagent.chat.memoryEnabled";

export const SUBTASK_MODEL_LS_KEY = "nagent.chat.subtaskModel";

export const SANDBOX_WRITE_LS_KEY = "nagent.chat.sandboxWrite";

export const SANDBOX_EXEC_LS_KEY = "nagent.chat.sandboxExec";

const DEFAULT_SYSTEM = "";
const DEFAULT_TEMPERATURE = 0.8;

let _cachedPrefs = {
  location: null,
  timezone: null,
  reply_language: null,
  additional_instructions: null,
  temperature: null,
  memory_enabled: null,
  subtask_model: null,
  sandbox_write: null,
  sandbox_exec: null,
};

function _readLocal() {
  const ls = (typeof globalThis !== "undefined" && globalThis.localStorage)
    ? globalThis.localStorage
    : null;
  if (!ls) {
    return {
      location: false,
      timezone: false,
      reply_language: null,
      additional_instructions: null,
      temperature: null,
      memory_enabled: false,
      subtask_model: null,
      sandbox_write: null,
      sandbox_exec: null,
    };
  }
  let location = false;
  let timezone = false;
  let reply_language = null;
  let additional_instructions = null;
  let temperature = null;
  let memory_enabled = false;
  let subtask_model = null;
  let sandbox_write = null;
  let sandbox_exec = null;
  try { location = ls.getItem(LOCATION_ENABLED_KEY) === "true"; } catch (_) {}
  try { timezone = ls.getItem(TIMEZONE_ENABLED_KEY) === "true"; } catch (_) {}
  try {
    const v = ls.getItem(REPLY_LANGUAGE_LS_KEY);

    if (v != null && v.trim() !== "") reply_language = v;
  } catch (_) {}
  try {
    const v = ls.getItem(SYSTEM_KEY);

    if (v != null && v.trim() !== "") additional_instructions = v;
  } catch (_) {}
  try {
    const v = ls.getItem(TEMPERATURE_KEY);

    if (v != null && v.trim() !== "") {
      const n = Number.parseFloat(v);
      if (Number.isFinite(n)) temperature = n;
    }
  } catch (_) {}
  try { memory_enabled = ls.getItem(MEMORY_ENABLED_LS_KEY) === "true"; } catch (_) {}
  try {
    const v = ls.getItem(SUBTASK_MODEL_LS_KEY);
    if (v != null && v.trim() !== "") subtask_model = v;
  } catch (_) {}
  try {
    const v = ls.getItem(SANDBOX_WRITE_LS_KEY);
    if (v === "true") sandbox_write = true;
    else if (v === "false") sandbox_write = false;
  } catch (_) {}
  try {
    const v = ls.getItem(SANDBOX_EXEC_LS_KEY);
    if (v === "true") sandbox_exec = true;
    else if (v === "false") sandbox_exec = false;
  } catch (_) {}
  return {
    location, timezone, reply_language, additional_instructions, temperature,
    memory_enabled, subtask_model, sandbox_write, sandbox_exec,
  };
}

function _writeLocal(
  location, timezone, reply_language,
  additional_instructions, temperature,
  memory_enabled, subtask_model,
  sandbox_write, sandbox_exec,
) {
  const ls = (typeof globalThis !== "undefined" && globalThis.localStorage)
    ? globalThis.localStorage
    : null;
  if (!ls) return;
  try {
    if (location) ls.setItem(LOCATION_ENABLED_KEY, "true");
    else ls.removeItem(LOCATION_ENABLED_KEY);
  } catch (_) {   }
  try {
    if (timezone) ls.setItem(TIMEZONE_ENABLED_KEY, "true");
    else ls.removeItem(TIMEZONE_ENABLED_KEY);
  } catch (_) {   }
  try {
    if (reply_language) ls.setItem(REPLY_LANGUAGE_LS_KEY, reply_language);
    else ls.removeItem(REPLY_LANGUAGE_LS_KEY);
  } catch (_) {   }
  try {
    if (additional_instructions != null) {
      ls.setItem(SYSTEM_KEY, additional_instructions);
    } else {
      ls.removeItem(SYSTEM_KEY);
    }
  } catch (_) {   }
  try {
    if (temperature != null && Number.isFinite(temperature)) {
      ls.setItem(TEMPERATURE_KEY, String(temperature));
    } else {
      ls.removeItem(TEMPERATURE_KEY);
    }
  } catch (_) {   }
  try {
    if (memory_enabled) ls.setItem(MEMORY_ENABLED_LS_KEY, "true");
    else ls.removeItem(MEMORY_ENABLED_LS_KEY);
  } catch (_) {   }
  try {
    if (subtask_model != null && subtask_model !== "") {
      ls.setItem(SUBTASK_MODEL_LS_KEY, subtask_model);
    } else {
      ls.removeItem(SUBTASK_MODEL_LS_KEY);
    }
  } catch (_) {   }
  try {
    if (sandbox_write === true) ls.setItem(SANDBOX_WRITE_LS_KEY, "true");
    else if (sandbox_write === false) ls.setItem(SANDBOX_WRITE_LS_KEY, "false");
    else ls.removeItem(SANDBOX_WRITE_LS_KEY);
  } catch (_) {   }
  try {
    if (sandbox_exec === true) ls.setItem(SANDBOX_EXEC_LS_KEY, "true");
    else if (sandbox_exec === false) ls.setItem(SANDBOX_EXEC_LS_KEY, "false");
    else ls.removeItem(SANDBOX_EXEC_LS_KEY);
  } catch (_) {   }
}

export async function loadFromServer() {
  try {
    const body = await api.get("/api/me/preferences").catch((e) => {
      if (e.status !== 401 && e.status !== 404) {
        console.warn("preferences fetch failed:", e.status);
      }
      return null;
    });
    if (!body) return _readLocal();
    const location = !!body?.share_location_enabled;
    const timezone = !!body?.share_timezone_enabled;

    const reply_language = (typeof body?.reply_language === "string"
      && body.reply_language.trim() !== "")
      ? body.reply_language
      : null;
    const additional_instructions = (typeof body?.additional_instructions === "string"
      && body.additional_instructions.trim() !== "")
      ? body.additional_instructions
      : null;

    const temperature = (typeof body?.temperature === "number"
      && Number.isFinite(body.temperature))
      ? body.temperature
      : null;

    const memory_enabled = !!body?.memory_enabled;
    const subtask_model = (typeof body?.subtask_model === "string"
      && body.subtask_model.trim() !== "")
      ? body.subtask_model.trim()
      : null;
    const sandbox_write = (typeof body?.sandbox_write === "boolean")
      ? body.sandbox_write
      : null;
    const sandbox_exec = (typeof body?.sandbox_exec === "boolean")
      ? body.sandbox_exec
      : null;
    _cachedPrefs = {
      location, timezone, reply_language,
      additional_instructions, temperature,
      memory_enabled, subtask_model,
      sandbox_write, sandbox_exec,
    };
    _writeLocal(
      location, timezone, reply_language,
      additional_instructions, temperature,
      memory_enabled, subtask_model,
      sandbox_write, sandbox_exec,
    );
    return _cachedPrefs;
  } catch (e) {
    console.warn("preferences fetch error:", e);
    return _readLocal();
  }
}

export function saveToServer(
  location, timezone, reply_language,
  additional_instructions, temperature,
  memory_enabled, subtask_model,
  sandbox_write, sandbox_exec,
) {
  const normalisedLang = (typeof reply_language === "string"
    && reply_language.trim() !== "")
    ? reply_language.trim()
    : null;
  const normalisedInstructions = (typeof additional_instructions === "string"
    && additional_instructions.trim() !== "")
    ? additional_instructions
    : null;
  const normalisedTemp = (typeof temperature === "number"
    && Number.isFinite(temperature))
    ? temperature
    : null;
  const normalisedSubtaskModel = (typeof subtask_model === "string"
    && subtask_model.trim() !== "")
    ? subtask_model.trim()
    : null;
  const effectiveSandboxWrite = (typeof sandbox_write === "boolean")
    ? sandbox_write
    : _cachedPrefs.sandbox_write;
  const effectiveSandboxExec = (typeof sandbox_exec === "boolean")
    ? sandbox_exec
    : _cachedPrefs.sandbox_exec;
  _cachedPrefs = {
    location,
    timezone,
    reply_language: normalisedLang,
    additional_instructions: normalisedInstructions,
    temperature: normalisedTemp,
    memory_enabled: !!memory_enabled,
    subtask_model: normalisedSubtaskModel,
    sandbox_write: effectiveSandboxWrite,
    sandbox_exec: effectiveSandboxExec,
  };
  _writeLocal(
    location, timezone, normalisedLang,
    normalisedInstructions, normalisedTemp,
    !!memory_enabled, normalisedSubtaskModel,
    effectiveSandboxWrite, effectiveSandboxExec,
  );

  (async () => {
    try {
      await api.put("/api/me/preferences", {
        share_location_enabled: !!location,
        share_timezone_enabled: !!timezone,

        reply_language: normalisedLang,
        additional_instructions: normalisedInstructions,
        temperature: normalisedTemp,
        memory_enabled: !!memory_enabled,
        subtask_model: normalisedSubtaskModel,
        sandbox_write: effectiveSandboxWrite,
        sandbox_exec: effectiveSandboxExec,
      });
    } catch (e) {
      if (e.status !== 401 && e.status !== 404) {
        console.warn("preferences save failed:", e.status);
      }
    }
  })();
}

export function currentFlags() {
  if (_cachedPrefs.location !== null
      && _cachedPrefs.timezone !== null
      && _cachedPrefs.reply_language !== undefined
      && _cachedPrefs.additional_instructions !== undefined
      && _cachedPrefs.temperature !== undefined
      && _cachedPrefs.memory_enabled !== undefined
      && _cachedPrefs.subtask_model !== undefined
      && _cachedPrefs.sandbox_write !== undefined
      && _cachedPrefs.sandbox_exec !== undefined) {
    return { ..._cachedPrefs };
  }

  return _readLocal();
}

export function getReplyLanguage() {
  return currentFlags().reply_language || "";
}

export function getReplyLanguageLabel() {
  const code = getReplyLanguage();
  if (!code) return "";
  const labels = {
    en: "English",
    fr: "Français",
    es: "Español",
    de: "Deutsch",
    it: "Italiano",
    pt: "Português",
    ja: "日本語",
    zh: "中文",
  };
  return labels[code] || code;
}

export function getSystem() {
  return currentFlags().additional_instructions || "";
}

export function getTemperature() {
  const v = currentFlags().temperature;
  return (typeof v === "number" && Number.isFinite(v)) ? v : null;
}

export function getMemoryEnabled() {
  return !!currentFlags().memory_enabled;
}

export function getSubtaskModel() {
  return currentFlags().subtask_model || "";
}

export function getSandboxWrite() {
  return currentFlags().sandbox_write;
}

export function getSandboxExec() {
  return currentFlags().sandbox_exec;
}

export function defaults() {
  return {
    system: DEFAULT_SYSTEM,
    temperature: DEFAULT_TEMPERATURE,
  };
}
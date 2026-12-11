const AVAILABLE = ["en", "fr"];
const LS_KEY = "nagent.ui.lang";

let lang = "en";
let enDict = {};
const dicts = {};
let readyPromise = null;
const changeListeners = new Set();

function interpolate(str, vars) {
  return str.replace(/\{(\w+)\}/g, (m, name) => (vars && vars[name] != null ? String(vars[name]) : m));
}

export function t(key, vars) {
  const own = dicts[lang] || {};
  let s = own[key];
  if (s == null) s = enDict[key];
  if (s == null) return key;
  return vars ? interpolate(String(s), vars) : String(s);
}

export function getLang() {
  return lang;
}

export function availableLangs() {
  return AVAILABLE.slice();
}

function resolveInitial() {
  try {
    const saved = localStorage.getItem(LS_KEY);
    if (saved && AVAILABLE.includes(saved)) return saved;
  } catch (_e) {   }
  const nav = (navigator.languages && navigator.languages.length)
    ? navigator.languages
    : [navigator.language || "en"];
  for (const l of nav) {
    const base = String(l).toLowerCase().slice(0, 2);
    if (AVAILABLE.includes(base)) return base;
  }
  return "en";
}

async function fetchDict(code) {
  const v = window.__nagentSelfFrontendVersion || "";
  const resp = await fetch(`/static/i18n/${code}.json${v ? `?v=${encodeURIComponent(v)}` : ""}`, {
    credentials: "same-origin",
    cache: "no-store",
  });
  if (!resp.ok) return {};
  return resp.json();
}

async function loadDict(code) {
  if (!dicts[code]) dicts[code] = await fetchDict(code);
  return dicts[code];
}

export function setLang(next) {
  if (!AVAILABLE.includes(next)) next = "en";
  lang = next;
  try { localStorage.setItem(LS_KEY, next); } catch (_e) {   }
  loadDict(next).then(() => {
    applyI18n(document);
    document.dispatchEvent(new CustomEvent("nagent:i18n-changed", { detail: { lang: next } }));
    for (const cb of changeListeners) {
      try { cb(next); } catch (_e) {   }
    }
  });
}

export function applyI18n(root) {
  const scope = root || document;
  for (const el of scope.querySelectorAll("[data-i18n]")) {
    el.textContent = t(el.getAttribute("data-i18n"));
  }
  for (const el of scope.querySelectorAll("[data-i18n-aria]")) {
    el.setAttribute("aria-label", t(el.getAttribute("data-i18n-aria")));
  }
  for (const el of scope.querySelectorAll("[data-i18n-title]")) {
    el.setAttribute("title", t(el.getAttribute("data-i18n-title")));
  }
  for (const el of scope.querySelectorAll("[data-i18n-placeholder]")) {
    el.setAttribute("placeholder", t(el.getAttribute("data-i18n-placeholder")));
  }
}

export function onLangChange(cb) {
  changeListeners.add(cb);
}

export function initI18n() {
  if (!readyPromise) {
    readyPromise = (async () => {
      lang = resolveInitial();
      enDict = await fetchDict("en");
      dicts.en = enDict;
      await loadDict(lang);
      applyI18n(document);
    })();
  }
  return readyPromise;
}

window.__nagentI18n = { t, setLang, getLang, applyI18n, init: initI18n, onLangChange, availableLangs };

initI18n();
window.addEventListener("app-shell-mounted", () => {
  initI18n().then(() => applyI18n(document));
});
document.addEventListener("nagent:i18n-changed", () => applyI18n(document));

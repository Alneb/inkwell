// Spanish and English, switchable; the default comes from the browser and the choice is
// remembered on this device.
import { en } from "./lang/en.js";
import { es } from "./lang/es.js";

const dicts = { en, es };
const saved = localStorage.getItem("iw_lang");
const fromBrowser = (navigator.languages || [navigator.language || "en"]).map((l) => l.slice(0, 2)).find((l) => l in dicts);

export const lang = $state({ code: saved in dicts ? saved : fromBrowser || "en" });

export function setLang(code) {
  lang.code = code;
  localStorage.setItem("iw_lang", code);
  document.documentElement.lang = code;
}
document.documentElement.lang = lang.code;

/** The text for `key`, with `{name}` filled from `vars`; English, then the key, if missing. */
export function t(key, vars) {
  let s = dicts[lang.code][key] ?? en[key] ?? key;
  if (vars) s = s.replace(/\{(\w+)\}/g, (m, k) => (k in vars ? String(vars[k]) : m));
  return s;
}

/** Whether there is a text for `key` (in this language or English). */
export function has(key) {
  return key in dicts[lang.code] || key in en;
}

/** A time of day, or a date when not today. */
export function when(unix) {
  if (!unix) return "";
  const d = new Date(unix * 1000);
  const today = new Date().toDateString() === d.toDateString();
  const loc = lang.code === "es" ? "es-ES" : "en-GB";
  return today ? d.toLocaleTimeString(loc, { hour: "2-digit", minute: "2-digit" }) : d.toLocaleDateString(loc, { day: "numeric", month: "short" });
}

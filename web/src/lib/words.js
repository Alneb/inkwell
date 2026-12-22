// What the server says (in English), in the reader's language.
import { lang } from "./i18n.svelte.js";
import { server as esServer } from "./lang/es.js";

/** A server message, which may join several with "; ". */
export function said(msg) {
  if (!msg) return "";
  if (lang.code !== "es") return msg;
  return msg.split("; ").map(esServer).join("; ");
}

const inkNames = { "Black ink": { en: "Black", es: "Negro" }, "Tri-color ink": { en: "Colour", es: "Color" }, K: { en: "Black", es: "Negro" }, CMY: { en: "Colour", es: "Color" } };
export function inkName(name) {
  return inkNames[name]?.[lang.code] ?? name.replace(/ ink$/, "");
}

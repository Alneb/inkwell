// The notes of the page being written on (text, highlights, pen, pictures, form values), while
// they are changed: kept here until Done, then sent as one edit (so one undo takes them back).
// Boxes are parts of the page before its cut; sizes are points. The server draws the same
// (crates/inkwell/src/web_notes.rs): line height, first line and field padding match it.
import { api } from "./api.js";

export const FONT = 'Helvetica, Arial, "Nimbus Sans", "Liberation Sans", sans-serif';
export const LEADING = 1.2;
export const FIELD_PAD = 2;
export const COLORS = { pen: ["#000000", "#1a3fb0", "#c8102e"], highlight: ["#fff066", "#b9f28a", "#ffbadd", "#a9dcff"] };
export const SIZES = [8, 10, 12, 14, 18, 24, 36, 48];

let ctx;
export function textWidth(text, size) {
  ctx ??= document.createElement("canvas").getContext("2d");
  ctx.font = `100px ${FONT}`;
  return (Math.max(...text.split("\n").map((l) => ctx.measureText(l).width)) * size) / 100;
}

const round = (v, d) => Math.round(v * 10 ** d) / 10 ** d;
let keys = 0;

export class Notes {
  on = $state(false);
  list = $state([]);
  tool = $state("select");
  sel = $state(null); // the key of the note picked
  editing = $state(null); // the key of the text being typed
  ink = $state(COLORS.pen[0]);
  tint = $state(COLORS.highlight[0]);
  size = $state(12);
  width = $state(1.5);
  fields = $state([]);
  past = $state([]);
  W = $state(595); // the page before its cut, points
  H = $state(842);
  doc = null;
  n = 0;
  #was = "[]";

  picked = $derived(this.list.find((x) => x.key === this.sel) ?? null);

  async start(doc, n, page) {
    const c = page.edit?.cut ?? [0, 0, 1, 1];
    this.W = ((page.width / c[2]) * 72) / page.dpi;
    this.H = ((page.height / c[3]) * 72) / page.dpi;
    this.doc = doc;
    this.n = n;
    this.list = (page.edit?.notes ?? []).map((x) => ({ ...structuredClone($state.snapshot(x)), key: ++keys }));
    this.#was = JSON.stringify(this.#out());
    this.sel = this.editing = null;
    this.past = [];
    this.fields = [];
    this.tool = "select";
    this.on = true;
    if (page.pdf) {
      const f = (await api.pageFields(doc, n)).fields;
      if (this.on && this.doc === doc && this.n === n && f.length) {
        this.fields = f;
        if (!this.list.length && !this.past.length && this.tool === "select") this.tool = "form";
      }
    }
  }

  #out() {
    return $state.snapshot(this.list).filter((x) => x.field || x.kind !== "text" || x.text.trim()).map(({ key, ...x }) => ({
      ...x,
      r: x.r.map((v) => round(v, 6)),
      ...(x.points ? { points: x.points.map((p) => p.map((v) => round(v, 4))) } : {}),
    }));
  }
  /** What to send, or null when nothing changed. */
  changed() {
    const out = this.#out();
    return JSON.stringify(out) === this.#was ? null : out;
  }
  stop() {
    this.on = false;
    this.list = [];
    this.fields = [];
    this.sel = this.editing = null;
  }

  // Before each change: what a step back returns to.
  mark() {
    this.past.push($state.snapshot(this.list));
    if (this.past.length > 100) this.past.shift();
  }
  back() {
    const l = this.past.pop();
    if (!l) return;
    this.list = l;
    this.sel = this.editing = null;
  }
  add(x) {
    this.mark();
    const note = { turn: 0, ...x, key: ++keys };
    this.list.push(note);
    return note.key;
  }
  remove(key) {
    this.mark();
    this.list = this.list.filter((x) => x.key !== key);
    if (this.sel === key) this.sel = null;
  }

  /** The note's own width and height, points (its box before the page turned with it). */
  dims(x) {
    const [w, h] = [x.r[2] * this.W, x.r[3] * this.H];
    return x.turn % 2 ? [h, w] : [w, h];
  }
  /** Makes a text's box fit its letters, its first letter staying where it is. */
  fit(x) {
    const lines = x.text.split("\n").length;
    let w = Math.max(textWidth(x.text, x.size), x.size * 0.5) + 1, h = lines * LEADING * x.size;
    if (x.turn % 2) [w, h] = [h, w];
    const [nw, nh] = [w / this.W, h / this.H];
    let [l, t, ow, oh] = x.r;
    if (x.turn === 1 || x.turn === 2) l += ow - nw;
    if (x.turn === 2 || x.turn === 3) t += oh - nh;
    x.r = [l, t, nw, nh];
  }

  // Form fields: a value that differs from the form's own is a note.
  fieldNote(f) {
    return this.list.find((x) => x.field === f.id);
  }
  fieldText(f) {
    return this.fieldNote(f)?.text ?? f.value;
  }
  fieldOn(f) {
    const x = this.fieldNote(f);
    return x ? x.kind === "check" : f.on;
  }
  fieldSize(f, text) {
    let [w, h] = [f.r[2] * this.W, f.r[3] * this.H];
    if (f.turn % 2) [w, h] = [h, w];
    let s = Math.min(f.size || 12, h / LEADING);
    const wide = textWidth(text || " ", s);
    if (wide > w - 2 * FIELD_PAD) s *= (w - 2 * FIELD_PAD) / wide;
    return Math.max(4, s);
  }
  #setField(f, x) {
    this.list = this.list.filter((y) => y.field !== f.id);
    if (x) this.list.push({ r: [...f.r], turn: f.turn, field: f.id, ...x, key: ++keys });
  }
  setText(f, text) {
    if (text === this.fieldText(f)) return;
    this.mark();
    this.#setField(f, text === f.value ? null : { cover: !!f.value, kind: "text", text, size: round(this.fieldSize(f, text), 2), color: "#000000" });
  }
  setOn(f, on) {
    this.mark();
    const put = (g, v) => this.#setField(g, v === g.on ? null : v ? { kind: "check", color: "#000000" } : { cover: true, kind: "text", text: "", size: 12, color: "#000000" });
    if (on && f.group) for (const g of this.fields) if (g.group === f.group && g.id !== f.id) put(g, false);
    put(f, on);
  }
}

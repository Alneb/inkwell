<script>
  // The tools for writing on a page, in the editor's toolbar.
  import { t } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  import { COLORS, SIZES } from "../lib/notes.svelte.js";
  import SignPad from "./SignPad.svelte";

  let { notes, busy, ondone, oncancel, onerror } = $props();
  let pad = $state(false);
  const tools = $derived([
    ...(notes.fields.length ? [["form", "☑"]] : []),
    ["select", "↖"], ["text", "T"], ["highlight", "▬"], ["pen", "✎"],
  ]);
  // The colours and sizes are of the note picked, or of the next one made.
  const kind = $derived(notes.picked?.kind ?? { text: "text", highlight: "highlight", pen: "ink" }[notes.tool] ?? null);
  const palette = $derived(kind === "highlight" ? COLORS.highlight : kind === "text" || kind === "ink" ? COLORS.pen : []);
  const color = $derived(notes.picked?.color ?? (kind === "highlight" ? notes.tint : notes.ink));
  const size = $derived(notes.picked?.size ?? notes.size);
  function paint(c) {
    if (notes.picked) {
      notes.mark();
      notes.picked.color = c;
    }
    if (kind === "highlight") notes.tint = c;
    else notes.ink = c;
  }
  function resize(v) {
    notes.size = v;
    if (notes.picked?.kind === "text") {
      notes.mark();
      notes.picked.size = v;
      notes.fit(notes.picked);
    }
  }
  function thick(v) {
    notes.width = v;
    if (notes.picked?.kind === "ink") {
      notes.mark();
      notes.picked.width = v;
    }
  }
  function choose(k) {
    notes.tool = k;
    notes.sel = null;
  }
  async function sign(png) {
    pad = false;
    try {
      const i = await api.noteImage(notes.doc, png);
      // 5 cm wide, or as high as 2.5 cm, in the middle of the page.
      const w = Math.min(142, (71 * i.width) / i.height), h = (w * i.height) / i.width;
      notes.sel = notes.add({ kind: "image", file: i.file, r: [0.5 - w / notes.W / 2, 0.5 - h / notes.H / 2, w / notes.W, h / notes.H] });
      notes.tool = "select";
    } catch (e) {
      onerror(e.message);
    }
  }
</script>

<div class="group kinds" role="radiogroup" aria-label={t("note.tools")}>
  {#each tools as [k, icon] (k)}
    <button class="tool wide" role="radio" aria-checked={notes.tool === k} title={t(`note.${k}.tip`)} onclick={() => choose(k)} data-testid={`note-${k}`}><span aria-hidden="true">{icon}</span> {t(`note.${k}`)}</button>
  {/each}
  <button class="tool wide" onclick={() => (pad = true)} title={t("note.sign.tip")} data-testid="note-sign">✍ {t("note.sign")}</button>
</div>
<!-- Always there, so the page does not move when a tool with fewer choices is picked. -->
<div class="opts">
{#if palette.length}
  <div class="group" role="radiogroup" aria-label={t("note.color")}>
    {#each palette as c, i (c)}
      <button class="tool swatch" role="radio" aria-checked={color === c} aria-label={t("note.color.n", { n: i + 1 })} onclick={() => paint(c)}><span style:background={c}></span></button>
    {/each}
  </div>
{/if}
{#if kind === "text"}
  <label class="opt">{t("note.size")}
    <select class="field" value={size} onchange={(e) => resize(Number(e.currentTarget.value))} data-testid="note-size">
      {#each [...new Set([...SIZES, size])].sort((a, b) => a - b) as s (s)}<option value={s}>{s}</option>{/each}
    </select>
  </label>
{:else if kind === "ink"}
  <label class="opt">{t("note.width")}
    <select class="field" value={notes.picked?.width ?? notes.width} onchange={(e) => thick(Number(e.currentTarget.value))}>
      {#each [0.8, 1.5, 3, 6] as s (s)}<option value={s}>{s}</option>{/each}
    </select>
  </label>
{/if}
{#if !palette.length}<span class="tip">{t(`note.${notes.tool}.tip`)}</span>{/if}
{#if notes.picked}<button class="ins-btn ins-btn--text" onclick={() => notes.remove(notes.sel)} data-testid="note-remove">{t("note.remove")}</button>{/if}
<span class="grow"></span>
<button class="tool" disabled={!notes.past.length} onclick={() => notes.back()} title={t("edit.undo")} aria-label={t("edit.undo")} data-testid="note-back">↶</button>
<button class="ins-btn ins-btn--text" disabled={busy} onclick={oncancel} data-testid="note-cancel">{t("cancel")}</button>
<button class="ins-btn ins-btn--primary" disabled={busy} onclick={ondone} data-testid="note-done">{busy ? t("edit.saving") : t("mark.done")}</button>
</div>
{#if pad}<SignPad onuse={sign} onclose={() => (pad = false)} />{/if}

<style>
  .group { display: flex; flex-wrap: wrap; }
  .tool { all: unset; cursor: pointer; font-size: 14px; line-height: 1; padding: 8px 11px; border: 1px solid var(--ins-rule-mid); background: var(--ins-panel); min-width: 14px; text-align: center; margin-left: -1px; }
  .tool.wide { font-size: 13px; }
  .tool:hover:not([disabled]) { border-color: var(--ins-ink); position: relative; }
  .tool:focus-visible { outline: 2px solid var(--ins-accent); outline-offset: 1px; }
  .tool[aria-checked="true"] { background: var(--ins-ink); color: var(--ins-panel); border-color: var(--ins-ink); position: relative; }
  .tool[disabled] { opacity: .35; cursor: default; }
  .swatch { padding: 6px 8px; }
  .swatch span { display: block; width: 18px; height: 18px; border: 1px solid var(--ins-rule-mid); }
  .opts { display: flex; align-items: center; gap: 8px 12px; flex: 1 1 100%; min-height: 36px; }
  .tip { font-size: 13px; line-height: 1.3; color: var(--ins-ink-2); }
  .grow { flex: 1; }
  .opt { display: flex; align-items: center; gap: 6px; font-size: 13px; }
  .opt .field { padding: 5px 8px; }
  .ins-btn { padding-top: 8px; padding-bottom: 8px; }
  @media (max-width: 899px) { .kinds { flex-wrap: nowrap; overflow-x: auto; margin: 0 calc(-1 * var(--pad)); padding: 0 var(--pad); scrollbar-width: none; } .kinds .tool { flex: none; } .opts { flex-wrap: wrap; } .tool { padding: 11px 12px; } .swatch { padding: 9px 10px; } }
</style>

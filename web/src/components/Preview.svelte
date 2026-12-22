<script>
  // The sheets as they will come out: the draft's page pictures laid out by pages per sheet,
  // booklet order and page range, the way the server imposes them (impose.rs), shown in the
  // reading view (a 2-up sheet turned so its pages stand upright).
  import { t } from "../lib/i18n.svelte.js";

  let { draft, ranges = "", perSheet = 1, booklet = false, twoSided = false, sheet = [21000, 29700], gray = false } = $props();

  const SHOW = 12; // sides drawn; the rest are counted

  /** Page numbers (from 1) a range like "1-3, 5" picks; all of them when it does not parse. */
  function picked(text, total) {
    const all = Array.from({ length: total }, (_, i) => i + 1);
    const s = text.replace(/\s/g, "");
    if (!s) return all;
    const out = [];
    for (const part of s.split(",")) {
      const m = /^(\d+)(?:-(\d+))?$/.exec(part);
      if (!m) return all;
      const a = +m[1], b = m[2] ? +m[2] : a;
      if (a < 1 || b < a) return all;
      for (let p = a; p <= Math.min(b, total); p++) out.push(p);
    }
    return out.length ? out : all;
  }

  /** Columns, rows and whether pages turn, in the sheet's own terms (as impose::grid). */
  function grid(n, page, sh) {
    let best = [1, 1, false, 0];
    for (let c = 1; c <= n; c++) {
      if (n % c) continue;
      const r = n / c;
      for (const turned of [false, true]) {
        const [pw, ph] = turned ? [page[1], page[0]] : page;
        const scale = Math.min(sh[0] / c / pw, sh[1] / r / ph);
        if (scale > best[3] * 1.0001) best = [c, r, turned, scale];
      }
    }
    return best;
  }

  const view = $derived.by(() => {
    const total = draft.pages ?? draft.previews ?? 0;
    const list = picked(ranges, total);
    const n = booklet ? 2 : perSheet;
    let sides;
    if (booklet) {
      const padded = Math.max(4, Math.ceil(list.length / 4) * 4);
      const at = (i) => (i < list.length ? list[i] : null);
      sides = [];
      for (let s = 0; s < padded / 4; s++) {
        sides.push([at(padded - 1 - 2 * s), at(2 * s)]);
        sides.push([at(2 * s + 1), at(padded - 2 - 2 * s)]);
      }
    } else {
      sides = [];
      for (let i = 0; i < list.length; i += n) sides.push(Array.from({ length: n }, (_, k) => (i + k < list.length ? list[i + k] : null)));
    }
    const page = draft.sizes?.[(list[0] ?? 1) - 1] ?? [595, 842];
    const [cols, rows, turned] = grid(n, page, sheet);
    // Reading view: a turned grid is read with the sheet turned a quarter.
    const box = turned ? [sheet[1], sheet[0]] : sheet;
    const [vc, vr] = turned ? [rows, cols] : [cols, rows];
    const both = booklet || twoSided;
    return { sides, box, vc, vr, both, sheets: both ? Math.ceil(sides.length / 2) : sides.length, pages: list.length };
  });

  function label(i) {
    if (!view.both) return t("preview.sheet", { n: i + 1 });
    return t(i % 2 ? "preview.back" : "preview.front", { n: Math.floor(i / 2) + 1 });
  }
</script>

<div class="preview">
  <div class="sum mono">{t(view.pages === 1 ? "preview.pages.one" : "preview.pages", { n: view.pages })} · {t(view.sheets === 1 ? "preview.sheets.one" : "preview.sheets", { n: view.sheets })}</div>
  <div class="sheets">
    {#each view.sides.slice(0, SHOW) as side, i (i)}
      <figure>
        <div class="sheet" style:aspect-ratio="{view.box[0]} / {view.box[1]}" style:grid-template-columns="repeat({view.vc}, 1fr)" style:grid-template-rows="repeat({view.vr}, 1fr)">
          {#each side as p, k (k)}
            <div class="cell">
              {#if p && p <= draft.previews}
                <img src="/api/drafts/{draft.id}/pages/{p}" alt={t("preview.page", { n: p })} class:gray loading="lazy" />
              {:else if p}
                <span class="nopic mono">{p}</span>
              {/if}
            </div>
          {/each}
        </div>
        <figcaption class="mono">{label(i)}</figcaption>
      </figure>
    {/each}
  </div>
  {#if view.sides.length > SHOW}<div class="more muted">{t("preview.more", { n: view.sides.length - SHOW })}</div>{/if}
</div>

<style>
  .preview { display: flex; flex-direction: column; gap: 10px; }
  .sum { font-size: 12px; color: var(--ins-ink-2); text-transform: uppercase; letter-spacing: 0.06em; }
  .sheets { display: grid; grid-template-columns: repeat(auto-fill, minmax(140px, 1fr)); gap: 16px 14px; align-items: end; }
  figure { margin: 0; display: flex; flex-direction: column; gap: 6px; }
  .sheet { background: #fff; border: 1px solid var(--ins-rule); box-shadow: 0 1px 0 var(--ins-rule-soft); display: grid; padding: 4%; gap: 3%; }
  .cell { min-width: 0; min-height: 0; display: flex; align-items: center; justify-content: center; }
  .cell img { max-width: 100%; max-height: 100%; object-fit: contain; outline: 1px solid var(--ins-rule-soft); }
  .cell img.gray { filter: grayscale(1); }
  .nopic { font-size: 12px; color: var(--ins-ink-3); border: 1px dashed var(--ins-rule); width: 70%; height: 70%; display: flex; align-items: center; justify-content: center; }
  figcaption { font-size: 11px; color: var(--ins-ink-3); }
  .more { font-size: 13px; }
</style>

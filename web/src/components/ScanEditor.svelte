<script>
  // The scanned document, page by page: one page large (fit or zoomed), its edits (turn, hand
  // cut, and each cleanup step on or off, made again from the raw scan on the server), and a
  // strip of all the pages to pick one, drag to reorder, or drag onto another document's tab.
  import { onDestroy, untrack } from "svelte";
  import { t } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  import { Notes } from "../lib/notes.svelte.js";
  import NoteTools from "./NoteTools.svelte";
  import NoteLayer from "./NoteLayer.svelte";

  let { doc, pages = $bindable([]), sel = $bindable(0), others = [], onmoved } = $props();

  let busy = $state(false);
  let error = $state("");
  let zoom = $state(1); // 1 = the whole page fits
  let cropping = $state(false);
  let box = $state({ x: 0, y: 0, w: 1, h: 1 });
  let stageW = $state(0), stageH = $state(0);
  let frame = $state();
  let drag = null;
  let dragFrom = $state(null);
  let dropAt = $state(null);
  let comparing = $state(false); // the raw scan shown while the button is held
  // Boxes: drawn over the page shown (after its cut), kept as parts of the page before it.
  let marking = $state(false);
  let ink = $state("black");
  let draft = $state(null);
  let drawFrom = null;
  // Writing on the page (text, highlights, pen, signature, form fields): sent when done.
  const notes = new Notes();
  // Pages picked in the strip (Ctrl/⌘-click one, Shift-click a run): the page actions take
  // them all; none or one picked, the page shown.
  let picked = $state([]);
  // Picking by tap (phones have no Ctrl or Shift): each tap adds or takes a page.
  let tapPick = $state(false);
  const targets = $derived(picked.length > 1 ? [...picked].sort((a, b) => a - b) : [Math.min(sel, pages.length - 1)]);
  // A change of document or of the number of pages ends the pick (an edit does not).
  const count = $derived(pages.length);
  $effect(() => {
    void doc;
    void count;
    picked = [];
  });
  $effect(() => {
    void doc;
    tapPick = false;
  });

  // On a phone, working on the page takes the screen: its tools at the top, the scan button away.
  let root = $state();
  const editing = $derived(cropping || marking || notes.on);
  $effect(() => {
    if (editing && matchMedia("(max-width: 899px)").matches) root?.scrollIntoView({ block: "start" });
  });

  const page = $derived(pages[Math.min(sel, pages.length - 1)]);
  const n = $derived(Math.min(sel, pages.length - 1));
  // While cropping or writing, the page before the cut is shown (writing: without its notes,
  // which are drawn over it here).
  const shown = $derived.by(() => {
    if (!page) return null;
    if ((cropping || notes.on) && page.base) {
      const c = page.edit.cut;
      return { w: Math.round(page.width / c[2]), h: Math.round(page.height / c[3]), base: true };
    }
    return { w: page.width, h: page.height, base: false };
  });
  const fit = $derived(shown && stageW && stageH ? Math.min((stageW - 48) / shown.w, (stageH - 48) / shown.h) : 0);
  const dispW = $derived(shown ? Math.max(1, Math.round(shown.w * fit * zoom)) : 0);
  const dispH = $derived(shown ? Math.max(1, Math.round(shown.h * fit * zoom)) : 0);
  // The picture asked for: a few fixed widths, so the server's small copies are reused.
  const want = $derived([800, 1400, 2000].find((x) => x >= dispW * (window.devicePixelRatio || 1)) ?? 2000);
  const src = $derived(page ? `/api/docs/${doc}/pages/${n}?w=${want}${shown.base ? "&base=1" : ""}&v=${(notes.on && page.bare) || (shown.base ? page.base : page.file)}` : "");
  const rawSrc = $derived(page?.raw_file ? `/api/docs/${doc}/pages/${n}?w=${want}&v=${page.raw_file}` : "");
  // What each cleanup step found and did, in words.
  const mm = (v) => `${String(v).replace(".", t("edit.dec"))} mm`;
  function said(k) {
    const e = page?.edit ?? {}, f = page?.found ?? {};
    if (!e[k]) return t("edit.found.off");
    if (k === "white") {
      if (f.white === undefined && f.edges_mm === undefined && f.auto === undefined) return t("edit.found.old");
      return f.white ? t("edit.found.white") : t("edit.found.white.none");
    }
    if (k === "edges") {
      if (!f.edges_mm) return t("edit.found.old");
      const sides = ["top", "right", "bottom", "left"].map((s, i) => [s, f.edges_mm[i]]).filter(([, v]) => v > 0);
      return sides.length ? t("edit.found.edges", { where: sides.map(([s, v]) => `${t("edit.side." + s)} ${mm(v)}`).join(" · ") }) : t("edit.found.edges.none");
    }
    if (!f.auto) return t("edit.found.old");
    if (f.auto === "item") return t("edit.found.item", { w: Math.round(f.item_mm[0]), h: Math.round(f.item_mm[1]), a: String(f.angle).replace(".", t("edit.dec")) });
    return t(`edit.found.${f.auto}`);
  }
  const marks = $derived(page?.edit?.marks ?? []);
  const cutOf = $derived(page?.edit?.cut ?? [0, 0, 1, 1]);
  const toShown = (r, c = cutOf) => ({ x: (r[0] - c[0]) / c[2], y: (r[1] - c[1]) / c[3], w: r[2] / c[2], h: r[3] / c[3] });
  function toPage(d, c = cutOf) {
    const x = Math.max(0, c[0] + d.x * c[2]), y = Math.max(0, c[1] + d.y * c[3]);
    return [x, y, Math.min(d.w * c[2], 1 - x), Math.min(d.h * c[3], 1 - y)];
  }
  const swatch = $derived(page?.edit?.white && page?.found?.white ? `rgb(${(page.found.white.length === 1 ? Array(3).fill(page.found.white[0]) : page.found.white).join(",")})` : null);

  $effect(() => {
    if (sel > pages.length - 1) sel = Math.max(0, pages.length - 1);
  });
  // Another page or document: out of crop mode, back to fit.
  $effect(() => {
    void n;
    void doc;
    cropping = false;
    marking = false;
    draft = null;
    zoom = 1;
    // What was being written on the page left is kept.
    untrack(leaveNotes);
  });
  onDestroy(leaveNotes);
  function leaveNotes() {
    if (!notes.on) return;
    const out = notes.changed();
    const of = notes.doc;
    if (out)
      api.pageEdit(of, notes.n, { notes: out }).then((r) => of === doc && (pages = r.pages), (e) => (error = e.message));
    notes.stop();
  }
  async function startNotes() {
    error = "";
    try {
      await notes.start(doc, n, page);
    } catch (e) {
      error = e.message;
    }
  }
  async function saveNotes() {
    document.activeElement?.blur?.(); // a value being typed counts
    const out = notes.changed();
    if (!out || (await edit({ notes: out }))) notes.stop();
  }
  function dropNotes() {
    if (!notes.changed() || confirm(t("note.drop"))) notes.stop();
  }

  async function edit(body) {
    busy = true;
    error = "";
    try {
      pages = (await api.pageEdit(doc, n, body)).pages;
      return true;
    } catch (e) {
      error = e.message;
      return false;
    } finally {
      busy = false;
    }
  }
  function startCrop() {
    const c = page.edit?.cut;
    box = c ? { x: c[0], y: c[1], w: c[2], h: c[3] } : { x: 0.05, y: 0.05, w: 0.9, h: 0.9 };
    zoom = 1;
    cropping = true;
  }
  async function applyCrop() {
    if (await edit({ cut: [box.x, box.y, box.w, box.h] })) cropping = false;
  }
  async function wholePage() {
    if (await edit({ cut: [0, 0, 1, 1] })) cropping = false;
  }
  // Several pages at once (turns go one by one, on the server they are each a new picture).
  async function each(body) {
    busy = true;
    error = "";
    try {
      for (const i of targets) pages = (await api.pageEdit(doc, i, body)).pages;
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }
  async function act(f) {
    busy = true;
    error = "";
    try {
      await f();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }
  const remove = () =>
    (targets.length < 2 || confirm(t("edit.remove.confirm", { n: targets.length }))) &&
    act(async () => {
      pages = (targets.length > 1 ? await api.pagesRemove(doc, targets) : await api.pageDelete(doc, targets[0])).pages;
      picked = [];
    });
  const duplicate = () =>
    act(async () => {
      for (const i of [...targets].reverse()) pages = (await api.pageCopy(doc, i)).pages;
      sel = targets.at(-1) + 1;
      picked = [];
    });
  const blank = () =>
    act(async () => {
      pages = (await api.pageBlank(doc, n + 1)).pages;
      sel = n + 1;
    });
  function pick(e, i) {
    if (tapPick) {
      const base = picked.length ? picked : [n];
      picked = base.includes(i) ? base.filter((k) => k !== i) : [...base, i];
      if (!picked.length) picked = [i];
      sel = i;
      return;
    }
    if (e.shiftKey) {
      const [a, b] = [Math.min(sel, i), Math.max(sel, i)];
      picked = Array.from({ length: b - a + 1 }, (_, k) => a + k);
    } else if (e.ctrlKey || e.metaKey) {
      const base = picked.length ? picked : [n];
      picked = base.includes(i) ? base.filter((k) => k !== i) : [...base, i];
      sel = i;
      return;
    } else {
      picked = [];
    }
    sel = i;
  }
  async function reorder(from, to) {
    // `to`: the gap before page `to` (pages.length: the end).
    if (to === from || to === from + 1) return;
    const order = pages.map((_, k) => k);
    order.splice(from, 1);
    order.splice(to > from ? to - 1 : to, 0, from);
    try {
      pages = (await api.reorder(doc, order)).pages;
      sel = order.indexOf(from);
    } catch (e) {
      error = e.message;
    }
  }
  async function moveTo(target, which) {
    error = "";
    try {
      const r = await api.docMove(doc, which, target || null);
      onmoved?.(r);
    } catch (e) {
      error = e.message;
    }
  }
  // One step earlier or later in the document (drag does this with a mouse).
  async function step(d) {
    const to = n + d;
    if (to < 0 || to >= pages.length) return;
    await reorder(n, d > 0 ? to + 1 : to);
  }
  const splitHere = () => moveTo(null, pages.map((_, k) => k).slice(n));

  // The crop frame, dragged by its corners, edges or middle.
  const MIN = 0.04;
  function down(e, what) {
    if (busy) return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    drag = { what, x: e.clientX, y: e.clientY, start: { ...box } };
  }
  function move(e) {
    if (!drag) return;
    const r = frame.getBoundingClientRect();
    const dx = (e.clientX - drag.x) / r.width, dy = (e.clientY - drag.y) / r.height;
    const s = drag.start;
    let { x, y, w, h } = s;
    if (drag.what === "move") {
      x = Math.min(Math.max(0, s.x + dx), 1 - s.w);
      y = Math.min(Math.max(0, s.y + dy), 1 - s.h);
    } else {
      if (drag.what.includes("w")) { x = Math.min(Math.max(0, s.x + dx), s.x + s.w - MIN); w = s.x + s.w - x; }
      if (drag.what.includes("e")) w = Math.min(Math.max(MIN, s.w + dx), 1 - s.x);
      if (drag.what.includes("n")) { y = Math.min(Math.max(0, s.y + dy), s.y + s.h - MIN); h = s.y + s.h - y; }
      if (drag.what.includes("s")) h = Math.min(Math.max(MIN, s.h + dy), 1 - s.y);
    }
    box = { x, y, w, h };
  }
  const up = () => (drag = null);

  // Boxes: drag on the page to draw one; it is saved (painted in) when let go.
  function at(e) {
    const r = frame.getBoundingClientRect();
    return { x: Math.min(Math.max(0, (e.clientX - r.left) / r.width), 1), y: Math.min(Math.max(0, (e.clientY - r.top) / r.height), 1) };
  }
  function drawDown(e) {
    if (busy || e.button > 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    drawFrom = at(e);
    draft = { ...drawFrom, w: 0, h: 0 };
  }
  function drawMove(e) {
    if (!drawFrom) return;
    const p = at(e);
    draft = { x: Math.min(p.x, drawFrom.x), y: Math.min(p.y, drawFrom.y), w: Math.abs(p.x - drawFrom.x), h: Math.abs(p.y - drawFrom.y) };
  }
  async function drawUp() {
    if (!drawFrom) return;
    drawFrom = null;
    const d = draft;
    if (d && d.w > 0.005 && d.h > 0.005) await edit({ marks: [...marks, { ink, r: toPage(d) }] });
    draft = null;
  }
  const unmark = (i) => edit({ marks: marks.filter((_, k) => k !== i) });

  function onkey(e) {
    if (e.target.closest?.("input, select, textarea, dialog")) return;
    const z = (e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "z";
    if (notes.on) {
      if (z && !e.shiftKey) notes.back();
      else if ((e.key === "Delete" || e.key === "Backspace") && notes.sel) notes.remove(notes.sel);
      else if (e.key === "Escape" && notes.sel) notes.sel = null;
      else if (e.key === "Escape") dropNotes();
      else return;
      e.preventDefault();
      return;
    }
    if (z && !cropping && !busy) {
      if (e.shiftKey ? page.redo : page.undo) edit(e.shiftKey ? { redo: true } : { undo: true });
      e.preventDefault();
      return;
    }
    if (e.key === "Escape" && cropping) cropping = false;
    else if (e.key === "Escape" && marking) marking = false;
    else if (e.key === "ArrowLeft" && !cropping && sel > 0) sel--;
    else if (e.key === "ArrowRight" && !cropping && sel < pages.length - 1) sel++;
    else return;
    e.preventDefault();
  }

  // Thumbnails: drag to reorder; the page's data goes along for the document tabs.
  function thumbDrag(e, i) {
    dragFrom = i;
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("application/x-inkwell-page", JSON.stringify({ doc, n: i }));
  }
  function thumbOver(e, i) {
    if (dragFrom === null) return;
    e.preventDefault();
    const r = e.currentTarget.getBoundingClientRect();
    dropAt = e.clientX < r.left + r.width / 2 ? i : i + 1;
  }
  function thumbDrop(e) {
    e.preventDefault();
    if (dragFrom !== null && dropAt !== null) reorder(dragFrom, dropAt);
    dragFrom = dropAt = null;
  }
  const flags = [["white", "edit.white", "scan.clean.white"], ["edges", "edit.edges", "scan.clean.edges"], ["auto", "edit.auto", "scan.clean.crop"]];
</script>

<svelte:window onkeydown={onkey} onbeforeunload={(e) => notes.on && notes.changed() && e.preventDefault()} />

<div class="editor" class:editing bind:this={root}>
  <div class="tools" role="toolbar" aria-label={t("edit.tools")}>
    <span class="mono where">{t("edit.where", { n: n + 1, of: pages.length })} · {page.mm[0]}×{page.mm[1]} mm</span>
    {#if cropping}
      <span class="hint">{t("edit.hint")}</span>
      <span class="grow"></span>
      {#if page.edit?.cut}<button class="ins-btn ins-btn--text" disabled={busy} onclick={wholePage}>{t("edit.reset")}</button>{/if}
      <button class="ins-btn ins-btn--text" disabled={busy} onclick={() => (cropping = false)}>{t("cancel")}</button>
      <button class="ins-btn ins-btn--primary" disabled={busy} onclick={applyCrop} data-testid="crop-apply">{busy ? t("edit.saving") : t("edit.crop")}</button>
    {:else if notes.on}
      <NoteTools {notes} {busy} ondone={saveNotes} oncancel={dropNotes} onerror={(m) => (error = m)} />
    {:else if marking}
      <span class="hint">{t("mark.hint")}</span>
      <span class="grow"></span>
      <div class="group" role="radiogroup" aria-label={t("mark.ink")}>
        <button class="tool wide" role="radio" aria-checked={ink === "black"} aria-pressed={ink === "black"} onclick={() => (ink = "black")} data-testid="ink-black">■ {t("mark.black")}</button>
        <button class="tool wide" role="radio" aria-checked={ink === "white"} aria-pressed={ink === "white"} onclick={() => (ink = "white")} data-testid="ink-white">□ {t("mark.white")}</button>
      </div>
      <button class="ins-btn ins-btn--primary" disabled={busy} onclick={() => (marking = false)} data-testid="mark-done">{t("mark.done")}</button>
    {:else}
      <div class="group">
        <button class="tool" disabled={busy} onclick={() => each({ turn: 3 })} title={t("edit.left")} aria-label={t("edit.left")}>↺</button>
        <button class="tool" disabled={busy} onclick={() => each({ turn: 1 })} title={t("edit.right")} aria-label={t("edit.right")}>↻</button>
        <button class="tool wide" disabled={busy || targets.length > 1} onclick={startCrop} data-testid="page-crop">✂ {t("edit.crop")}{#if page.edit?.cut} ·{/if}</button>
        <button class="tool wide" disabled={busy || targets.length > 1} onclick={() => (marking = true)} title={t("mark.tip")} data-testid="page-mark">▮ {t("mark.tool")}{#if marks.length} · {marks.length}{/if}</button>
        <button class="tool wide" disabled={busy || targets.length > 1} onclick={startNotes} title={t("note.tip")} data-testid="page-note">✎ {t("note.tool")}{#if page.edit?.notes?.length} · {page.edit.notes.length}{/if}</button>
      </div>
      <div class="group undo">
        <button class="tool" disabled={busy || !page.undo || targets.length > 1} onclick={() => edit({ undo: true })} title={t("edit.undo")} aria-label={t("edit.undo")} data-testid="page-undo">↶</button>
        <button class="tool" disabled={busy || !page.redo || targets.length > 1} onclick={() => edit({ redo: true })} title={t("edit.redo")} aria-label={t("edit.redo")} data-testid="page-redo">↷</button>
      </div>
    {/if}
  </div>

  <div class="stagewrap">
  {#if !cropping}
    <div class="zoombox group">
      <button class="tool" disabled={zoom <= 1} onclick={() => (zoom = Math.max(1, zoom / 1.5))} aria-label={t("edit.zoom.out")}>−</button>
      <button class="tool wide mono" onclick={() => (zoom = 1)} aria-pressed={zoom === 1}>{zoom === 1 ? t("edit.fit") : Math.round(zoom * 100) + " %"}</button>
      <button class="tool" disabled={zoom >= 6} onclick={() => (zoom = Math.min(6, zoom * 1.5))} aria-label={t("edit.zoom.in")}>+</button>
    </div>
  {/if}
  <div class="stage" bind:clientWidth={stageW} bind:clientHeight={stageH} class:zoomed={zoom > 1}>
    {#if page && fit}
      <div class="frame" role="presentation" bind:this={frame} style:width={`${dispW}px`} style:height={`${dispH}px`} onpointermove={move} onpointerup={up} onpointercancel={up}>
        <img {src} alt={t("scan.page", { n: n + 1 })} draggable="false" class:hidden={comparing && rawSrc} />
        {#if cropping}
          <div class="shade" style:clip-path={`polygon(0 0, 100% 0, 100% 100%, 0 100%, 0 0, ${box.x * 100}% ${box.y * 100}%, ${box.x * 100}% ${(box.y + box.h) * 100}%, ${(box.x + box.w) * 100}% ${(box.y + box.h) * 100}%, ${(box.x + box.w) * 100}% ${box.y * 100}%, ${box.x * 100}% ${box.y * 100}%)`}></div>
          <div class="box" role="presentation" data-testid="crop-box" style:left={`${box.x * 100}%`} style:top={`${box.y * 100}%`} style:width={`${box.w * 100}%`} style:height={`${box.h * 100}%`} onpointerdown={(e) => down(e, "move")}>
            {#each ["n", "s", "e", "w"] as c (c)}<span class={`edge ${c}`} role="presentation" onpointerdown={(e) => down(e, c)}></span>{/each}
            {#each ["nw", "ne", "sw", "se"] as c (c)}<span class={`handle ${c}`} role="presentation" data-testid={`crop-${c}`} onpointerdown={(e) => down(e, c)}></span>{/each}
          </div>
        {/if}
        {#if marking}
          <div class="marks" role="presentation" data-testid="mark-area" onpointerdown={drawDown} onpointermove={drawMove} onpointerup={drawUp} onpointercancel={() => { drawFrom = null; draft = null; }}>
            {#each marks as m, i (i)}
              {@const b = toShown(m.r)}
              <div class="mark" class:white={m.ink === "white"} style:left={`${b.x * 100}%`} style:top={`${b.y * 100}%`} style:width={`${b.w * 100}%`} style:height={`${b.h * 100}%`}>
                <button class="unmark" aria-label={t("mark.remove", { n: i + 1 })} title={t("mark.remove", { n: i + 1 })} disabled={busy} onpointerdown={(e) => e.stopPropagation()} onclick={() => unmark(i)} data-testid="unmark">×</button>
              </div>
            {/each}
            {#if draft}<div class="mark draft" class:white={ink === "white"} style:left={`${draft.x * 100}%`} style:top={`${draft.y * 100}%`} style:width={`${draft.w * 100}%`} style:height={`${draft.h * 100}%`}></div>{/if}
          </div>
        {/if}
        {#if notes.on}<NoteLayer {notes} w={dispW} h={dispH} />{/if}
        {#if busy}<div class="working mono">{t("edit.saving")}</div>{/if}
      </div>
    {/if}
    {#if comparing && rawSrc}
      <div class="raw"><img src={rawSrc} alt={t("edit.original")} draggable="false" /><span class="mono tag">{t("edit.original")}</span></div>
    {/if}
  </div>
  </div>

  <!-- Kept in place while cropping (hidden), so the page does not move under the pointer. -->
  <ul class="found" class:keep={cropping} aria-hidden={cropping} data-testid="found">
      {#if page.pdf}<li><b>{t("edit.pdf.page")}</b><span>{t("edit.pdf")}</span></li>{/if}
      {#each page.pdf ? [] : flags as [k, label, tip] (k)}
        <li class:off={!page.edit?.[k]}>
          <button class="flag" title={t(tip)} aria-pressed={!!page.edit?.[k]} disabled={busy || targets.length > 1} onclick={() => edit({ [k]: !page.edit?.[k] })} data-testid={`flag-${k}`}><i aria-hidden="true"></i>{t(label)}</button>
          {#if k === "white" && swatch}<span class="swatch" style:background={swatch} title={t("edit.found.paper")}></span>{/if}
          <span>{said(k)}</span>
        </li>
      {/each}
      {#if marks.length || marking}
        <li data-testid="found-marks"><b>{t("mark.tool")}</b><span>{marks.length ? t(page.pdf ? "mark.found.pdf" : "mark.found", { n: marks.length }) : t(page.pdf ? "mark.none.pdf" : "mark.none")}</span></li>
      {/if}
      {#if page.raw_file && !page.pdf}
        <li class="cmp">
          <button class="ins-btn ins-btn--text" data-testid="compare"
            onpointerdown={() => (comparing = true)} onpointerup={() => (comparing = false)} onpointerleave={() => (comparing = false)} onpointercancel={() => (comparing = false)}
            onkeydown={(e) => e.key === " " && (comparing = true)} onkeyup={() => (comparing = false)}>{t("edit.compare")}</button>
        </li>
      {/if}
    </ul>
  {#if error}<p class="error-box">{error}</p>{/if}

  {#if pages.length > 1}
  <!-- svelte-ignore a11y_no_static_element_interactions (a drop zone; the pages are buttons) -->
  <div class="strip" inert={notes.on} aria-label={t("doc.pages.all")} ondragover={(e) => dragFrom !== null && e.preventDefault()} ondrop={thumbDrop}>
    {#each pages as p, i (p.file)}
      <button
        class="thumb"
        class:on={i === n}
        class:before={dropAt === i}
        class:after={dropAt === pages.length && i === pages.length - 1}
        draggable="true"
        ondragstart={(e) => thumbDrag(e, i)}
        ondragover={(e) => thumbOver(e, i)}
        ondragend={() => (dragFrom = dropAt = null)}
        class:picked={picked.length > 1 && picked.includes(i)}
        onclick={(e) => pick(e, i)}
        aria-label={t("scan.page", { n: i + 1 })}
        aria-current={i === n}
      >
        <img src={`/api/docs/${doc}/pages/${i}?w=200&v=${p.file}`} alt="" draggable="false" style:aspect-ratio={`${p.width} / ${p.height}`} />
        <span class="mono num">{i + 1}</span>
        {#if p.pdf}<span class="mono kind">PDF</span>{/if}
      </button>
    {/each}
  </div>
  {/if}

  <div class="page-acts" inert={notes.on}>
    {#if targets.length === 1 && pages.length > 1}
      <div class="group">
        <button class="tool" disabled={busy || n === 0} onclick={() => step(-1)} title={t("edit.earlier")} aria-label={t("edit.earlier")} data-testid="page-earlier">←</button>
        <button class="tool" disabled={busy || n >= pages.length - 1} onclick={() => step(1)} title={t("edit.later")} aria-label={t("edit.later")} data-testid="page-later">→</button>
      </div>
    {/if}
    {#if pages.length > 1}<button class="tool wide" aria-pressed={tapPick} onclick={() => { tapPick = !tapPick; if (!tapPick) picked = []; }} data-testid="tap-pick">{t("edit.tappick")}</button>{/if}
    {#if targets.length > 1}<span class="mono count">{t("edit.picked", { n: targets.length })}</span>{/if}
    <button class="ins-btn ins-btn--text" disabled={busy} onclick={remove} data-testid="page-remove">{targets.length > 1 ? t("edit.remove.n") : t("edit.remove")}</button>
    <button class="ins-btn ins-btn--text" disabled={busy} onclick={duplicate} data-testid="page-copy">{t("edit.copy")}</button>
    {#if targets.length === 1}<button class="ins-btn ins-btn--text" disabled={busy} onclick={blank} data-testid="page-blank">{t("edit.blank")}</button>{/if}
    {#if targets.length === 1 && pages.length > 1 && n > 0}
      <button class="ins-btn ins-btn--text" onclick={splitHere} title={t("edit.split.hint")}>{t("edit.split")}</button>
    {/if}
    {#if targets.length > 1}<a class="ins-btn ins-btn--text" href={`/api/docs/${doc}/file?format=pdf&pages=${targets.join(",")}&name=pages`} download data-testid="pages-pdf">{t("edit.pdf.these")}</a>{/if}
    <label class="mv">
      <span>{targets.length > 1 ? t("edit.move.n") : t("edit.move")}</span>
      <select class="field" onchange={(e) => { const v = e.currentTarget.value; e.currentTarget.value = ""; if (v) moveTo(v === "+" ? null : v, targets); }}>
        <option value="">…</option>
        {#each others as o (o.doc)}<option value={o.doc}>{o.label}</option>{/each}
        <option value="+">{t("doc.new")}</option>
      </select>
    </label>
    {#if pages.length > 1}<span class="hint">{t("edit.drag")}</span>{/if}
  </div>
</div>

<style>
  .found { list-style: none; margin: 0; padding: 0; display: flex; flex-wrap: wrap; gap: 4px 18px; font-size: 12px; color: var(--ins-ink-2); }
  .found.keep { visibility: hidden; }
  .found li { display: flex; align-items: center; gap: 6px; }
  .found li.off > span { opacity: .7; }
  .found b { color: var(--ins-ink); font-weight: 600; white-space: nowrap; }
  .found .swatch { width: 12px; height: 12px; border: 1px solid var(--ins-rule-mid); display: inline-block; }
  /* Each cleanup step: a switch with what it found beside it. */
  .flag { all: unset; cursor: pointer; display: inline-flex; align-items: center; gap: 6px; padding: 5px 0; color: var(--ins-ink); font-weight: 600; white-space: nowrap; }
  .flag i { width: 13px; height: 13px; border: 1px solid var(--ins-ink); background: var(--ins-panel); display: grid; place-items: center; font: 700 10px/1 var(--ins-sans); color: var(--ins-panel); }
  .flag[aria-pressed="true"] i { background: var(--ins-ink); }
  .flag[aria-pressed="true"] i::before { content: "✓"; }
  .flag:hover:not([disabled]) { color: var(--ins-accent); }
  .flag:focus-visible { outline: 2px solid var(--ins-accent); outline-offset: 2px; }
  .flag[disabled] { cursor: default; opacity: .5; }
  @media (pointer: coarse) { .flag { padding: 10px 0; } .flag i { width: 18px; height: 18px; font-size: 13px; } }
  .found .cmp { margin-left: auto; }
  .found .cmp button { user-select: none; -webkit-user-select: none; touch-action: none; }
  img.hidden { visibility: hidden; }
  .raw { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; background: var(--ins-sunken); padding: 24px; }
  .raw img { max-width: 100%; max-height: 100%; object-fit: contain; box-shadow: 0 1px 3px rgba(0,0,0,.2); }
  .raw .tag { position: absolute; top: 8px; left: 8px; font-size: 11px; background: var(--ins-ink); color: var(--ins-panel); padding: 3px 6px; }
  .editor { display: flex; flex-direction: column; gap: 10px; min-height: 0; flex: 1; }
  .thumb.picked { outline: 2px solid var(--ins-accent); outline-offset: 1px; }
  .thumb .kind { position: absolute; top: 4px; right: 4px; font-size: 9px; background: var(--ins-ink); color: var(--ins-panel); padding: 1px 4px; }
  .count { font-size: 12px; }
  .tools { flex: none; display: flex; flex-wrap: wrap; align-items: center; gap: 10px 14px; min-height: 44px; }
  .tools .ins-btn { padding-top: 8px; padding-bottom: 8px; }
  .where { font-size: 12px; color: var(--ins-ink-2); }
  .grow { flex: 1; }
  .group { display: flex; }
  .tool { all: unset; cursor: pointer; font-size: 14px; line-height: 1; padding: 8px 11px; border: 1px solid var(--ins-rule-mid); background: var(--ins-panel); min-width: 14px; text-align: center; }
  .group .tool + .tool { margin-left: -1px; }
  .tool:hover:not([disabled]) { border-color: var(--ins-ink); position: relative; }
  .tool[aria-pressed="true"] { background: var(--ins-ink); color: var(--ins-panel); border-color: var(--ins-ink); position: relative; }
  .tool[disabled] { opacity: .35; cursor: default; }
  .tool.wide { font-size: 13px; }
  .hint { font-size: 13px; color: var(--ins-ink-2); }
  .stagewrap { position: relative; flex: 1 1 0; min-height: 220px; display: flex; }
  .zoombox { position: absolute; top: 8px; right: 8px; z-index: 2; box-shadow: 0 1px 2px rgba(0,0,0,.08); }
  .stage { position: relative; flex: 1; min-width: 0; background: var(--ins-sunken); border: 1px solid var(--ins-rule-soft); overflow: auto; display: grid; place-items: center; }
  .stage.zoomed { place-items: start; }
  .frame { position: relative; margin: 24px; touch-action: none; user-select: none; line-height: 0; }
  .frame img { width: 100%; height: 100%; display: block; background: #fff; box-shadow: var(--ins-sheet-shadow); }
  .shade { position: absolute; inset: 0; background: rgb(0 0 0 / .5); pointer-events: none; }
  .box { position: absolute; outline: 2px solid var(--ins-accent); cursor: move; }
  .handle { position: absolute; width: 18px; height: 18px; background: var(--ins-accent); border: 2px solid #fff; }
  .nw { left: -10px; top: -10px; cursor: nwse-resize; }
  .ne { right: -10px; top: -10px; cursor: nesw-resize; }
  .sw { left: -10px; bottom: -10px; cursor: nesw-resize; }
  .se { right: -10px; bottom: -10px; cursor: nwse-resize; }
  .edge { position: absolute; }
  .edge.n, .edge.s { left: 12px; right: 12px; height: 12px; cursor: ns-resize; }
  .edge.n { top: -6px; }
  .edge.s { bottom: -6px; }
  .edge.e, .edge.w { top: 12px; bottom: 12px; width: 12px; cursor: ew-resize; }
  .edge.e { right: -6px; }
  .edge.w { left: -6px; }
  .marks { position: absolute; inset: 0; overflow: hidden; cursor: crosshair; touch-action: none; }
  .mark { position: absolute; outline: 2px dashed var(--ins-accent); outline-offset: -1px; box-sizing: border-box; }
  .mark.draft { background: rgb(0 0 0 / .75); }
  .mark.draft.white { background: rgb(255 255 255 / .85); outline-color: var(--ins-ink); }
  .unmark { all: unset; cursor: pointer; position: absolute; top: 2px; right: 2px; width: 22px; height: 22px; display: grid; place-items: center; background: var(--ins-accent); color: #fff; font-size: 15px; line-height: 1; }
  .unmark:hover { background: var(--ins-ink); }
  .working { position: absolute; inset: 0; display: grid; place-items: center; background: rgb(255 255 255 / .6); font-size: 13px; line-height: 1.3; }
  .strip[inert], .page-acts[inert] { opacity: .45; }
  .strip { flex: none; display: flex; gap: 10px; overflow-x: auto; padding: 4px 2px 8px; }
  @media (max-width: 899px) { .stagewrap { flex: none; height: 62vh; } }
  .thumb { all: unset; cursor: pointer; position: relative; flex: none; height: 104px; padding: 6px; border: 1px solid var(--ins-rule-soft); background: var(--ins-sunken); display: flex; align-items: center; }
  .thumb img { height: 100%; width: auto; display: block; background: #fff; box-shadow: var(--ins-sheet-shadow); }
  .thumb.on { border-color: var(--ins-ink); outline: 1px solid var(--ins-ink); }
  .thumb.before { box-shadow: -4px 0 0 var(--ins-accent); }
  .thumb.after { box-shadow: 4px 0 0 var(--ins-accent); }
  .num { position: absolute; left: 6px; bottom: 6px; background: var(--ins-panel); font-size: 11px; padding: 1px 5px; line-height: 1.3; }
  @media (pointer: coarse) {
    .handle { width: 28px; height: 28px; }
    .nw { left: -15px; top: -15px; } .ne { right: -15px; top: -15px; } .sw { left: -15px; bottom: -15px; } .se { right: -15px; bottom: -15px; }
    .unmark { width: 32px; height: 32px; font-size: 20px; }
    .thumb { height: 120px; }
  }
  @media (max-width: 899px) {
    .tools { gap: 8px; }
    .editor { scroll-margin-top: calc(var(--ins-bar-h) + 8px); }
    .where { flex: 1; }
    .undo { order: 0; }
    .where ~ .group:not(.undo) { order: 1; }
    .tool { padding: 11px 13px; }
    .page-acts .hint { display: none; }
    .found .cmp { margin-left: 0; }
  }
  .page-acts { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 16px; }
  .mv { display: flex; align-items: center; gap: 8px; font-size: 14px; }
</style>

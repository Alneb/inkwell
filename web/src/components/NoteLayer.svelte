<script>
  // The page's notes, drawn over it as the server will draw them, and the pointer's work on them.
  import { t } from "../lib/i18n.svelte.js";
  import { FONT, LEADING, FIELD_PAD } from "../lib/notes.svelte.js";

  let { notes, w, h } = $props(); // the page as shown, CSS pixels
  let layer = $state();
  let draft = $state(null); // a highlight being drawn
  let stroke = $state(null); // points being drawn, parts of the page
  let drag = null;
  const k = $derived(w / notes.W); // CSS pixels a point

  const at = (e) => {
    const r = layer.getBoundingClientRect();
    return [(e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height];
  };
  const clamp = (v) => Math.min(1, Math.max(0, v));
  /** Where a note's upright box goes on the page: its middle stays, it is turned around it. */
  function place(r, turn) {
    const [bw, bh] = [r[2] * w, r[3] * h];
    const [uw, uh] = turn % 2 ? [bh, bw] : [bw, bh];
    return `left:${r[0] * w + bw / 2 - uw / 2}px;top:${r[1] * h + bh / 2 - uh / 2}px;width:${uw}px;height:${uh}px;${turn ? `transform:rotate(${turn * 90}deg);` : ""}`;
  }
  // The same curve the server draws: each point pulls the line, which goes through the middles.
  function path(points, sw, sh) {
    const p = points.map(([x, y]) => [x * sw, y * sh]);
    let d = `M${p[0]}`;
    for (let i = 1; i < p.length - 1; i++) d += `Q${p[i]} ${(p[i][0] + p[i + 1][0]) / 2},${(p[i][1] + p[i + 1][1]) / 2}`;
    return d + `L${p[p.length - 1]}`;
  }

  function down(e) {
    if (e.button > 0 || notes.tool === "form") return;
    // A click beside the text being typed ends it.
    if (notes.editing) return void document.activeElement?.blur();
    e.preventDefault();
    const p = at(e);
    if (notes.tool === "text") {
      const size = notes.size;
      const key = notes.add({ kind: "text", text: "", size, color: notes.ink, r: [clamp(p[0]), Math.max(0, p[1] - (size * 0.6) / notes.H), 0.01, (LEADING * size) / notes.H] });
      notes.sel = notes.editing = key;
      notes.tool = "select";
      return;
    }
    layer.setPointerCapture(e.pointerId);
    if (notes.tool === "highlight") drag = { from: p };
    else if (notes.tool === "pen") stroke = [[clamp(p[0]), clamp(p[1])]];
    else notes.sel = null;
  }
  function grab(e, x, how) {
    if (e.button > 0 || notes.tool !== "select" || notes.editing === x.key) return;
    e.preventDefault();
    e.stopPropagation();
    document.activeElement?.blur?.();
    notes.sel = x.key;
    layer.setPointerCapture(e.pointerId);
    drag = { key: x.key, how, from: at(e), r: [...x.r], marked: false };
  }
  function move(e) {
    if (stroke) {
      for (const c of e.getCoalescedEvents?.() ?? [e]) {
        const p = at(c).map(clamp), l = stroke[stroke.length - 1];
        if (Math.hypot((p[0] - l[0]) * notes.W, (p[1] - l[1]) * notes.H) > 1 && stroke.length < 5000) stroke.push(p);
      }
      return;
    }
    if (!drag) return;
    const p = at(e);
    if (!drag.key) {
      const [a, b] = [drag.from.map(clamp), p.map(clamp)];
      draft = [Math.min(a[0], b[0]), Math.min(a[1], b[1]), Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1])];
      return;
    }
    const x = notes.list.find((y) => y.key === drag.key);
    const [dx, dy] = [p[0] - drag.from[0], p[1] - drag.from[1]];
    if (!x || (!drag.marked && Math.hypot(dx * w, dy * h) < 3)) return;
    if (!drag.marked) notes.mark();
    drag.marked = true;
    const [rx, ry, rw, rh] = drag.r;
    if (drag.how === "move") {
      // Its middle stays on the page.
      x.r = [Math.min(1 - rw / 2, Math.max(-rw / 2, rx + dx)), Math.min(1 - rh / 2, Math.max(-rh / 2, ry + dy)), rw, rh];
    } else if (x.kind === "highlight") {
      x.r = [rx, ry, Math.max(0.005, rw + dx), Math.max(0.005, rh + dy)];
    } else {
      const s = Math.min(1 / Math.max(rw, rh), Math.max(0.1, Math.max((rw + dx) / rw, (rh + dy) / rh)));
      x.r = [rx, ry, rw * s, rh * s];
    }
  }
  function up() {
    if (stroke) {
      const xs = stroke.map((p) => p[0]), ys = stroke.map((p) => p[1]);
      const [l, tp] = [Math.min(...xs), Math.min(...ys)];
      const [bw, bh] = [Math.max(0.0005, Math.max(...xs) - l), Math.max(0.0005, Math.max(...ys) - tp)];
      notes.add({ kind: "ink", r: [l, tp, bw, bh], points: stroke.map(([x, y]) => [(x - l) / bw, (y - tp) / bh]), width: notes.width, color: notes.ink });
      stroke = null;
    } else if (draft) {
      if (draft[2] > 0.003 && draft[3] > 0.003) notes.add({ kind: "highlight", r: [...draft], color: notes.tint });
      draft = null;
    }
    drag = null;
  }
  function cancel() {
    drag = stroke = draft = null;
  }
  function typed(e, x) {
    x.text = e.currentTarget.value;
    notes.fit(x);
  }
  function typedOut(x) {
    if (notes.editing === x.key) notes.editing = null;
    if (!x.text.trim()) {
      notes.list = notes.list.filter((y) => y.key !== x.key);
      if (notes.sel === x.key) notes.sel = null;
    }
  }
  // The layer holds the pointer while a note is dragged, so the double click arrives there, not at the note.
  function retype(x) {
    if (notes.tool !== "select" || x.kind !== "text") return;
    notes.mark();
    notes.sel = notes.editing = x.key;
  }
  const focus = (el) => {
    el.focus();
    el.setSelectionRange(el.value.length, el.value.length);
  };
  function key(e) {
    if (e.key === "Escape") {
      e.stopPropagation();
      e.currentTarget.blur();
    }
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions (a drawing surface) -->
<div class={`layer ${notes.tool}`} bind:this={layer} data-testid="note-area" onpointerdown={down} onpointermove={move} onpointerup={up} onpointercancel={cancel} ondblclick={() => notes.picked && !notes.picked.field && retype(notes.picked)}>
  {#each notes.list as x (x.key)}
    {#if !(x.field && notes.tool === "form")}
      {@const [uw, uh] = notes.dims(x)}
      <div class="note" class:sel={notes.sel === x.key} class:filled={x.field} class:tint={x.kind === "highlight"} style={place(x.r, x.turn)} data-testid="note" data-kind={x.kind} onpointerdown={(e) => !x.field && grab(e, x, "move")}>
        {#if x.cover}<div class="cover"></div>{/if}
        {#if x.kind === "text"}
          {#if notes.editing === x.key}
            <textarea use:focus wrap="off" spellcheck="false" aria-label={t("note.text")} value={x.text} style:font={`${x.size * k}px/${LEADING} ${FONT}`} style:color={x.color} oninput={(e) => typed(e, x)} onblur={() => typedOut(x)} onkeydown={key} onpointerdown={(e) => e.stopPropagation()} data-testid="note-input"></textarea>
          {:else}
            {@const one = x.field && !x.text.includes("\n") && uh < 3 * x.size}
            <div class="text" style:font={`${x.size * k}px/${LEADING} ${FONT}`} style:color={x.color} style:padding-left={x.field ? `${FIELD_PAD * k}px` : null} style:padding-top={one ? `${((uh - LEADING * x.size) / 2) * k}px` : null}>{x.text}</div>
          {/if}
        {:else if x.kind === "highlight"}
          <div class="fill" style:background={x.color}></div>
        {:else if x.kind === "ink"}
          <svg viewBox={`0 0 ${uw} ${uh}`} preserveAspectRatio="none"><path d={path(x.points, uw, uh)} stroke={x.color} stroke-width={x.width} /></svg>
        {:else if x.kind === "image"}
          <img src={`/api/docs/${notes.doc}/images/${x.file}`} alt={t("note.sign")} draggable="false" />
        {:else if x.kind === "check"}
          {@const s = Math.min(uw, uh) * 0.3}
          <svg viewBox={`0 0 ${uw} ${uh}`}><path d={`M${uw / 2 - s},${uh / 2 - s}L${uw / 2 + s},${uh / 2 + s}M${uw / 2 - s},${uh / 2 + s}L${uw / 2 + s},${uh / 2 - s}`} stroke={x.color} stroke-width={Math.max(0.6, s * 0.28)} /></svg>
        {/if}
      </div>
      {#if notes.sel === x.key && x.kind !== "text" && notes.tool === "select"}
        <span class="grip" role="presentation" style:left={`${(x.r[0] + x.r[2]) * w}px`} style:top={`${(x.r[1] + x.r[3]) * h}px`} onpointerdown={(e) => grab(e, x, "size")} data-testid="note-grip"></span>
      {/if}
    {/if}
  {/each}
  {#if notes.tool === "form"}
    {#each notes.fields as f (f.id)}
      <div class="ask" style={place(f.r, f.turn)}>
        {#if f.kind === "check"}
          <button class="tick" role="checkbox" aria-checked={notes.fieldOn(f)} aria-label={f.name} title={f.name} onclick={() => notes.setOn(f, !notes.fieldOn(f))} data-testid="field-check">{notes.fieldOn(f) ? "✕" : ""}</button>
        {:else if f.kind === "choice" && f.options.length}
          {@const v = notes.fieldText(f)}
          <select aria-label={f.name} title={f.name} value={v} style:font={`${notes.fieldSize(f, v) * k}px/${LEADING} ${FONT}`} onchange={(e) => notes.setText(f, e.currentTarget.value)} data-testid="field-choice">
            {#each [...new Set(["", v, ...f.options])] as o (o)}<option>{o}</option>{/each}
          </select>
        {:else}
          {@const v = notes.fieldText(f)}
          <svelte:element this={f.multiline ? "textarea" : "input"} role="textbox" tabindex="0" wrap="off" aria-label={f.name} title={f.name} value={v} style={`font:${notes.fieldSize(f, v) * k}px/${LEADING} ${FONT};padding:0 ${FIELD_PAD * k}px`} onchange={(e) => notes.setText(f, e.currentTarget.value)} data-testid="field-text"></svelte:element>
        {/if}
      </div>
    {/each}
  {/if}
  {#if draft}<div class="note tint" style={place(draft, 0)}><div class="fill" style:background={notes.tint}></div></div>{/if}
  {#if stroke}<svg class="live" viewBox={`0 0 ${notes.W} ${notes.H}`}><path d={path(stroke, notes.W, notes.H)} stroke={notes.ink} stroke-width={notes.width} /></svg>{/if}
</div>

<style>
  .layer { position: absolute; inset: 0; overflow: hidden; touch-action: none; line-height: normal; }
  .layer.text { cursor: text; }
  .layer.highlight, .layer.pen { cursor: crosshair; }
  .layer.form { touch-action: auto; }
  .note { position: absolute; }
  .note.tint { mix-blend-mode: multiply; }
  .layer.select .note:not(.filled) { cursor: move; }
  .layer.select .note:not(.filled):hover { outline: 1px dashed var(--ins-accent); outline-offset: 2px; }
  .layer.select .note.sel { outline: 2px solid var(--ins-accent); outline-offset: 2px; }
  .layer:not(.select) .note, .note.filled { pointer-events: none; }
  .note .text, textarea { white-space: pre; }
  .note textarea { all: unset; position: absolute; inset: 0; white-space: pre; overflow: visible; min-width: 1ch; box-sizing: border-box; cursor: text; user-select: text; }
  .fill { position: absolute; inset: 0; }
  .cover { position: absolute; inset: 1.5px; background: #fff; }
  .note .text { position: relative; }
  .note img { width: 100%; height: 100%; display: block; }
  svg { position: absolute; inset: 0; width: 100%; height: 100%; overflow: visible; fill: none; stroke-linecap: round; stroke-linejoin: round; }
  .live { pointer-events: none; }
  .grip { position: absolute; width: 14px; height: 14px; margin: -5px; background: var(--ins-accent); border: 2px solid #fff; cursor: nwse-resize; }
  .ask { position: absolute; }
  .ask > :global(*) { all: unset; display: block; width: 100%; height: 100%; box-sizing: border-box; background: #eaf1ff; color: #000; outline: 1px solid #7a9be0; user-select: text; white-space: pre; overflow: hidden; }
  .ask > :global(select) { cursor: pointer; }
  .ask > :global(:focus) { outline: 2px solid var(--ins-accent); }
  .ask .tick { cursor: pointer; display: grid; place-items: center; text-align: center; font-size: 12px; line-height: 1; }
  @media (pointer: coarse) { .grip { width: 26px; height: 26px; margin: -10px; } }
</style>

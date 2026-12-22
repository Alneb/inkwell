<script>
  // A signature: drawn here, or taken from a picture (its white paper made clear). The last one
  // is remembered in this browser only, until forgotten.
  import { t } from "../lib/i18n.svelte.js";
  let { onuse, onclose } = $props();
  const KEY = "iw_signature";
  let kept = $state(null);
  try { kept = localStorage.getItem(KEY); } catch {}
  let canvas = $state(), box = $state(), drawn = $state(false), error = $state(""), keep = $state(true);
  let last = null;
  $effect(() => { box.showModal(); });

  const at = (e) => {
    const r = canvas.getBoundingClientRect();
    return [((e.clientX - r.left) / r.width) * canvas.width, ((e.clientY - r.top) / r.height) * canvas.height];
  };
  function down(e) {
    e.preventDefault();
    canvas.setPointerCapture(e.pointerId);
    last = at(e);
    line(last);
  }
  function line(p) {
    const g = canvas.getContext("2d");
    g.lineWidth = 6;
    g.lineCap = g.lineJoin = "round";
    g.strokeStyle = "#10204a";
    g.beginPath();
    g.moveTo(...last);
    g.lineTo(...p);
    g.stroke();
    last = p;
    drawn = true;
  }
  function move(e) {
    if (last) for (const c of e.getCoalescedEvents?.() ?? [e]) line(at(c));
  }
  function wipe() {
    canvas.getContext("2d").clearRect(0, 0, canvas.width, canvas.height);
    drawn = false;
  }
  // Cut to what is drawn, as a PNG.
  function trimmed(c) {
    const g = c.getContext("2d"), d = g.getImageData(0, 0, c.width, c.height).data;
    let [x0, y0, x1, y1] = [c.width, c.height, -1, -1];
    for (let y = 0; y < c.height; y++)
      for (let x = 0; x < c.width; x++)
        if (d[(y * c.width + x) * 4 + 3] > 8) {
          x0 = Math.min(x0, x); x1 = Math.max(x1, x); y0 = Math.min(y0, y); y1 = Math.max(y1, y);
        }
    if (x1 < 0) return null;
    const o = document.createElement("canvas");
    [o.width, o.height] = [x1 - x0 + 1, y1 - y0 + 1];
    o.getContext("2d").drawImage(c, -x0, -y0);
    return o;
  }
  async function use(c) {
    const o = trimmed(c);
    if (!o) return (error = t("sign.empty"));
    if (keep) try { localStorage.setItem(KEY, o.toDataURL("image/png")); } catch {}
    onuse(await new Promise((r) => o.toBlob(r, "image/png")));
  }
  async function useKept() {
    onuse(await (await fetch(kept)).blob());
  }
  function forget() {
    try { localStorage.removeItem(KEY); } catch {}
    kept = null;
  }
  async function file(f) {
    if (!f) return;
    error = "";
    try {
      const i = await createImageBitmap(f);
      const k = Math.min(1, 1400 / Math.max(i.width, i.height));
      const c = document.createElement("canvas");
      [c.width, c.height] = [Math.max(1, Math.round(i.width * k)), Math.max(1, Math.round(i.height * k))];
      const g = c.getContext("2d");
      g.drawImage(i, 0, 0, c.width, c.height);
      const px = g.getImageData(0, 0, c.width, c.height), d = px.data;
      // Paper (light in every colour) clears, ink stays, what is between fades.
      for (let k = 0; k < d.length; k += 4) d[k + 3] = Math.min(d[k + 3], Math.max(0, Math.min(255, ((215 - Math.min(d[k], d[k + 1], d[k + 2])) * 255) / 80)));
      g.putImageData(px, 0, 0);
      await use(c);
    } catch {
      error = t("sign.bad");
    }
  }
</script>

<dialog bind:this={box} {onclose} aria-label={t("note.sign")}>
  <h2>{t("note.sign")}</h2>
  {#if kept}
    <div class="kept">
      <img src={kept} alt={t("sign.kept")} />
      <button class="ins-btn ins-btn--primary" onclick={useKept} data-testid="sign-kept">{t("sign.use.kept")}</button>
      <button class="ins-btn ins-btn--text" onclick={forget}>{t("sign.forget")}</button>
    </div>
  {/if}
  <p>{t("sign.draw")}</p>
  <canvas bind:this={canvas} width="1200" height="420" onpointerdown={down} onpointermove={move} onpointerup={() => (last = null)} onpointercancel={() => (last = null)} data-testid="sign-pad"></canvas>
  <label class="keep"><input type="checkbox" bind:checked={keep} /> {t("sign.keep")}</label>
  {#if error}<p class="error-box">{error}</p>{/if}
  <div class="row">
    <label class="ins-btn ins-btn--text">{t("sign.file")}<input type="file" accept="image/png,image/jpeg" hidden onchange={(e) => file(e.currentTarget.files[0])} data-testid="sign-file" /></label>
    <span class="grow"></span>
    <button class="ins-btn ins-btn--text" disabled={!drawn} onclick={wipe}>{t("sign.wipe")}</button>
    <button class="ins-btn ins-btn--text" onclick={() => box.close()}>{t("cancel")}</button>
    <button class="ins-btn ins-btn--primary" disabled={!drawn} onclick={() => use(canvas)} data-testid="sign-use">{t("sign.use")}</button>
  </div>
</dialog>

<style>
  dialog { border: 1px solid var(--ins-ink); background: var(--ins-panel); color: var(--ins-ink); padding: 18px; width: min(640px, calc(100vw - 24px)); box-sizing: border-box; }
  dialog::backdrop { background: rgb(0 0 0 / .4); }
  h2 { margin: 0 0 10px; font-size: 18px; }
  p { margin: 8px 0; font-size: 14px; }
  canvas { width: 100%; height: auto; display: block; background: #fff; border: 1px solid var(--ins-rule-mid); touch-action: none; cursor: crosshair; }
  .kept { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; padding-bottom: 12px; border-bottom: 1px solid var(--ins-rule-soft); }
  .kept img { height: 54px; max-width: 220px; object-fit: contain; background: #fff; padding: 4px; }
  .keep { display: flex; gap: 8px; align-items: center; font-size: 13px; margin: 10px 0; }
  .row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 14px; }
  .grow { flex: 1; }
</style>

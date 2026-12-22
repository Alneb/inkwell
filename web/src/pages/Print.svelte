<script>
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import { api } from "../lib/api.js";
  import { go, route } from "../lib/route.svelte.js";
  import JobRow from "../components/JobRow.svelte";
  import Preview from "../components/Preview.svelte";
  import Stepper from "../components/Stepper.svelte";
  import Corrections from "../components/Corrections.svelte";

  const c = $derived(store.info.choices);
  let file = $state(null);
  let dragging = $state(false);
  let copies = $state(1);
  let pages = $state("");
  let sides = $state("one-sided");
  let color = $state(null);
  let quality = $state(null);
  let media = $state(null);
  let mediaType = $state(null);
  let scaling = $state("auto");
  let corrections = $state(true);
  let perSheet = $state(1);
  let sending = $state(false);
  let draft = $state(null); // the uploaded file, ready to print: { id, pages, previews, sizes }
  let uploading = $state(null); // fraction while the picked file goes up
  let error = $state("");
  let sentId = $state(null);
  let input;

  $effect(() => {
    color ??= c["color-mode-default"];
    quality ??= c["quality-default"];
    media ??= c["media-default"];
    mediaType ??= c["media-type-default"];
  });
  const sent = $derived(sentId && store.jobs.find((j) => j.id === sentId));

  // A file shared from another app (the installed app's share target) arrives as ?shared=ID.
  $effect(() => {
    const id = route.query.get("shared");
    if (!id) return;
    go("/print", true);
    fetch(`/api/shared/${encodeURIComponent(id)}`)
      .then(async (r) => {
        if (!r.ok) throw new Error((await r.json().catch(() => ({}))).error || r.statusText);
        const name = decodeURIComponent(r.headers.get("x-file-name") || "shared");
        pick(new File([await r.blob()], name));
      })
      .catch((e) => (error = e.message));
  });
  const mb = $derived(Math.floor(c["max-bytes"] / 1e6));

  function mediaLabel(m) {
    const mm = (h) => Math.round(h / 100);
    return `${m.ppd.replace(/([a-z])([A-Z0-9])/g, "$1 $2")} · ${mm(m.size[0])}×${mm(m.size[1])} mm`;
  }
  let picks = 0;
  async function pick(f) {
    if (!f) return;
    const mine = ++picks;
    if (draft) api.draftDelete(draft.id).catch(() => {});
    file = f;
    draft = null;
    error = "";
    sentId = null;
    uploading = 0;
    try {
      const d = await api.draft(f, (x) => mine === picks && (uploading = x));
      if (mine === picks) draft = d;
    } catch (e) {
      if (mine === picks) error = e.message;
    } finally {
      if (mine === picks) uploading = null;
    }
  }
  const mediaSize = $derived(c.media.find((m) => m.name === media)?.size ?? [21000, 29700]);
  function onDrop(e) {
    e.preventDefault();
    dragging = false;
    pick(e.dataTransfer.files?.[0]);
  }
  async function send() {
    error = "";
    sending = true;
    try {
      const r = await api.draftPrint(draft.id, {
        copies,
        "page-ranges": pages.trim(),
        sides: sides === "booklet" ? null : sides,
        booklet: sides === "booklet" ? 1 : null,
        "number-up": sides === "booklet" || perSheet === 1 ? null : perSheet,
        "color-mode": color,
        quality,
        media,
        "media-type": mediaType,
        scaling,
        filters: corrections ? null : "off",
      });
      sentId = r.id;
    } catch (e) {
      error = e.message;
    } finally {
      sending = false;
    }
  }
</script>

<div class="print">
  <div class="main">
    <h1 class="ins-title">{t("print.title")}</h1>
    <label
      class="drop"
      class:dragging
      class:has={file}
      ondragover={(e) => { e.preventDefault(); dragging = true; }}
      ondragleave={() => (dragging = false)}
      ondrop={onDrop}
    >
      <input bind:this={input} type="file" accept="application/pdf,image/jpeg,image/png,application/postscript,.pdf,.jpg,.jpeg,.png,.ps" class="sr-only" onchange={(e) => pick(e.currentTarget.files?.[0])} />
      {#if file}
        <span class="fname">{file.name}</span>
        <span class="mono muted">{file.size < 1e6 ? `${Math.max(1, Math.round(file.size / 1e3))} kB` : `${(file.size / 1e6).toFixed(1)} MB`}</span>
        <span class="ins-btn ins-btn--text">{t("print.another")}</span>
      {:else}
        <span class="ins-btn ins-btn--secondary">{t("print.pick")}</span>
        <span class="muted">{t("print.drop")}</span>
        <span class="mono muted small">{t("print.kinds", { mb })}</span>
      {/if}
    </label>
    {#if uploading !== null}
      <div class="mono muted small">{uploading < 1 ? t("print.uploading", { pct: Math.round(uploading * 100) }) : t("preview.preparing")}</div>
    {:else if draft}
      <Preview
        {draft}
        ranges={pages}
        {perSheet}
        booklet={sides === "booklet"}
        twoSided={sides.startsWith("two-sided")}
        sheet={mediaSize}
        gray={color === "monochrome"}
      />
    {/if}
    {#if sent}
      <div class="sent">
        <p class="ok">{t("print.queued")} <a href="/queue" data-nav class="ins-btn--text">{t("print.follow")}</a></p>
        <JobRow job={sent} />
      </div>
    {/if}
  </div>

  <div class="opts">
    <div class="ins-label head">{t("print.options")}</div>
    <div class="row">
      <label for="copies">{t("print.copies")}</label>
      <Stepper id="copies" bind:value={copies} label={t("print.copies")} />
    </div>
    <div class="row">
      <label for="pages">{t("print.pages")}</label>
      <input id="pages" class="field pages" placeholder={t("print.pages.all")} title={t("print.pages.hint")} bind:value={pages} />
    </div>
    {#if c.sides.length > 1}
      <div class="row stack">
        <div>{t("print.sides")}</div>
        <div class="ins-seg">
          {#each [["one-sided", "one"], ["two-sided-long-edge", "long"], ["two-sided-short-edge", "short"], ...(c.booklet ? [["booklet", "booklet"]] : [])] as [v, k] (v)}
            <button type="button" aria-pressed={sides === v} onclick={() => (sides = v)}>{t("print.sides." + k)}</button>
          {/each}
        </div>
        {#if sides === "booklet"}<div class="hint">{t("print.booklet.hint")}</div>
        {:else if sides !== "one-sided"}<div class="hint">{t("print.sides.hint")}</div>{/if}
      </div>
    {/if}
    {#if c["number-up"]?.length > 1 && sides !== "booklet"}
      <div class="row stack">
        <div>{t("print.persheet")}</div>
        <div class="ins-seg">
          {#each c["number-up"] as n (n)}
            <button type="button" aria-pressed={perSheet === n} onclick={() => (perSheet = n)}>{n}</button>
          {/each}
        </div>
      </div>
    {/if}
    <div class="row stack">
      <div>{t("print.color")}</div>
      <div class="ins-seg">
        {#each c["color-mode"] as v (v)}
          <button type="button" aria-pressed={color === v} onclick={() => (color = v)}>{t("print.color." + v)}</button>
        {/each}
      </div>
    </div>
    <div class="row stack">
      <div>{t("print.quality")}</div>
      <div class="ins-seg">
        {#each c.quality as v (v)}
          <button type="button" aria-pressed={quality === v} onclick={() => (quality = v)}>{t("print.quality." + v)}</button>
        {/each}
      </div>
    </div>
    <div class="row">
      <label for="media">{t("print.paper")}</label>
      <select id="media" class="field" bind:value={media}>
        {#each c.media as m (m.name)}<option value={m.name}>{mediaLabel(m)}</option>{/each}
      </select>
    </div>
    {#if c["media-type"].length > 1}
      <div class="row">
        <label for="mtype">{t("print.type")}</label>
        <select id="mtype" class="field" bind:value={mediaType}>
          {#each c["media-type"] as v (v)}<option value={v}>{t("print.type." + v)}</option>{/each}
        </select>
      </div>
    {/if}
    <div class="row">
      <label for="scaling">{t("print.size")}</label>
      <select id="scaling" class="field" bind:value={scaling}>
        {#each c.scaling as v (v)}<option value={v}>{t("print.scaling." + v)}</option>{/each}
      </select>
    </div>
    {#if c.filters?.length}<div class="row stack"><Corrections bind:on={corrections} /></div>{/if}
    <div class="go">
      {#if error}<div class="error-box">{error}</div>{/if}
      <button class="ins-btn ins-btn--primary btn-block" disabled={!draft || sending} onclick={send}>
        {sending ? t("print.sending.short") : uploading !== null ? t("print.uploading", { pct: Math.round(uploading * 100) }) : t("print.go")}
      </button>
    </div>
  </div>
</div>

<style>
  .print { display: flex; flex-wrap: wrap; min-height: 100%; }
  .main { flex: 999 1 420px; min-width: 0; padding: 24px var(--pad); display: flex; flex-direction: column; gap: 16px; }
  h1 { margin: 0; }
  .drop { border: 1px dashed var(--ins-ink-3); background: var(--ins-sunken); min-height: 220px; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; padding: 24px; cursor: pointer; text-align: center; }
  .drop.dragging { border-color: var(--ins-accent); border-style: solid; }
  .drop.has { border-style: solid; border-color: var(--ins-rule-soft); background: var(--ins-panel); min-height: 0; flex-direction: row; flex-wrap: wrap; justify-content: flex-start; gap: 6px 16px; padding: 14px 16px; text-align: left; }
  .drop.has .ins-btn { margin-left: auto; }
  .fname { font-size: 16px; font-weight: 600; overflow-wrap: anywhere; word-break: break-word; }
  .small { font-size: 12px; }
  .sent p { margin: 0 0 4px; }
  .opts { flex: 1 1 320px; max-width: 100%; background: var(--ins-panel); border-left: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; }
  @media (min-width: 900px) { .opts { max-width: 380px; } }
  .head { padding: 24px var(--pad) 8px; }
  .pages { width: 120px; text-align: right; }
  select.field { max-width: 60%; }
  /* The button stays in reach however long the options are (on a phone, above the tabs). */
  .go { margin-top: auto; position: sticky; bottom: 0; z-index: 1; padding: 16px var(--pad); border-top: 1px solid var(--ins-rule); display: flex; flex-direction: column; gap: 12px; background: var(--ins-panel); }
  @media (max-width: 899px) { .opts { border-left: 0; border-top: 1px solid var(--ins-rule-soft); } .go { bottom: calc(51px + env(safe-area-inset-bottom)); padding: 12px var(--pad); } }
</style>

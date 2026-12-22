<script>
  // Scan settings, the scan button, and the page appearing as the head moves.
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import { runScan } from "../lib/scan.js";

  let { doc = null, kind = $bindable("document"), color = $bindable("color"), dpi = $bindable(null), showKind = true, showColor = true, label = null, ondone, running = $bindable(null), bigLive = false } = $props();
  // More settings: the part of the glass, and each cleanup step (defaults follow the kind).
  let area = $state(localStorage.getItem("iw_scan_area") ?? "glass");
  let white = $state(true), edges = $state(true), crop = $state(true);
  let open = $state(false);
  $effect(() => {
    const on = kind === "document";
    white = on;
    edges = on;
    crop = on;
  });
  $effect(() => localStorage.setItem("iw_scan_area", area));
  const custom = $derived((kind === "document") !== white || white !== edges || edges !== crop || area !== "glass");
  const caps = $derived(store.info.scanner);
  const resolutions = $derived((color === "color" ? caps?.color : caps?.gray) ?? []);
  // running: { lines, height, width, live, state } while a scan runs (shown large elsewhere when bigLive).
  export function cancel() {
    ctl?.abort();
  }
  let error = $state("");
  let ctl = null;

  $effect(() => {
    if (resolutions.length && !resolutions.includes(dpi)) dpi = resolutions.includes(kind === "photo" ? 600 : 300) ? (kind === "photo" ? 600 : 300) : resolutions.at(-1);
  });
  const quality = (r) => (r <= 100 ? "fast" : r <= 200 ? "normal" : r <= 300 ? "fine" : "finest");

  async function scan() {
    error = "";
    ctl = new AbortController();
    running = { lines: 0, height: null, live: null, state: "scanning" };
    try {
      const end = await runScan({ doc, color, dpi, kind, area, white, edges, crop }, (s) => (running = s), ctl.signal);
      if (end.state === "done") ondone?.(end);
      else if (end.state === "failed") error = end.error;
    } catch (e) {
      error = e.message;
    } finally {
      running = null;
      ctl = null;
    }
  }
</script>

{#if !caps}
  <p class="error-box">{t("scan.none")}</p>
{:else}
  {#if !running}
    <div class="opts">
      {#if showKind}
        <div class="ins-seg">
          <button type="button" aria-pressed={kind === "document"} onclick={() => (kind = "document")}>{t("scan.document")}</button>
          <button type="button" aria-pressed={kind === "photo"} onclick={() => (kind = "photo")}>{t("scan.photo")}</button>
        </div>
      {/if}
      {#if showColor}<div class="ins-seg">
        {#if caps.color}<button type="button" aria-pressed={color === "color"} onclick={() => (color = "color")}>{t("scan.color")}</button>{/if}
        {#if caps.gray}<button type="button" aria-pressed={color === "gray"} onclick={() => (color = "gray")}>{t("scan.gray")}</button>{/if}
      </div>{/if}
      <label class="res">
        <span>{t("scan.resolution")}</span>
        <select class="field" bind:value={dpi}>
          {#each resolutions as r (r)}<option value={r}>{r} {t("scan.dpi")} · {t("scan.q." + quality(r))}</option>{/each}
        </select>
      </label>
      <details class="more" bind:open>
        <summary>{t("scan.more.settings")}{#if custom && !open}<span class="dot" aria-hidden="true"></span>{/if}</summary>
        <div class="more-body">
          <div class="stack">
            <span>{t("scan.area")}</span>
            <div class="ins-seg area">
              {#each ["glass", "a4", "letter"] as a (a)}<button type="button" aria-pressed={area === a} onclick={() => (area = a)}>{t("scan.area." + a)}</button>{/each}
            </div>
          </div>
          <label class="check"><input type="checkbox" bind:checked={white} /> {t("scan.clean.white")}</label>
          <label class="check"><input type="checkbox" bind:checked={edges} /> {t("scan.clean.edges")}</label>
          <label class="check"><input type="checkbox" bind:checked={crop} /> {t("scan.clean.crop")}</label>
        </div>
      </details>
      {#if !open}<p class="hint">{white || edges || crop ? t("scan.document.hint") : t("scan.photo.hint")}</p>{/if}
    </div>
    {#if error}<p class="error-box">{error}</p>{/if}
    <!-- On a phone it stays at hand, above the tabs. -->
    <div class="scan-go"><button class="ins-btn ins-btn--primary btn-block" onclick={scan}>{label ?? t("scan.go")}</button></div>
  {:else}
    <div class="live">
      {#if bigLive}
        <p class="muted small">{t("scan.live.there")}</p>
      {:else}
        <div class="sheet">
          {#if running.live}<img src={running.live} alt={t("scan.live")} />{:else}<span class="muted">{t("scan.starting")}</span>{/if}
        </div>
      {/if}
      <div class="ins-progress"><i style="width: {running.height ? Math.round((100 * running.lines) / running.height) : 0}%"></i></div>
      <div class="row-line">
        <span class="mono muted">{running.height ? Math.round((100 * running.lines) / running.height) : 0} %</span>
        <button class="ins-btn ins-btn--text" onclick={() => ctl?.abort()}>{t("cancel")}</button>
      </div>
    </div>
  {/if}
{/if}

<style>
  .opts { display: flex; flex-direction: column; gap: 12px; margin-bottom: 16px; }
  .res { display: flex; justify-content: space-between; align-items: center; gap: 12px; font-size: 14px; }
  .hint { margin: 0; }
  .more { border-top: 1px solid var(--ins-rule-faint); padding-top: 10px; }
  .more summary { cursor: pointer; font-size: 14px; color: var(--ins-ink-2); display: flex; align-items: center; gap: 8px; }
  .more summary:hover { color: var(--ins-ink); }
  .dot { width: 6px; height: 6px; background: var(--ins-accent); display: inline-block; }
  .more-body { display: flex; flex-direction: column; gap: 10px; padding-top: 12px; }
  .stack { display: flex; flex-direction: column; gap: 8px; font-size: 14px; }
  .check { display: flex; gap: 8px; align-items: center; font-size: 14px; }
  .error-box { margin: 0 0 12px; }
  .live { display: flex; flex-direction: column; gap: 10px; }
  .sheet { background: var(--ins-sunken); border: 1px solid var(--ins-rule-soft); min-height: 320px; display: flex; align-items: flex-start; justify-content: center; padding: 16px; }
  .sheet img { max-width: 100%; max-height: 60vh; box-shadow: var(--ins-sheet-shadow); background: #fff; }
  .sheet span { align-self: center; }
  .small { margin: 0; font-size: 13px; }
  .row-line { display: flex; justify-content: space-between; align-items: center; }
  @media (max-width: 899px) {
    .scan-go { position: fixed; left: 0; right: 0; bottom: calc(51px + env(safe-area-inset-bottom)); padding: 10px var(--pad); background: var(--ins-panel); border-top: 1px solid var(--ins-rule-soft); z-index: 4; }
    /* Working on a page (cutting, writing): the screen is for that. */
    :global(main:has(.editor.editing)) .scan-go { display: none; }
    :global(main:has(.scan-go)) { padding-bottom: 150px; }
  }
</style>

<script>
  // The page being scanned, large where the document is: a sheet the size the page will be,
  // filling in from the top as the head moves. A new picture replaces the old one only once
  // it has loaded, so the page never flickers.
  import { t } from "../lib/i18n.svelte.js";

  let { running, oncancel } = $props();
  let stageW = $state(0), stageH = $state(0);
  let shown = $state(null);

  $effect(() => {
    const url = running?.live;
    if (!url) return;
    const img = new Image();
    img.onload = () => (shown = url);
    img.src = url;
  });
  const w = $derived(running?.width || 2550), h = $derived(running?.height || 3508);
  const fit = $derived(stageW && stageH ? Math.min((stageW - 48) / w, (stageH - 48) / h) : 0);
  const pct = $derived(running?.height ? Math.round((100 * running.lines) / running.height) : 0);
</script>

<div class="live-big" data-testid="live-big">
  <div class="stage" bind:clientWidth={stageW} bind:clientHeight={stageH}>
    {#if fit}
      <div class="sheet" style:width={`${Math.round(w * fit)}px`} style:height={`${Math.round(h * fit)}px`}>
        {#if shown}<img src={shown} alt={t("scan.live")} />{:else}<span class="muted mono">{t("scan.starting")}</span>{/if}
        <div class="head" style:top={`${pct}%`}></div>
      </div>
    {/if}
  </div>
  <div class="bar">
    <div class="ins-progress"><i style="width: {pct}%"></i></div>
    <span class="mono">{pct} %</span>
    {#if oncancel}<button class="ins-btn ins-btn--text" onclick={oncancel}>{t("cancel")}</button>{/if}
  </div>
</div>

<style>
  .live-big { display: flex; flex-direction: column; gap: 10px; flex: 1; min-height: 0; }
  .stage { flex: 1 1 0; min-height: 240px; background: var(--ins-sunken); border: 1px solid var(--ins-rule-soft); display: grid; place-items: center; overflow: hidden; }
  .sheet { position: relative; background: #fff; box-shadow: var(--ins-sheet-shadow); overflow: hidden; display: flex; align-items: flex-start; justify-content: center; }
  .sheet img { width: 100%; display: block; }
  .sheet span { align-self: center; margin: auto; }
  .head { position: absolute; left: 0; right: 0; height: 2px; background: var(--ins-accent); opacity: .7; transition: top .6s linear; }
  .bar { display: flex; align-items: center; gap: 12px; }
  .bar .ins-progress { flex: 1; }
</style>

<script>
  import { t } from "../lib/i18n.svelte.js";
  import { inkName } from "../lib/words.js";
  let { supplies = [], small = false } = $props();
</script>

<div class="inks" class:small>
  {#each supplies as s (s.name)}
    <div class="ink">
      <div>{inkName(s.name)}</div>
      {#if s.level >= 0}
        <div class="ins-gauge" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow={s.level} aria-label={inkName(s.name)}>
          <i style="width: {s.level}%"></i>
        </div>
        <div class="pct">{s.level} %</div>
      {:else}
        <div class="ins-gauge ins-gauge--absent"></div>
        <div class="pct fail">{s.level === -1 ? t("none") : t("unknown")}</div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .inks { display: flex; flex-direction: column; gap: 12px; font: var(--ins-num); }
  .ink { display: grid; grid-template-columns: 64px minmax(0, 1fr) 64px; align-items: center; gap: 10px; }
  .pct { text-align: right; }
  .ins-gauge { position: relative; background: repeating-linear-gradient(90deg, transparent 0 calc(10% - 1px), var(--ins-rule-mid) calc(10% - 1px) 10%); }
  .ins-gauge > i { position: absolute; left: 0; top: 0; bottom: 0; }
  .small { gap: 10px; font-size: 11px; }
  .small .ink { grid-template-columns: 48px minmax(0, 1fr) 50px; gap: 8px; }
  .small .ins-gauge { height: 10px; }
</style>

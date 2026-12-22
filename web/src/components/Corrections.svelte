<script>
  // What inkwell does to every page before the printer driver (the config's filters, today
  // the boldness correction for the refilled black), said plainly, with a switch per job.
  import { t, has } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";

  let { on = $bindable(true) } = $props();
  const filters = $derived(store.info?.choices?.filters ?? []);
  const label = (f) => (has(`print.filter.${f}`) ? t(`print.filter.${f}`) : f);
</script>

{#if filters.length}
  <div class="corr">
    <label class="check" data-testid="print-filters"><input type="checkbox" bind:checked={on} /> {filters.map(label).join(", ")}</label>
    <p class="hint">{on ? filters.map((f) => (has(`print.filter.${f}.hint`) ? t(`print.filter.${f}.hint`) : "")).join(" ") : t("print.filter.off")}</p>
  </div>
{/if}

<style>
  .corr { display: flex; flex-direction: column; gap: 4px; }
  .hint { margin: 0; font-size: 12px; color: var(--ins-ink-2); }
</style>

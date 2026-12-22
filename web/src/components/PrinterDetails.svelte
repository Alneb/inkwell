<script>
  // What the printer says about itself (LEDM): its lifetime counters, each cartridge, who it
  // is, and its own event log. `compact`: counters only.
  import { onMount } from "svelte";
  import { t, lang } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  import { inkName } from "../lib/words.js";

  let { compact = false } = $props();
  let d = $state(null);
  let error = $state("");
  onMount(async () => {
    try {
      d = await api.printerDetails();
    } catch (e) {
      error = e.message;
    }
  });

  const n = (v) => (v == null ? "—" : v.toLocaleString(lang.code === "es" ? "es-ES" : "en-GB"));
  const counters = $derived(
    d?.counters
      ? [
          { k: "pages", v: d.counters.pages },
          { k: "copies", v: d.counters.copies },
          { k: "scans", v: d.counters.scans },
          { k: "ink", v: d.counters.ink_ml, unit: "ml" },
          ...(compact ? [] : [{ k: "jams", v: d.counters.jams }, { k: "mispicks", v: d.counters.mispicks }, { k: "cancels", v: d.counters.cancel_presses }, { k: "copies.color", v: d.counters.copies_color }]),
        ]
      : [],
  );
  const stateWord = (s) => (s ? t("dev.cart." + s) : "—");
</script>

{#if error}
  <p class="muted small">{t("dev.unreachable")}</p>
{:else if !d}
  <p class="muted small">{t("dev.reading")}</p>
{:else}
  <div class="stats" class:compact>
    {#each counters as c (c.k)}
      <div class="stat">
        <span class="v">{n(c.v)}{#if c.unit && c.v != null}<small>{c.unit}</small>{/if}</span>
        <span class="k">{t("dev.c." + c.k)}</span>
      </div>
    {/each}
  </div>

  {#if !compact}
    {#if d.cartridges.length}
      <h3 class="ins-label">{t("dev.cartridges")}</h3>
      <table class="tbl">
        <thead><tr><th></th><th>{t("dev.cart.state")}</th><th class="r">{t("dev.cart.level")}</th><th class="r">{t("dev.cart.installed")}</th><th class="r">{t("dev.cart.refilled")}</th></tr></thead>
        <tbody>
          {#each d.cartridges as c (c.label)}
            <tr>
              <td>{inkName(c.label)}{#if c.brand}<span class="muted">{" · "}{c.brand}</span>{/if}</td>
              <td class:bad={c.state === "missing"}>{stateWord(c.state)}</td>
              <td class="r mono">{c.level == null ? "—" : c.level + " %"}</td>
              <td class="r mono">{n(c.installed_ever)}</td>
              <td class="r mono">{n(c.refilled)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if d.low_at != null}<p class="hint">{t("dev.low", { n: d.low_at })}</p>{/if}
    {/if}

    {#if d.identity}
      <h3 class="ins-label">{t("dev.identity")}</h3>
      <dl>
        <dt>{t("printer.model")}</dt><dd>{d.identity.model ?? "—"}</dd>
        <dt>{t("dev.product")}</dt><dd class="mono">{d.identity.product_number ?? "—"}</dd>
        <dt>{t("dev.serial")}</dt><dd class="mono">{d.identity.serial ?? "—"}</dd>
        <dt>{t("dev.firmware")}</dt><dd class="mono">{d.identity.firmware ?? "—"}{#if d.identity.firmware_date} · {d.identity.firmware_date}{/if}</dd>
        {#if d.identity.power_save}<dt>{t("dev.sleep")}</dt><dd>{d.identity.power_save.replace("minutes", " min")}</dd>{/if}
      </dl>
    {/if}

    {#if d.events.length}
      <h3 class="ins-label">{t("dev.events")}</h3>
      <p class="hint">{t("dev.events.hint")}</p>
      <ul class="events mono">
        {#each d.events as e (e.seq)}<li><span>#{e.seq}</span><span>{t("dev.event.code", { c: e.code })}</span><span>×{e.times}</span></li>{/each}
      </ul>
    {/if}
  {/if}
{/if}

<style>
  .small { font-size: 13px; margin: 0; }
  .stats { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); border-top: 1px solid var(--ins-rule-soft); border-left: 1px solid var(--ins-rule-soft); }
  .stats.compact { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  @media (max-width: 600px) { .stats { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
  .stat { display: flex; flex-direction: column; gap: 4px; padding: 12px 14px; border-right: 1px solid var(--ins-rule-soft); border-bottom: 1px solid var(--ins-rule-soft); background: var(--ins-panel); }
  .v { font: 600 22px/1.1 var(--ins-sans); letter-spacing: -0.01em; }
  .v small { margin-left: 4px; font: var(--ins-num); color: var(--ins-ink-2); }
  .k { font: var(--ins-num); color: var(--ins-ink-2); }
  h3 { margin: 18px 0 8px; display: block; }
  .tbl { width: 100%; border-collapse: collapse; font-size: 14px; }
  .tbl th { font: var(--ins-num); color: var(--ins-ink-2); text-align: left; padding: 6px 8px 6px 0; border-bottom: 1px solid var(--ins-rule-soft); }
  .tbl td { padding: 8px 8px 8px 0; border-bottom: 1px solid var(--ins-rule-faint); }
  .tbl .r { text-align: right; }
  .bad { color: var(--ins-fail); }
  .hint { margin: 6px 0 0; }
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 6px 16px; margin: 0; font-size: 14px; }
  dt { color: var(--ins-ink-2); }
  dd { margin: 0; }
  .events { list-style: none; padding: 0; margin: 0; font-size: 12px; }
  .events li { display: grid; grid-template-columns: 60px 1fr 40px; padding: 5px 0; border-bottom: 1px solid var(--ins-rule-faint); }
  .events li span:last-child { text-align: right; }
</style>

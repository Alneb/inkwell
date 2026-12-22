<script>
  // The printer log: faults and their end, pauses, ink levels, server starts. Newest first.
  import { onMount } from "svelte";
  import { t, lang } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  import { said, inkName } from "../lib/words.js";
  import { store } from "../lib/store.svelte.js";

  const PAGE = 15;
  let events = $state([]);
  let more = $state(false);
  let error = $state("");

  async function load(before) {
    try {
      const got = await api.printerLog(PAGE, before);
      events = before ? [...events, ...got] : got;
      more = got.length === PAGE;
    } catch (e) {
      error = e.message;
    }
  }
  onMount(() => load());
  // A new state on the live feed: a new line in the log.
  let seen = "";
  $effect(() => {
    const key = store.live ? `${store.live.state}|${store.live.reasons?.join(",")}` : "";
    if (seen && key !== seen) setTimeout(() => load(), 1500);
    seen = key;
  });

  const at = (ts) => new Date(ts * 1000).toLocaleString(lang.code === "es" ? "es-ES" : "en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  const fault = (e) => e.reasons.some((r) => r.endsWith("-error")) || e.reasons.includes("offline-report");
  function what(e) {
    if (e.kind === "start") return t("log.start", { v: e.detail?.version ?? "" });
    if (e.kind === "pause") return t("log.paused", { who: e.detail?.by ?? "?" });
    if (e.kind === "resume") return t("log.resumed", { who: e.detail?.by ?? "?" });
    if (e.kind === "ink") return t("log.ink") + " " + Object.entries(e.detail).map(([n, l]) => `${inkName(n)} ${l < 0 ? "—" : l + " %"}`).join(" · ");
    if (e.reasons.includes("paused")) return t("state.paused");
    if (e.reasons.includes("offline-report")) return t("state.offline");
    if (fault(e)) return t("log.fault");
    return t("log.ok");
  }
  function detail(e) {
    if (e.kind === "ink" || e.kind === "pause" || e.kind === "resume") return "";
    return said(e.message);
  }
</script>

{#if error}<p class="error-box">{error}</p>{/if}
{#if events.length}
  <ol class="log" data-testid="printer-log">
    {#each events as e (e.id)}
      <li class:fault={fault(e)} class:ink={e.kind === "ink"}>
        <span class="mono when">{at(e.at)}</span>
        <span class="what">{what(e)}{#if detail(e)}<span class="muted">{` · ${detail(e)}`}</span>{/if}</span>
      </li>
    {/each}
  </ol>
  {#if more}<button class="ins-btn ins-btn--text" onclick={() => load(events.at(-1).id)}>{t("log.more")}</button>{/if}
{:else if !error}
  <p class="muted small">{t("log.empty")}</p>
{/if}

<style>
  .log { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; }
  li { display: grid; grid-template-columns: 120px 1fr; gap: 12px; padding: 7px 0; border-bottom: 1px solid var(--ins-rule-faint); font-size: 14px; align-items: baseline; }
  li.fault .what { color: var(--ins-fail); }
  li.ink .what { color: var(--ins-ink-2); }
  .when { font-size: 12px; color: var(--ins-ink-2); }
  .small { font-size: 13px; margin: 0; }
  @media (max-width: 480px) { li { grid-template-columns: 1fr; gap: 2px; } }
</style>

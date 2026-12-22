<script>
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import StateWord from "../components/StateWord.svelte";
  import Inks from "../components/Inks.svelte";
  import JobRow from "../components/JobRow.svelte";
  import PrinterDetails from "../components/PrinterDetails.svelte";
  import PrinterLog from "../components/PrinterLog.svelte";

  const active = $derived(store.jobs.filter((j) => j.state === "pending" || j.state === "processing"));
  const earlier = $derived(store.jobs.filter((j) => !(j.state === "pending" || j.state === "processing")).slice(0, 5));
  const actions = [
    { href: "/print", key: "nav.print", icon: "M6 9V3h12v6M6 18H4v-7h16v7h-2M7 14h10v7H7z" },
    { href: "/scan", key: "nav.scan", icon: "M3 15h18v5H3zM5 15 8 4h8l3 11M7 18h4" },
    { href: "/copy", key: "nav.copy", icon: "M8 8h11v13H8zM5 16V3h11" },
  ];
</script>

<div class="wrap">
<div class="home">
  <section class="section status">
    <span class="ins-label">{t("status")}</span>
    <StateWord live={store.live} hero />
  </section>
  <section class="section inks phone-ink">
    <Inks supplies={store.live?.supplies ?? []} />
  </section>
  <div class="actions">
    {#each actions as a (a.href)}
      <a href={a.href} data-nav>
        <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><path d={a.icon} /></svg>
        <span>{t(a.key)}</span>
      </a>
    {/each}
  </div>
  {#if active.length}
    <section class="list">
      <span class="ins-label">{t("now")}</span>
      {#each active as job (job.id)}<JobRow {job} />{/each}
    </section>
  {/if}
  <section class="list">
    <span class="ins-label">{t("earlier")}</span>
    {#each earlier as job (job.id)}<JobRow {job} />{:else}<p class="muted">{t("jobs.empty")}</p>{/each}
  </section>
</div>
<aside class="aside">
  <section class="side-block">
    <span class="ins-label">{t("dev.title")}</span>
    <PrinterDetails compact />
    <a class="more" href="/printer" data-nav>{t("nav.printer")} →</a>
  </section>
  <section class="side-block">
    <span class="ins-label">{t("log.title")}</span>
    <PrinterLog />
  </section>
</aside>
</div>

<style>
  .wrap { display: flex; flex-wrap: wrap; align-items: stretch; min-height: 100%; }
  .home { flex: 1 1 560px; max-width: 720px; min-width: 0; }
  .aside { flex: 1 1 340px; min-width: 0; max-width: 100%; }
  .side-block { padding: 20px var(--pad); border-bottom: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 12px; }
  .more { font-size: 14px; align-self: flex-start; }
  @media (max-width: 899px) { .aside { display: none; } }
  .actions { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); border-bottom: 1px solid var(--ins-rule); background: var(--ins-panel); }
  .actions a { display: flex; flex-direction: column; gap: 22px; padding: 16px 14px 14px; min-height: 96px; font-size: 15px; font-weight: 500; }
  .actions a + a { border-left: 1px solid var(--ins-rule-mid); }
  .list { padding: 18px var(--pad) 6px; }
  .list .ins-label { display: block; }
  @media (min-width: 900px) { .phone-ink { display: none; } .home { border-right: 1px solid var(--ins-rule-soft); min-height: 100%; } }
</style>

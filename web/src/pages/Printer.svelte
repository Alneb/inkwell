<script>
  import { t, lang, setLang } from "../lib/i18n.svelte.js";
  import { store, refreshInfo } from "../lib/store.svelte.js";
  import { myName, setMyName } from "../lib/api.js";
  import StateWord from "../components/StateWord.svelte";
  import Inks from "../components/Inks.svelte";
  import PrinterLog from "../components/PrinterLog.svelte";
  import PrinterDetails from "../components/PrinterDetails.svelte";

  let name = $state(myName());
  let saved = $state(false);
  async function save(e) {
    e.preventDefault();
    setMyName(name);
    await refreshInfo();
    saved = true;
    setTimeout(() => (saved = false), 1500);
  }
</script>

<div class="cols">
<div class="page">
  <h1 class="ins-title">{t("printer.title")}</h1>
  <section class="block">
    <span class="ins-label">{t("status")}</span>
    <StateWord live={store.live} hero />
    {#if store.live?.reasons?.length}
      <div class="mono muted small">{store.live.reasons.join(" · ")}</div>
    {/if}
  </section>
  <section class="block">
    <span class="ins-label">{t("ink")}</span>
    <Inks supplies={store.live?.supplies ?? []} />
  </section>
  <section class="block">
    <span class="ins-label">{t("log.title")}</span>
    <PrinterLog />
  </section>
  <section class="block">
    <dl>
      <dt class="ins-label">{t("printer.model")}</dt><dd>{store.info.model}</dd>
      {#if store.info.location}<dt class="ins-label">{t("printer.where")}</dt><dd>{store.info.location}</dd>{/if}
    </dl>
    <p class="small">{t("printer.ipp", { name: store.info.name })}</p>
  </section>
  {#if store.info.me.admin}
    <section class="block"><a href="/admin" data-nav>{t("printer.admin")} →</a></section>
  {/if}
  {#if !store.info.me.user}
    <form class="block" onsubmit={save}>
      <label class="ins-label" for="name">{t("me.name")}</label>
      <div class="name-row">
        <input id="name" class="field" bind:value={name} maxlength="40" autocomplete="nickname" />
        <button class="ins-btn ins-btn--secondary">{saved ? "✓" : t("me.save")}</button>
      </div>
      <p class="hint">{t("me.name.hint")}</p>
    </form>
  {/if}
  <section class="block">
    <span class="ins-label">{t("lang")}</span>
    <div class="ins-seg lang">
      <button aria-pressed={lang.code === "es"} onclick={() => setLang("es")}>Español</button>
      <button aria-pressed={lang.code === "en"} onclick={() => setLang("en")}>English</button>
    </div>
  </section>
</div>
<section class="details">
  <span class="ins-label">{t("dev.title")}</span>
  <PrinterDetails />
</section>
</div>

<style>
  .cols { display: flex; flex-wrap: wrap; min-height: 100%; }
  .page { padding: 24px var(--pad); flex: 1 1 420px; max-width: 640px; min-width: 0; }
  .details { flex: 1 1 420px; min-width: 0; max-width: 820px; padding: 24px var(--pad); display: flex; flex-direction: column; gap: 12px; border-left: 1px solid var(--ins-rule-soft); }
  h1 { margin: 0 0 8px; }
  .block { padding: 18px 0; border-bottom: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 8px; }
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 8px 16px; margin: 0; align-items: baseline; }
  dd { margin: 0; }
  .small { font-size: 13px; line-height: 1.45; margin: 4px 0 0; }
  .name-row { display: flex; gap: 8px; }
  .name-row input { flex: 1; font-family: var(--ins-sans); font-size: 15px; }
  .lang { max-width: 320px; }
</style>

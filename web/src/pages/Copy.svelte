<script>
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import { api } from "../lib/api.js";
  import ScanBox from "../components/ScanBox.svelte";
  import Stepper from "../components/Stepper.svelte";
  import Corrections from "../components/Corrections.svelte";
  import JobRow from "../components/JobRow.svelte";

  let mode = $state("page"); // page | id
  let copies = $state(1);
  let color = $state("color");
  let printColor = $state(null);
  let corrections = $state(true);
  let dpi = $state(300);
  let doc = $state(null);
  let pages = $state([]);
  let error = $state("");
  let sentId = $state(null);
  const sent = $derived(sentId && store.jobs.find((j) => j.id === sentId));
  const c = $derived(store.info.choices);
  $effect(() => {
    if (printColor === null) {
      printColor = c["color-mode-default"];
      // A black copy is scanned in grey (smaller, and the same on paper).
      color = printColor === "color" ? "color" : "gray";
    }
  });

  function reset() {
    if (doc) api.docDelete(doc).catch(() => {});
    doc = null;
    pages = [];
    error = "";
  }
  function setMode(m) {
    reset();
    mode = m;
    sentId = null;
  }
  async function scanned(end) {
    doc = end.doc;
    pages = (await api.doc(doc)).pages;
    error = "";
    if (mode === "page") return go();
    // An ID copy needs the card cut out; a whole-glass page means none was found.
    const glass = store.info.scanner["glass-mm"];
    const last = pages.at(-1);
    if (last && last.mm[0] > glass[0] * 0.9 && last.mm[1] > glass[1] * 0.9) {
      pages = (await api.pageDelete(doc, pages.length - 1)).pages;
      error = t("copy.id.nocard");
    }
  }
  async function go() {
    error = "";
    try {
      const choices = { copies, "color-mode": printColor, filters: corrections ? null : "off" };
      const r = mode === "id" ? await api.idCopy(doc, choices) : await api.docPrint(doc, { ...choices, title: "copy" });
      sentId = r.id;
      reset();
    } catch (e) {
      error = e.message;
    }
  }
  const step = $derived(mode === "id" ? Math.min(pages.length, 2) : 0);
</script>

<div class="page">
  <h1 class="ins-title">{t("nav.copy")}</h1>
  <div class="ins-seg modes">
    <button aria-pressed={mode === "page"} onclick={() => setMode("page")}>{t("copy.page")}</button>
    <button aria-pressed={mode === "id"} onclick={() => setMode("id")}>{t("copy.id")}</button>
  </div>

  <div class="rows">
    <div class="row">
      <label for="copies">{t("print.copies")}</label>
      <Stepper id="copies" bind:value={copies} label={t("print.copies")} />
    </div>
    <div class="row">
      <span>{t("print.color")}</span>
      <div class="ins-seg small">
        {#each c["color-mode"] as v (v)}
          <button type="button" aria-pressed={printColor === v} onclick={() => { printColor = v; color = v === "color" ? "color" : "gray"; }}>{t("print.color." + v)}</button>
        {/each}
      </div>
    </div>
    <Corrections bind:on={corrections} />
  </div>

  {#if mode === "id"}
    <ol class="steps mono">
      <li class:on={step === 0} class:done={step > 0}>{t("copy.id.front")}</li>
      <li class:on={step === 1} class:done={step > 1}>{t("copy.id.back")}</li>
      <li class:on={step === 2}>{t("copy.id.print")}</li>
    </ol>
    {#if pages.length}
      <div class="cards">
        {#each pages as p, i (p.file)}
          <figure>
            <img src={`/api/docs/${doc}/pages/${i}?w=300&v=${p.file}`} alt={i === 0 ? t("copy.id.front") : t("copy.id.back")} />
            <figcaption class="mono">{p.mm[0]}×{p.mm[1]} mm</figcaption>
          </figure>
        {/each}
      </div>
    {/if}
    {#if step < 2}
      <p class="note-box">{step === 0 ? t("copy.id.put.front") : t("copy.id.put.back")}</p>
      <ScanBox {doc} kind="document" bind:color bind:dpi showKind={false} showColor={false} ondone={scanned} label={step === 0 ? t("copy.id.scan.front") : t("copy.id.scan.back")} />
    {:else}
      <p class="hint">{t("copy.id.ready")}</p>
      <button class="ins-btn ins-btn--primary btn-block" onclick={go}>{t("copy.id.go")}</button>
      <button class="ins-btn ins-btn--text" onclick={reset}>{t("copy.again")}</button>
    {/if}
  {:else}
    <p class="note-box">{t("copy.page.put")}</p>
    <ScanBox kind="document" bind:color bind:dpi showKind={false} showColor={false} ondone={scanned} label={t("copy.go")} />
  {/if}

  {#if error}<p class="error-box">{error}</p>{/if}
  {#if sent}
    <p class="ok">{t("print.queued")}</p>
    <JobRow job={sent} />
  {/if}
</div>

<style>
  .page { padding: 24px var(--pad); max-width: 640px; display: flex; flex-direction: column; gap: 16px; }
  h1 { margin: 0; }
  .rows { border-top: 1px solid var(--ins-rule-faint); }
  .rows .row { padding-left: 0; padding-right: 0; }
  .small { min-width: 200px; }
  .steps { display: flex; gap: 8px; padding: 0; margin: 0; list-style: none; font-size: 12px; counter-reset: s; }
  .steps li { flex: 1; padding: 8px; border-top: 3px solid var(--ins-rule-soft); color: var(--ins-ink-2); counter-increment: s; }
  .steps li::before { content: counter(s) ". "; }
  .steps li.on { border-color: var(--ins-ink); color: var(--ins-ink); }
  .steps li.done { border-color: var(--ins-ok); }
  .cards { display: flex; gap: 14px; flex-wrap: wrap; }
  .cards figure { margin: 0; display: flex; flex-direction: column; gap: 6px; align-items: center; }
  .cards img { max-width: 220px; box-shadow: var(--ins-sheet-shadow); background: #fff; }
  .cards figcaption { font-size: 11px; color: var(--ins-ink-2); }
  .note-box, .hint, .ok, .error-box { margin: 0; }
</style>

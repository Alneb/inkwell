<script>
  // Scanning into documents: this browser's documents as tabs, the open one in the editor (a
  // big page, its edits, the strip of pages), and on the side the scanner and what to do with
  // the document (save, send, print). Pages are dragged onto a tab to move them there.
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import { api } from "../lib/api.js";
  import ScanBox from "../components/ScanBox.svelte";
  import ScanEditor from "../components/ScanEditor.svelte";
  import SendBox from "../components/SendBox.svelte";
  import Corrections from "../components/Corrections.svelte";
  import LiveScan from "../components/LiveScan.svelte";

  // The document open survives a reload on this device.
  let doc = $state(localStorage.getItem("iw_scan_doc"));
  let pages = $state([]);
  let name = $state("");
  let docs = $state([]);
  let sel = $state(0);
  let kind = $state("document");
  let color = $state("color");
  let dpi = $state(null);
  let ocr = $state(true);
  let error = $state("");
  let printed = $state(false);
  let saveBlock = $state(null);
  let dropOn = $state(null);
  let corrections = $state(true);
  let running = $state(null); // a scan running: shown large where the document is
  let box; // the scan box (to cancel)
  let fitA4 = $state(false);
  let importing = $state(0);
  let dropFiles = $state(false);
  let fileInput;
  const hasPdf = $derived(pages.some((p) => p.pdf));
  // Text is read from the pages that go as pictures: scans, and PDF pages with boxes.
  const toRead = $derived(pages.some((p) => !p.pdf || p.edit?.marks?.length));

  $effect(() => {
    if (doc) localStorage.setItem("iw_scan_doc", doc);
    else localStorage.removeItem("iw_scan_doc");
  });

  async function refresh() {
    try {
      docs = (await api.docs()).docs;
    } catch {
      docs = [];
    }
  }
  async function open(d) {
    printed = false;
    error = "";
    if (!d) {
      doc = null;
      pages = [];
      name = "";
      return;
    }
    try {
      const m = await api.doc(d);
      doc = d;
      pages = m.pages;
      name = m.name ?? "";
      sel = 0;
    } catch {
      doc = null;
      pages = [];
      name = "";
    }
  }
  open(doc).then(refresh);

  async function done(end) {
    const first = doc !== end.doc;
    doc = end.doc;
    const m = await api.doc(doc);
    pages = m.pages;
    if (first) name = m.name ?? "";
    sel = pages.length - 1;
    refresh();
  }
  async function rename() {
    if (!doc) return;
    try {
      await api.docRename(doc, name);
      refresh();
    } catch (e) {
      error = e.message;
    }
  }
  async function discard() {
    if (!doc || !confirm(t("doc.delete.confirm"))) return;
    await api.docDelete(doc).catch(() => {});
    await refresh();
    open(docs[0]?.doc ?? null);
  }
  async function print() {
    error = "";
    try {
      await api.docPrint(doc, { title: (name || "scan") + ".pdf", filters: corrections ? null : "off" });
      printed = true;
    } catch (e) {
      error = e.message;
    }
  }
  // Pages moved away (to another tab or a new document); a new document (a split) is opened.
  async function moved(r) {
    const fresh = !docs.some((d) => d.doc === r.to.doc);
    await refresh();
    if (!r.from || fresh) return open(r.to.doc);
    pages = r.from.pages;
  }
  async function merge(into) {
    if (!into || !doc) return;
    try {
      const r = await api.docMove(doc, pages.map((_, k) => k), into);
      await refresh();
      open(r.to.doc);
    } catch (e) {
      error = e.message;
    }
  }
  // A page dropped on a tab.
  async function dropPage(e, target) {
    e.preventDefault();
    dropOn = null;
    const raw = e.dataTransfer.getData("application/x-inkwell-page");
    if (!raw) return;
    const { doc: from, n } = JSON.parse(raw);
    if (from === target) return;
    try {
      const r = await api.docMove(from, [n], target);
      await refresh();
      if (r.from) pages = r.from.pages;
      else open(r.to.doc);
    } catch (e) {
      error = e.message;
    }
  }
  const tabOver = (e, target) => {
    if (target !== doc && e.dataTransfer.types.includes("application/x-inkwell-page")) {
      e.preventDefault();
      dropOn = target;
    }
  };

  function when(ts) {
    const d = new Date(ts * 1000);
    return d.toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" });
  }
  const label = (d) => d.name || t("doc.untitled", { when: when(d.created) });
  const others = $derived(docs.filter((d) => d.doc !== doc).map((d) => ({ doc: d.doc, label: label(d) })));
  function stamp() {
    const d = new Date();
    const p = (x) => String(x).padStart(2, "0");
    return `scan-${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}`;
  }
  const stem = $derived(encodeURIComponent(name.trim() || stamp()));
  const searchable = $derived(store.info.scanner?.ocr && ocr && toRead);

  // PDFs and pictures: into the open document (after the page shown), or a new one.
  async function addFiles(files) {
    error = "";
    for (const f of files) {
      importing++;
      try {
        const at = doc && pages.length ? Math.min(sel, pages.length - 1) + 1 : null;
        const m = await api.docImport(doc, f, at);
        if (m.doc !== doc) {
          await refresh();
          await open(m.doc);
        } else {
          pages = m.pages;
          if (at != null) sel = at;
          refresh();
        }
      } catch (e) {
        error = `${f.name}: ${e.message}`;
      } finally {
        importing--;
      }
    }
  }
  const hasFiles = (e) => e.dataTransfer?.types?.includes("Files");
  function filesOver(e) {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dropFiles = true;
  }
  function filesDrop(e) {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dropFiles = false;
    addFiles([...e.dataTransfer.files]);
  }
</script>

<div class="scan">
  <!-- svelte-ignore a11y_no_static_element_interactions (files may be dropped anywhere here) -->
  <div class="main" class:dropping={dropFiles} ondragover={filesOver} ondragleave={(e) => e.currentTarget === e.target && (dropFiles = false)} ondrop={filesDrop}>
    <div class="head">
      <h1 class="ins-title">{t("nav.scan")}</h1>
      <div class="tabs" role="tablist" aria-label={t("doc.list")}>
        {#each docs as d (d.doc)}
          <button
            role="tab"
            class="tab"
            class:drop={dropOn === d.doc}
            aria-selected={d.doc === doc}
            onclick={() => d.doc !== doc && open(d.doc)}
            ondragover={(e) => tabOver(e, d.doc)}
            ondragleave={() => (dropOn = null)}
            ondrop={(e) => dropPage(e, d.doc)}
          >
            {#if d.first}<img src={`/api/docs/${d.doc}/pages/0?w=200&v=${d.first}`} alt="" />{/if}
            <span class="tab-text"><span class="tab-name">{label(d)}</span><span class="mono tab-n">{t("doc.pages", { n: d.pages })}</span></span>
          </button>
        {/each}
        <button role="tab" class="tab new" aria-selected={!doc} onclick={() => open(null)}>+ {t("doc.new")}</button>
      </div>
    </div>
    <input type="file" accept="application/pdf,image/jpeg,image/png,.pdf,.jpg,.jpeg,.png" multiple hidden bind:this={fileInput} onchange={(e) => { addFiles([...e.currentTarget.files]); e.currentTarget.value = ""; }} />
    {#if doc}
      <div class="docbar">
        <input class="docname" aria-label={t("scan.name")} bind:value={name} placeholder={stamp()} onchange={rename} />
        <button class="ins-btn ins-btn--text" onclick={() => fileInput.click()} title={t("doc.add.tip")} data-testid="add-file">{importing ? t("doc.adding") : t("doc.add")}</button>
        {#if others.length && pages.length}
          <label class="merge">
            <span>{t("doc.merge")}</span>
            <select class="field" data-testid="doc-merge" onchange={(e) => { const v = e.currentTarget.value; e.currentTarget.value = ""; merge(v); }}>
              <option value="">…</option>
              {#each others as o (o.doc)}<option value={o.doc}>{o.label}</option>{/each}
            </select>
          </label>
        {/if}
        <span class="grow"></span>
        <button class="ins-btn ins-btn--text tosave" onclick={() => saveBlock?.scrollIntoView({ behavior: "smooth", block: "start" })} title={t("doc.tosave")} data-testid="to-save">{t("doc.tosave.short")} ↓</button>
        <button class="ins-btn ins-btn--text danger" onclick={discard} title={t("doc.delete")} data-testid="doc-delete"><span class="long">{t("doc.delete")}</span><span class="short">{t("doc.delete.short")}</span></button>
      </div>
    {/if}
    {#if running}
      <LiveScan {running} oncancel={() => box?.cancel()} />
    {:else if doc && pages.length}
      <ScanEditor {doc} bind:pages bind:sel {others} onmoved={moved} />
    {:else}
      <div class="empty">
        <p class="muted">{t("scan.intro")}</p>
        <button class="ins-btn ins-btn--secondary" onclick={() => fileInput.click()}>{importing ? t("doc.adding") : t("doc.open.file")}</button>
        <p class="muted small">{t("doc.drop")}</p>
      </div>
    {/if}
    {#if dropFiles}<div class="dropnote mono">{t("doc.drop.here")}</div>{/if}
    {#if error && !pages.length}<p class="error-box">{error}</p>{/if}
  </div>
  <div class="side">
    <div class="block">
      <span class="ins-label">{pages.length ? t("scan.more") : t("scan.settings")}</span>
      <ScanBox bind:this={box} bind:running bigLive {doc} bind:kind bind:color bind:dpi ondone={done} label={pages.length ? t("scan.add") : t("scan.go")} />
    </div>
    {#if pages.length}
      <div class="block" bind:this={saveBlock}>
        <span class="ins-label">{t("scan.save")}</span>
        {#if store.info.scanner?.ocr && toRead}
          <label class="check"><input type="checkbox" bind:checked={ocr} /> {t("scan.ocr")}</label>
        {/if}
        <label class="check"><input type="checkbox" bind:checked={fitA4} data-testid="fit-a4" /> {t("scan.fit.a4")}</label>
        <a class="ins-btn ins-btn--primary" href={`/api/docs/${doc}/file?format=pdf&name=${stem}${searchable ? "&ocr=1" : ""}${fitA4 ? "&fit=a4" : ""}`} download>{t("scan.pdf", { n: pages.length })}</a>
        <a class="ins-btn ins-btn--text" href={`/api/docs/${doc}/file?format=jpg&page=${Math.min(sel, pages.length - 1)}&name=${stem}`} download>{pages.length > 1 ? t("scan.jpg.n", { n: Math.min(sel, pages.length - 1) + 1 }) : t("scan.jpg")}</a>
        {#if searchable}<p class="hint">{t("scan.ocr.hint")}{#if hasPdf} {t("scan.ocr.pdf")}{/if}</p>{/if}
      </div>
      {#if store.info.send && (store.info.send.paperless || store.info.send.folders.length)}
        <div class="block">
          <span class="ins-label">{t("send.title")}</span>
          <SendBox {doc} targets={store.info.send} name={name.trim() || stamp()} ocr={searchable} />
        </div>
      {/if}
      <div class="block">
        {#if error}<p class="error-box">{error}</p>{/if}
        {#if printed}<p class="ok">{t("print.queued")} <a href="/queue" data-nav class="ins-btn--text">{t("print.follow")}</a></p>{/if}
        <Corrections bind:on={corrections} />
        <button class="ins-btn ins-btn--secondary" onclick={print}>{t("scan.print")}</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .scan { display: flex; flex-wrap: wrap; min-height: 100%; }
  .main { position: relative; flex: 999 1 520px; min-width: 0; padding: 16px var(--pad) 14px; display: flex; flex-direction: column; gap: 12px; }
  .main.dropping { outline: 2px dashed var(--ins-accent); outline-offset: -6px; }
  .head { display: flex; align-items: flex-end; gap: 12px 28px; flex-wrap: wrap; border-bottom: 1px solid var(--ins-rule-soft); }
  .head h1 { padding-bottom: 10px; }
  h1 { margin: 0; }
  .tabs { display: flex; gap: 6px; overflow-x: auto; flex: 1 1 300px; min-width: 0; }
  .tab { all: unset; cursor: pointer; display: flex; align-items: center; gap: 8px; padding: 6px 12px 8px; border: 1px solid transparent; border-bottom: none; margin-bottom: -1px; max-width: 220px; flex: none; color: var(--ins-ink-2); }
  .tab:hover { color: var(--ins-ink); }
  .tab[aria-selected="true"] { background: var(--ins-panel); border-color: var(--ins-rule-soft); color: var(--ins-ink); box-shadow: inset 0 2px 0 var(--ins-ink); }
  .tab.drop { outline: 2px dashed var(--ins-accent); outline-offset: -2px; }
  .tab img { height: 34px; width: auto; background: #fff; box-shadow: var(--ins-sheet-shadow); }
  .tab-text { display: flex; flex-direction: column; min-width: 0; }
  .tab-name { font-size: 14px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tab-n { font-size: 11px; color: var(--ins-ink-2); }
  .tab.new { font-size: 14px; }
  .docbar { display: flex; align-items: center; flex-wrap: wrap; gap: 8px 18px; font-size: 14px; }
  .docname { all: unset; font-size: 16px; font-weight: 600; min-width: 12ch; max-width: 32ch; border-bottom: 1px dashed var(--ins-rule-mid); padding: 2px 0; }
  .docname:focus { border-bottom-style: solid; border-color: var(--ins-ink); }
  .merge { display: flex; align-items: center; gap: 8px; color: var(--ins-ink-2); }
  .merge .field { padding: 4px 8px; }
  .grow { flex: 1; }
  .danger { color: var(--ins-fail); }
  /* On a phone the save, send and print panel sits below the pages: a jump to it. */
  .tosave, .short { display: none; }
  @media (max-width: 899px) { .tosave { display: inline-flex; } .short { display: inline; } .long { display: none; } .docbar { gap: 4px 20px; } .docname { flex: 1 1 100%; max-width: 100%; } .docbar .grow { flex: 1; } }
  .empty { flex: 1; min-height: 320px; background: var(--ins-sunken); border: 1px dashed var(--ins-rule-mid); display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 14px; padding: 24px; text-align: center; }
  .empty p { max-width: 440px; margin: 0; }
  .small { font-size: 12px; }
  .dropnote { position: absolute; left: 50%; top: 50%; transform: translate(-50%, -50%); background: var(--ins-ink); color: var(--ins-panel); padding: 10px 16px; font-size: 13px; pointer-events: none; }
  .side { flex: 1 1 320px; max-width: 100%; background: var(--ins-panel); border-left: 1px solid var(--ins-rule-soft); }
  @media (max-width: 899px) { .side { border-left: 0; border-top: 1px solid var(--ins-rule-soft); } }
  @media (min-width: 900px) {
    /* The page fits the window: the document area takes what is left, the side scrolls. */
    .scan { height: 100%; flex-wrap: nowrap; overflow: hidden; }
    .main { min-height: 0; overflow-y: auto; }
    .side { max-width: 380px; overflow-y: auto; }
  }
  .block { padding: 18px var(--pad); border-bottom: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 10px; }
  .check { display: flex; gap: 8px; align-items: center; font-size: 14px; }
  .hint, .ok { margin: 0; }
</style>

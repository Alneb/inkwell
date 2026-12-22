<script>
  // For admins: pause printing, cancel everything, who printed what, the spool's storage, and
  // the settings in effect (read only: they live in the server's config file).
  import { onMount } from "svelte";
  import { t, lang } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  import { store } from "../lib/store.svelte.js";
  import StateWord from "../components/StateWord.svelte";

  let data = $state(null);
  let error = $state("");
  let busy = $state(false);
  let period = $state("month");
  let confirmCancel = $state(false);
  let note = $state("");

  const open = $derived(store.jobs.filter((j) => j.state === "pending" || j.state === "processing"));
  const s = $derived(data?.settings);
  const usage = $derived(data?.usage?.[period] ?? []);
  const totals = $derived(usage.reduce((a, u) => ({ jobs: a.jobs + u.jobs, pages: a.pages + u.pages }), { jobs: 0, pages: 0 }));

  async function load() {
    try {
      data = await api.admin();
      error = "";
    } catch (e) {
      error = e.message;
    }
  }
  onMount(load);

  async function act(what) {
    busy = true;
    note = "";
    try {
      if (what === "pause") await api.adminPause();
      else if (what === "resume") await api.adminResume();
      else {
        const r = await api.adminCancelAll();
        note = t("admin.canceled", { n: r.canceled });
        confirmCancel = false;
      }
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }

  const fmt = (ts) => (ts ? new Date(ts * 1000).toLocaleString(lang.code, { dateStyle: "medium", timeStyle: "short" }) : "—");
  function bytes(n) {
    if (n < 1024) return `${n} B`;
    const u = ["KB", "MB", "GB", "TB"];
    let i = -1;
    do {
      n /= 1024;
      i++;
    } while (n >= 1024 && i < u.length - 1);
    return `${n.toLocaleString(lang.code, { maximumFractionDigits: n < 10 ? 1 : 0 })} ${u[i]}`;
  }
  const part = (name) => t(`admin.part.${name}`) === `admin.part.${name}` ? name : t(`admin.part.${name}`);
  const yes = (b) => (b ? t("admin.yes") : t("admin.no"));
</script>

<div class="page">
  <h1 class="ins-title">{t("admin.title")}</h1>
  {#if error}<p class="error-box">{error}</p>{/if}

  <section class="block">
    <span class="ins-label">{t("admin.printing")}</span>
    <StateWord live={store.live} hero />
    {#if data?.paused}
      <p class="small">{t("admin.paused.since", { who: data.paused.by || "?", when: fmt(data.paused.since) })}</p>
      <div class="acts">
        <button class="ins-btn ins-btn--primary" disabled={busy} onclick={() => act("resume")}>{t("admin.resume")}</button>
      </div>
    {:else}
      <p class="small muted">{t("admin.pause.hint")}</p>
      <div class="acts">
        <button class="ins-btn ins-btn--secondary" disabled={busy} onclick={() => act("pause")}>{t("admin.pause")}</button>
      </div>
    {/if}
    <div class="acts">
      {#if confirmCancel}
        <span class="small">{t("admin.cancel.sure", { n: open.length })}</span>
        <button class="ins-btn ins-btn--primary danger" disabled={busy} onclick={() => act("cancel")}>{t("admin.cancel.yes")}</button>
        <button class="ins-btn ins-btn--text" disabled={busy} onclick={() => (confirmCancel = false)}>{t("admin.cancel.no")}</button>
      {:else}
        <button class="ins-btn ins-btn--text" disabled={busy || !open.length} onclick={() => (confirmCancel = true)}>{t("admin.cancel.all", { n: open.length })}</button>
      {/if}
    </div>
    {#if note}<p class="small" role="status">{note}</p>{/if}
  </section>

  {#if data}
    <section class="block">
      <div class="head">
        <span class="ins-label">{t("admin.usage")}</span>
        <div class="ins-seg period">
          <button aria-pressed={period === "month"} onclick={() => (period = "month")}>{t("admin.usage.month")}</button>
          <button aria-pressed={period === "ever"} onclick={() => (period = "ever")}>{t("admin.usage.ever")}</button>
        </div>
      </div>
      {#if usage.length}
        <table class="usage">
          <thead>
            <tr><th>{t("admin.usage.who")}</th><th class="n">{t("admin.usage.jobs")}</th><th class="n">{t("admin.usage.pages")}</th><th class="n">{t("admin.usage.failed")}</th><th class="last">{t("admin.usage.last")}</th></tr>
          </thead>
          <tbody>
            {#each usage as u (u.user)}
              <tr><td>{u.user}</td><td class="n mono">{u.jobs}</td><td class="n mono">{u.pages}</td><td class="n mono">{u.aborted || ""}</td><td class="last small">{fmt(u.last)}</td></tr>
            {/each}
          </tbody>
          <tfoot>
            <tr><td>{t("admin.usage.total")}</td><td class="n mono">{totals.jobs}</td><td class="n mono">{totals.pages}</td><td></td><td class="last"></td></tr>
          </tfoot>
        </table>
      {:else}
        <p class="small muted">{t("admin.usage.none")}</p>
      {/if}
    </section>

    <section class="block">
      <span class="ins-label">{t("admin.storage")}</span>
      <dl>
        {#each data.storage.parts as p (p.name)}
          <dt>{part(p.name)}</dt><dd class="mono">{bytes(p.bytes)} <span class="muted">· {t("admin.files", { n: p.files })}</span></dd>
        {/each}
        <dt><strong>{t("admin.usage.total")}</strong></dt><dd class="mono"><strong>{bytes(data.storage.total)}</strong></dd>
      </dl>
      <p class="small muted mono">{data.storage.path}</p>
    </section>

    <section class="block">
      <span class="ins-label">{t("admin.settings")}</span>
      <p class="small muted">{t("admin.settings.hint")}</p>
      <dl>
        <dt>{t("admin.s.printer")}</dt><dd>{s.printer.name ?? "—"}{#if s.printer.location}{` · ${s.printer.location}`}{/if}</dd>
        {#if s.printer.usb_serial}<dt>{t("admin.s.serial")}</dt><dd class="mono">{s.printer.usb_serial}</dd>{/if}
        <dt>{t("admin.s.defaults")}</dt><dd class="mono">{Object.entries(s.printer.defaults).map(([k, v]) => `${k}=${v}`).join(" ")}</dd>
        <dt>{t("admin.s.filters")}</dt><dd class="mono">{s.printer.filters.join(", ") || "—"}</dd>
        <dt>{t("admin.s.duplex")}</dt><dd>{yes(s.printer.manual_duplex)}</dd>
        <dt>IPP</dt><dd class="mono">{s.protocols.ipp ?? "—"}</dd>
        <dt>SANE</dt><dd class="mono">{s.protocols.sane ? `${s.protocols.sane.listen}${s.protocols.sane.data_ports ? ` (${s.protocols.sane.data_ports.join("–")})` : ""}` : "—"}</dd>
        <dt>{t("admin.s.ocr")}</dt><dd class="mono">{s.ocr ?? t("admin.no")}</dd>
        <dt>{t("admin.s.admins")}</dt><dd class="mono">{s.web.admins.join(", ") || "—"}</dd>
        <dt>{t("admin.s.guests")}</dt><dd class="mono">{s.web.guest_networks.join(", ")}</dd>
        {#if s.web.trusted_proxies.length}<dt>{t("admin.s.proxies")}</dt><dd class="mono">{s.web.trusted_proxies.join(", ")}</dd>{/if}
        <dt>Paperless</dt>
        <dd>
          {#if !s.send.paperless}{t("admin.no")}
          {:else if s.send.paperless.inbox}<span class="mono">{s.send.paperless.inbox}</span> ({t("admin.s.inbox")})
          {:else}<span class="mono">{s.send.paperless.url}</span>{#if s.send.paperless.tags.length} · {s.send.paperless.tags.join(", ")}{/if}{/if}
          {#if s.send.paperless && !s.send.paperless.guests} · {t("admin.s.noguests")}{/if}
        </dd>
        {#each s.send.folders as f (f.name)}
          <dt>{f.name}</dt><dd><span class="mono">{f.to}</span>{#if !f.guests} · {t("admin.s.noguests")}{/if}</dd>
        {/each}
      </dl>
    </section>

    <section class="block">
      <span class="ins-label">{t("admin.server")}</span>
      <dl>
        <dt>{t("admin.version")}</dt><dd class="mono">inkwell {data.server.version}</dd>
        <dt>{t("admin.since")}</dt><dd>{fmt(data.server.started)}</dd>
      </dl>
    </section>
  {/if}
</div>

<style>
  .page { padding: 24px var(--pad); max-width: 760px; }
  h1 { margin: 0 0 8px; }
  .block { padding: 18px 0; border-bottom: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 10px; }
  .head { display: flex; justify-content: space-between; align-items: center; gap: 12px; flex-wrap: wrap; }
  .period { width: 260px; max-width: 100%; }
  .acts { display: flex; gap: 12px; align-items: center; flex-wrap: wrap; }
  .danger { background: var(--ins-fail); }
  .small { font-size: 13px; line-height: 1.45; margin: 0; }
  dl { display: grid; grid-template-columns: max-content 1fr; gap: 8px 18px; margin: 0; align-items: baseline; font-size: 14px; }
  dt { color: var(--ins-ink-2); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .mono { font-size: 13px; }
  table { border-collapse: collapse; width: 100%; font-size: 14px; }
  th { text-align: left; font-weight: 500; font-size: 12px; color: var(--ins-ink-2); padding: 6px 8px 6px 0; border-bottom: 1px solid var(--ins-rule-mid); }
  td { padding: 8px 8px 8px 0; border-bottom: 1px solid var(--ins-rule-faint); }
  tfoot td { font-weight: 600; border-bottom: none; }
  .n { text-align: right; }
  @media (max-width: 520px) { .last { display: none; } }
</style>

<script>
  import { t, when, lang } from "../lib/i18n.svelte.js";
  import { said } from "../lib/words.js";
  import { api } from "../lib/api.js";
  import { store } from "../lib/store.svelte.js";
  let { job, detailed = false } = $props();
  let busy = $state(false);
  let error = $state("");

  const label = $derived(job.held ? t("job.held") : t("job." + job.state));
  const tone = $derived(job.held ? "busy" : { completed: "ok", aborted: "fail", processing: "busy" }[job.state] ?? "muted");
  const active = $derived(job.state === "pending" || job.state === "processing");
  const heldText = $derived.by(() => {
    const d = store.info?.duplex;
    if (!job.held) return "";
    if (d && job.held === d.instructions) return d.translations?.[lang.code] ?? d.instructions;
    return job.held;
  });

  async function act(what) {
    busy = true;
    error = "";
    try {
      await (what === "cancel" ? api.cancel(job.id) : api.release(job.id));
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }
</script>

<div class="job" class:active>
  <div class="top">
    <div class="title">{job.title}</div>
    <div class="state mono {tone}">{label.toUpperCase()}</div>
  </div>
  <div class="meta">
    <span class="mono">{when(job.created)}</span>
    <span>{t("jobs.by", { user: job.user })}</span>
    {#if job.pages}<span>{job.pages === 1 ? t("jobs.page") : t("jobs.pages", { n: job.pages })}</span>{/if}
    {#if job.copies > 1}<span>× {job.copies}</span>{/if}
    {#if job.choices?.["imposition-template"] === "booklet"}<span>{t("print.sides.booklet")}</span>
    {:else if job.choices?.sides && job.choices.sides !== "one-sided"}<span>{t("print.sides")}: 2</span>{/if}
    {#if job.choices?.["inkwell-filters"] === "off"}<span>{t("job.filters.off")}</span>{/if}
    {#if job.choices?.["number-up"] > 1}<span>{t("job.persheet", { n: job.choices["number-up"] })}</span>{/if}
  </div>
  {#if active && job.progress && !job.held}
    <div class="progress">
      <div class="ins-progress"><i class="indeterminate"></i></div>
      <div class="muted small">{said(job.progress)}</div>
    </div>
  {/if}
  {#if job.held}
    <div class="note-box held">
      <div class="ins-label">{t("duplex.title")}</div>
      <p>{heldText}</p>
      {#if job.may_change}
        <button class="ins-btn ins-btn--primary" disabled={busy} onclick={() => act("release")}>{t("duplex.done")}</button>
      {/if}
    </div>
  {/if}
  {#if (detailed || job.state === "aborted") && job.message}
    <div class="small {job.state === 'aborted' ? 'fail' : 'muted'}">{said(job.message)}</div>
  {/if}
  {#if error}<div class="small fail">{error}</div>{/if}
  {#if job.may_change}
    <div class="actions">
      <button class="ins-btn ins-btn--text" disabled={busy} onclick={() => act("cancel")}>{t("cancel")}</button>
    </div>
  {/if}
</div>

<style>
  .job { padding: 12px 0; border-bottom: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 6px; }
  .top { display: flex; justify-content: space-between; align-items: baseline; gap: 12px; }
  .title { font-size: 15px; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .state { font-size: 12px; white-space: nowrap; }
  .meta { display: flex; flex-wrap: wrap; gap: 4px 12px; font-size: 13px; color: var(--ins-ink-2); }
  .small { font-size: 13px; line-height: 1.4; }
  .progress { display: flex; flex-direction: column; gap: 6px; margin-top: 4px; }
  .ins-progress { overflow: hidden; position: relative; }
  .indeterminate { width: 35%; position: absolute; animation: slide 1.6s ease-in-out infinite; }
  @keyframes slide { from { left: -35%; } to { left: 100%; } }
  @media (prefers-reduced-motion: reduce) { .indeterminate { animation: none; left: 0; width: 100%; opacity: .5; } }
  .held { margin-top: 6px; }
  .held p { margin: 8px 0 14px; }
  .actions { display: flex; justify-content: flex-end; }
</style>

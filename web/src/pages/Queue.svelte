<script>
  import { t } from "../lib/i18n.svelte.js";
  import { store } from "../lib/store.svelte.js";
  import JobRow from "../components/JobRow.svelte";
  const active = $derived(store.jobs.filter((j) => j.state === "pending" || j.state === "processing"));
  const done = $derived(store.jobs.filter((j) => !(j.state === "pending" || j.state === "processing")));
</script>

<div class="page">
  <h1 class="ins-title">{t("nav.queue")}</h1>
  {#if active.length}
    <span class="ins-label">{t("now")}</span>
    {#each active as job (job.id)}<JobRow {job} detailed />{/each}
  {/if}
  <span class="ins-label later">{t("earlier")}</span>
  {#each done as job (job.id)}<JobRow {job} detailed />{:else}<p class="muted">{t("jobs.empty")}</p>{/each}
</div>

<style>
  .page { padding: 24px var(--pad); max-width: 760px; }
  h1 { margin: 0 0 20px; }
  .ins-label { display: block; }
  .later { margin-top: 24px; }
</style>

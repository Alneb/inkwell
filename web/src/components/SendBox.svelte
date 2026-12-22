<script>
  // Sends the scanned document on: to Paperless (with tags) or to a folder (crates/inkwell/src/send.rs).
  import { t } from "../lib/i18n.svelte.js";
  import { api } from "../lib/api.js";
  let { doc, targets, name = "", ocr = false } = $props();

  const places = $derived([...(targets.paperless ? ["paperless"] : []), ...targets.folders]);
  let to = $state(null);
  $effect(() => {
    if (!places.includes(to)) to = places[0] ?? null;
  });

  let tagsFailed = $state(false);
  let tags = $state(null); // [{id, name, color}] once loaded
  let chosen = $state([]);
  let filter = $state("");
  let busy = $state(false);
  let result = $state(null); // { ok, text, url }

  $effect(() => {
    if (to === "paperless" && targets["paperless-tags"] && tags === null) {
      tags = [];
      api.paperlessTags().then((t) => (tags = t), (e) => { tagsFailed = true; result = { ok: false, text: e.message }; });
    }
  });
  const shown = $derived(
    (tags ?? []).filter((g) => chosen.includes(g.id) || !filter.trim() || g.name.toLowerCase().includes(filter.trim().toLowerCase())),
  );
  function toggle(id) {
    chosen = chosen.includes(id) ? chosen.filter((x) => x !== id) : [...chosen, id];
  }

  async function send() {
    busy = true;
    result = null;
    try {
      const r = await api.send(doc, { to, name: name.trim() || undefined, tags: to === "paperless" ? chosen : [], ocr: to !== "paperless" && ocr });
      if (r.task) result = await follow(r.task);
      else if (r.inbox) result = { ok: true, text: t("send.inbox", { name: r.name }) };
      else result = { ok: true, text: t("send.saved", { name: r.name, place: to }), url: r.url };
    } catch (e) {
      result = { ok: false, text: e.message };
    }
    busy = false;
  }
  // Paperless files the document in the background: ask until it says.
  async function follow(task) {
    for (let i = 0; i < 120; i++) {
      await new Promise((r) => setTimeout(r, 1500));
      const s = await api.paperlessTask(task);
      if (s.state === "done") return { ok: true, text: t("send.filed"), url: s.url };
      if (s.state === "failed") return { ok: false, text: t("send.refused", { why: s.message }) };
    }
    return { ok: true, text: t("send.later") };
  }
  const label = $derived(to === "paperless" ? t("send.paperless") : t("send.folder", { place: to }));
</script>

{#if places.length}
  <div class="send">
    {#if places.length > 1}
      <div class="ins-seg">
        {#each places as p (p)}
          <button type="button" aria-pressed={to === p} onclick={() => { to = p; result = null; }}>{p === "paperless" ? "Paperless" : p}</button>
        {/each}
      </div>
    {/if}
    {#if to === "paperless" && targets["paperless-tags"]}
      <span class="sub">{t("send.tags")}</span>
      {#if tags && tags.length > 12}
        <input class="field" bind:value={filter} placeholder={t("send.tags.find")} />
      {/if}
      <div class="tags">
        {#each shown as g (g.id)}
          <button type="button" class="tag" aria-pressed={chosen.includes(g.id)} onclick={() => toggle(g.id)}>
            <i style:background={g.color || "var(--ins-ink-3)"}></i>{g.name}
          </button>
        {:else}
          <span class="muted">{tagsFailed ? "–" : tags === null || tags.length ? "…" : t("send.tags.none")}</span>
        {/each}
      </div>
    {/if}
    {#if result}
      <p class={result.ok ? "ok" : "error-box"}>
        {result.text}
        {#if result.url}<a href={result.url} target="_blank" rel="noopener" class="ins-btn--text">{t("send.open")}</a>{/if}
      </p>
    {/if}
    <button class="ins-btn ins-btn--secondary" disabled={busy || !to} onclick={send}>{busy ? t("send.sending") : label}</button>
  </div>
{/if}

<style>
  .send { display: flex; flex-direction: column; gap: 10px; }
  .sub { font-size: 13px; color: var(--ins-ink-2); }
  .tags { display: flex; flex-wrap: wrap; gap: 6px; }
  .tag { all: unset; cursor: pointer; display: inline-flex; align-items: center; gap: 6px; padding: 6px 9px; border: 1px solid var(--ins-rule-mid); font-size: 13px; }
  .tag i { width: 8px; height: 8px; display: inline-block; }
  .tag[aria-pressed="true"] { background: var(--ins-ink); color: var(--ins-panel); border-color: var(--ins-ink); }
  .ok { margin: 0; display: flex; gap: 8px; flex-wrap: wrap; }
  .field { font-family: var(--ins-sans); font-size: 14px; }
</style>

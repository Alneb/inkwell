<script>
  import { t } from "../lib/i18n.svelte.js";
  import { said } from "../lib/words.js";
  let { live, hero = false } = $props();
  const offline = $derived(!live || live.reasons?.includes("offline-report"));
  const paused = $derived(!offline && live?.reasons?.includes("paused"));
  const word = $derived(offline ? t("state.offline") : paused ? t("state.paused") : t("state." + live.state));
  const mark = $derived(offline || live?.state === "stopped" ? "fail" : live?.state === "processing" ? "busy" : "ok");
</script>

{#if hero}
  <div class="hero">
    <span class="ins-mark ins-mark--{mark}" style="width:10px;height:10px"></span>
    <span class="word">{word}</span>
  </div>
  {#if live?.message}<div class="msg">{said(live.message)}</div>{/if}
{:else}
  <span class="inline"><span class="ins-mark ins-mark--{mark}"></span>{word}{#if live?.message}<span class="muted"> · {said(live.message)}</span>{/if}</span>
{/if}

<style>
  .hero { display: flex; align-items: center; gap: 10px; margin-top: 6px; }
  .word { font-size: 30px; font-weight: 600; letter-spacing: -0.01em; }
  .msg { font-size: 14px; color: var(--ins-ink-2); margin-top: 4px; line-height: 1.4; }
  .inline { display: inline-flex; align-items: center; gap: 8px; font-size: 13px; min-width: 0; }
  .inline .muted { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
</style>

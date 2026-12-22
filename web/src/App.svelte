<script>
  import { onMount } from "svelte";
  import { t, lang, setLang } from "./lib/i18n.svelte.js";
  import { store, start } from "./lib/store.svelte.js";
  import { route } from "./lib/route.svelte.js";
  import StateWord from "./components/StateWord.svelte";
  import Inks from "./components/Inks.svelte";
  import Home from "./pages/Home.svelte";
  import Print from "./pages/Print.svelte";
  import Queue from "./pages/Queue.svelte";
  import Printer from "./pages/Printer.svelte";
  import Scan from "./pages/Scan.svelte";
  import Copy from "./pages/Copy.svelte";
  import Admin from "./pages/Admin.svelte";

  onMount(start);

  const pages = [
    { path: "/", key: "nav.home", page: Home },
    { path: "/print", key: "nav.print", page: Print },
    { path: "/scan", key: "nav.scan", page: Scan },
    { path: "/copy", key: "nav.copy", page: Copy },
    { path: "/queue", key: "nav.queue", page: Queue },
    { path: "/printer", key: "nav.printer", page: Printer },
    { path: "/admin", key: "nav.admin", page: Admin, admin: true },
  ];
  const tabs = ["/", "/print", "/scan", "/copy", "/queue"];
  const allowed = $derived(pages.filter((p) => !p.admin || store.info?.me?.admin));
  const current = $derived(allowed.find((p) => p.path === route.path) ?? pages[0]);
  const active = $derived(store.jobs.filter((j) => j.state === "pending" || j.state === "processing"));
  const who = $derived(store.info?.me?.user || store.info?.me?.name || t("me.guest"));
  const place = $derived([store.info?.model?.replace(/^HP /, "").replace(/ series$/, ""), store.info?.location].filter(Boolean).join(" · "));

  $effect(() => {
    document.title = current.path === "/" ? "inkwell" : `${t(current.key)} · inkwell`;
  });
</script>

{#if store.error}
  <div class="blocked">
    <div class="mono brand">inkwell</div>
    <p class="error-box">{store.error.status === 403 ? t("error.forbidden") : store.error.message}</p>
  </div>
{:else}
  <div class="shell">
    <header class="bar">
      <a href="/" data-nav class="mono brand">inkwell</a>
      <a href="/printer" data-nav class="mono muted place" class:on={current?.path === "/printer"}>{place.toUpperCase()}</a>
      <span class="desk-only"><StateWord live={store.live} /></span>
      <span class="right">
        <button class="lang mono" onclick={() => setLang(lang.code === "es" ? "en" : "es")} aria-label={t("lang")}>{lang.code === "es" ? "EN" : "ES"}</button>
        <a href="/printer" data-nav class="muted who desk-only">{who}</a>
      </span>
    </header>

    {#if !store.connected && store.info}
      <div class="offline mono">{t("offline")}</div>
    {/if}

    <div class="body">
      <nav class="side desk-only" aria-label="inkwell">
        <div class="links">
          {#each allowed as p (p.path)}
            <a href={p.path} data-nav class:on={p === current} aria-current={p === current ? "page" : undefined}>
              {t(p.key)}
              {#if p.path === "/queue" && active.length}<span class="mono">{active.length}</span>{/if}
            </a>
          {/each}
        </div>
        <div class="side-ink">
          <div class="ins-label">{t("ink")}</div>
          <Inks supplies={store.live?.supplies ?? []} small />
        </div>
      </nav>
      <main>
        {#if store.info}
          {@const Page = current.page}
          <Page kind={current.path.slice(1)} />
        {/if}
      </main>
    </div>

    <footer class="status desk-only mono">
      <span>{t("nav.queue").toUpperCase()} {active.length}{#if active[0]} · {active[0].title}{/if}</span>
      <span class="right">IPP · eSCL · SANE</span>
    </footer>

    <nav class="tabs phone-only mono" aria-label="inkwell">
      {#each tabs as path (path)}
        {@const p = pages.find((x) => x.path === path)}
        <a href={path} data-nav class:on={p === current} aria-current={p === current ? "page" : undefined}>
          {t(p.key).toUpperCase()}{#if path === "/queue" && active.length}&nbsp;{active.length}{/if}
        </a>
      {/each}
    </nav>
  </div>
{/if}

<style>
  .shell { min-height: 100vh; display: flex; flex-direction: column; }
  .bar { display: flex; align-items: center; gap: 24px; padding: 0 var(--pad); min-height: var(--ins-bar-h); border-bottom: 1px solid var(--ins-rule); background: var(--ins-panel); position: sticky; top: 0; z-index: 5; }
  .brand { font-size: 15px; font-weight: 500; letter-spacing: 0.02em; }
  .place { text-decoration: none; color: inherit; }
  .place.on { color: var(--ins-ink); }
  .place { font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .right { margin-left: auto; display: flex; align-items: center; gap: 18px; }
  .lang { all: unset; cursor: pointer; font-size: 12px; padding: 6px 8px; border: 1px solid var(--ins-rule-mid); }
  .who { font-size: 13px; }
  .offline { background: var(--ins-fail); color: #fff; padding: 6px var(--pad); font-size: 12px; }
  .body { flex: 1; display: flex; min-height: 0; }
  main { flex: 1; min-width: 0; padding-bottom: 72px; }
  .side { width: 220px; flex: none; border-right: 1px solid var(--ins-rule-soft); background: var(--ins-panel); display: flex; flex-direction: column; }
  .links { display: flex; flex-direction: column; padding: 12px 0; font-size: 14px; position: sticky; top: var(--ins-bar-h); }
  .links a { padding: 10px 24px; color: var(--ins-ink-2); display: flex; justify-content: space-between; }
  .links a.on { color: var(--ins-ink); font-weight: 600; box-shadow: inset 2px 0 0 var(--ins-ink); }
  .links a span { font-size: 12px; font-weight: 400; }
  .side-ink { margin-top: auto; padding: 18px 24px 22px; border-top: 1px solid var(--ins-rule-soft); display: flex; flex-direction: column; gap: 10px; position: sticky; bottom: 28px; background: var(--ins-panel); }
  .status { display: flex; gap: 24px; padding: 6px 24px; border-top: 1px solid var(--ins-rule-soft); background: var(--ins-panel); font-size: 11px; color: var(--ins-ink-2); position: sticky; bottom: 0; }
  .tabs { position: fixed; left: 0; right: 0; bottom: 0; display: grid; grid-template-columns: repeat(5, minmax(0, 1fr)); border-top: 1px solid var(--ins-rule); background: var(--ins-panel); font-size: 11px; letter-spacing: 0.06em; padding-bottom: env(safe-area-inset-bottom); z-index: 5; }
  .tabs a { padding: 16px 0 18px; text-align: center; color: var(--ins-ink-2); }
  .tabs a.on { color: var(--ins-ink); font-weight: 500; box-shadow: inset 0 2px 0 var(--ins-ink); }
  .blocked { max-width: 480px; margin: 60px auto; padding: 0 20px; }
  @media (max-width: 899px) { .desk-only { display: none !important; } main { padding-bottom: 80px; } }
  @media (min-width: 900px) {
    .phone-only { display: none !important; }
    /* The app is the window: the bar and status stay, each page scrolls inside (the Scan page
       fits its document view to what is left). */
    .shell { height: 100vh; height: 100dvh; min-height: 0; overflow: hidden; }
    main { padding-bottom: 0; overflow-y: auto; }
  }
</style>

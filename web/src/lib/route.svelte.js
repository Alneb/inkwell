// Pages are plain paths (/print, /queue); links with data-nav move without reloading.
export const route = $state({ path: location.pathname, query: new URLSearchParams(location.search) });

export function go(href, replace = false) {
  const u = new URL(href, location.href);
  if (replace) history.replaceState(null, "", u);
  else history.pushState(null, "", u);
  route.path = u.pathname;
  route.query = u.searchParams;
  window.scrollTo(0, 0);
}

addEventListener("popstate", () => {
  route.path = location.pathname;
  route.query = new URLSearchParams(location.search);
});

addEventListener("click", (e) => {
  const a = e.target.closest?.("a[data-nav]");
  if (!a || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey) return;
  e.preventDefault();
  go(a.getAttribute("href"));
});

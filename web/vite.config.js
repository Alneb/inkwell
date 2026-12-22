import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// Built into inkwell (crates/inkwell/src/spa.rs embeds dist/). The app is served at the root of
// the IPP port; its API is /api/. Development: run `inkwell serve` (or the fake one,
// `inkwell --fake <fixtures> serve`) and set INKWELL_SERVER if it is not on 127.0.0.1:8631;
// vite proxies /api to it, so the app stays same-origin as in production.
const server = process.env.INKWELL_SERVER || "http://127.0.0.1:8631";

export default defineConfig({
  plugins: [svelte()],
  server: { proxy: { "/api": { target: server, changeOrigin: false } } },
  build: { chunkSizeWarningLimit: 300 },
});

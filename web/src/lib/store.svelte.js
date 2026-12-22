// The printer and its jobs, live from the server's event stream.
import { api } from "./api.js";

export const store = $state({
  info: null, // GET /api/printer: name, model, choices, duplex, me
  live: null, // printer state, ink
  jobs: [],
  connected: false,
  error: null, // { status, message } when the API refuses us
});

let es = null;
let retry = 1000;

export async function start() {
  try {
    store.info = await api.printer();
    store.live = store.info.live;
    store.error = null;
  } catch (e) {
    store.error = { status: e.status, message: e.message };
    setTimeout(start, 5000);
    return;
  }
  connect();
}

function connect() {
  es?.close();
  es = new EventSource("/api/events");
  es.addEventListener("state", (e) => {
    const s = JSON.parse(e.data);
    store.live = s.printer;
    store.jobs = s.jobs;
    store.connected = true;
    retry = 1000;
  });
  es.onerror = () => {
    store.connected = false;
    es.close();
    setTimeout(connect, retry);
    retry = Math.min(retry * 2, 15000);
  };
}

/** Re-reads who we are (after changing the name). */
export async function refreshInfo() {
  store.info = await api.printer();
}

// Runs one scan through the API and reports as it goes: { state, lines, height, live } where
// live is the URL of the page so far (refreshed while the head moves).
import { api } from "./api.js";

const EVERY = 700;

export async function runScan(opts, onUpdate, signal) {
  const { scan, doc } = await api.scan(opts);
  let n = 0;
  const abort = () => api.scanCancel(scan).catch(() => {});
  signal?.addEventListener("abort", abort, { once: true });
  try {
    for (;;) {
      await new Promise((r) => setTimeout(r, EVERY));
      const s = await api.scanState(scan);
      const live = s.lines > 0 ? `/api/scan/${scan}/live.jpg?n=${n++}` : null;
      onUpdate({ ...s, live });
      if (s.state !== "scanning") return { ...s, doc, live };
    }
  } finally {
    signal?.removeEventListener("abort", abort);
  }
}

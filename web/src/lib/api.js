// The server's JSON API (crates/inkwell/src/web.rs). This browser names itself with a random
// device id and an optional display name, kept as cookies so the event stream carries them too.

function cookie(name) {
  const m = document.cookie.split("; ").find((c) => c.startsWith(name + "="));
  return m ? m.slice(name.length + 1) : null;
}
function setCookie(name, value) {
  const secure = location.protocol === "https:" ? "; Secure" : "";
  document.cookie = `${name}=${value}; Path=/; Max-Age=${5 * 365 * 86400}; SameSite=Lax${secure}`;
}

if (!cookie("iw_device")) {
  const a = new Uint8Array(12);
  crypto.getRandomValues(a);
  setCookie("iw_device", Array.from(a, (b) => b.toString(16).padStart(2, "0")).join(""));
}

export function myName() {
  const n = cookie("iw_name");
  return n ? decodeURIComponent(n) : "";
}
export function setMyName(name) {
  setCookie("iw_name", encodeURIComponent(name.trim().slice(0, 40)));
}

function clean(o) {
  return Object.fromEntries(Object.entries(o).filter(([, v]) => v !== null && v !== undefined && v !== ""));
}

export class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

async function check(r) {
  if (r.ok) return r.status === 204 ? null : r.json();
  let msg = r.statusText;
  try {
    msg = (await r.json()).error || msg;
  } catch {}
  throw new ApiError(r.status, msg);
}

export const api = {
  printer: () => fetch("/api/printer").then(check),
  jobs: () => fetch("/api/jobs").then(check),
  cancel: (id) => fetch(`/api/jobs/${id}/cancel`, { method: "POST" }).then(check),
  release: (id) => fetch(`/api/jobs/${id}/release`, { method: "POST" }).then(check),

  async json(method, url, body) {
    const r = await fetch(url, { method, headers: body ? { "Content-Type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined });
    return check(r);
  },
  scan: (opts) => api.json("POST", "/api/scan", opts),
  scanState: (id) => fetch(`/api/scan/${id}`).then(check),
  scanCancel: (id) => fetch(`/api/scan/${id}`, { method: "DELETE" }).then(check),
  doc: (doc) => fetch(`/api/docs/${doc}`).then(check),
  docs: () => fetch("/api/docs").then(check),
  docNew: (name) => api.json("POST", "/api/docs", name ? { name } : {}),
  docRename: (doc, name) => api.json("PATCH", `/api/docs/${doc}`, { name }),
  /** Moves pages to another document (`to`), or to a new one: resolves to { from, to }. */
  docMove: (doc, pages, to, at) => api.json("POST", `/api/docs/${doc}/move`, { pages, ...(to ? { to } : {}), ...(at != null ? { at } : {}) }),
  docDelete: (doc) => fetch(`/api/docs/${doc}`, { method: "DELETE" }).then(check),
  pageDelete: (doc, n) => fetch(`/api/docs/${doc}/pages/${n}`, { method: "DELETE" }).then(check),
  pageEdit: (doc, n, body) => api.json("POST", `/api/docs/${doc}/pages/${n}/edit`, body),
  pageFields: (doc, n) => fetch(`/api/docs/${doc}/pages/${n}/fields`).then(check),
  /** A PNG (a signature) for a note: { file, width, height }. */
  noteImage: (doc, png) => fetch(`/api/docs/${doc}/images`, { method: "POST", body: png }).then(check),
  pagesRemove: (doc, pages) => api.json("POST", `/api/docs/${doc}/remove`, { pages }),
  pageCopy: (doc, n) => api.json("POST", `/api/docs/${doc}/pages/${n}/copy`),
  pageBlank: (doc, at) => api.json("POST", `/api/docs/${doc}/blank?` + new URLSearchParams(clean({ at }))),
  /** A PDF's pages or a picture into the document (`doc` null: a new one), before page `at`. */
  docImport: (doc, file, at) =>
    fetch(`/api/docs/${doc ?? "new"}/import?` + new URLSearchParams(clean({ at, name: file.name })), { method: "POST", body: file }).then(check),
  printerLog: (limit, before) => fetch(`/api/printer/log?limit=${limit}${before ? `&before=${before}` : ""}`).then(check),
  admin: () => fetch("/api/admin").then(check),
  printerDetails: () => fetch("/api/printer/details").then(check),
  adminPause: () => api.json("POST", "/api/admin/pause"),
  adminResume: () => api.json("POST", "/api/admin/resume"),
  adminCancelAll: () => api.json("POST", "/api/admin/cancel-all"),
  reorder: (doc, order) => api.json("POST", `/api/docs/${doc}/order`, order),
  docPrint: (doc, choices) => fetch(`/api/docs/${doc}/print?` + new URLSearchParams(clean(choices)), { method: "POST" }).then(check),
  send: (doc, body) => api.json("POST", `/api/docs/${doc}/send`, body),
  paperlessTags: () => fetch("/api/send/paperless/tags").then(check),
  paperlessTask: (task) => fetch(`/api/send/paperless/tasks/${task}`).then(check),
  idCopy: (doc, choices) => fetch(`/api/docs/${doc}/idcopy?` + new URLSearchParams(clean(choices)), { method: "POST" }).then(check),

  draftPrint: (id, choices) => fetch(`/api/drafts/${id}/print?` + new URLSearchParams(clean(choices)), { method: "POST" }).then(check),
  draftDelete: (id) => fetch(`/api/drafts/${id}`, { method: "DELETE" }).then(check),

  /** Sends a file to print; `onProgress(fraction)` while it uploads. Resolves to { id }. */
  print(file, choices, onProgress) {
    return upload("/api/jobs?" + new URLSearchParams({ title: file.name, ...clean(choices) }), file, onProgress);
  },
  /** Uploads a file to preview (and then print); resolves to the draft: { id, pages, previews, sizes }. */
  draft(file, onProgress) {
    return upload("/api/drafts?" + new URLSearchParams({ title: file.name }), file, onProgress);
  },
};

function upload(url, file, onProgress) {
  return new Promise((resolve, reject) => {
    const x = new XMLHttpRequest();
    x.open("POST", url);
    x.upload.onprogress = (e) => e.lengthComputable && onProgress?.(e.loaded / e.total);
    x.onload = () => {
      let body = {};
      try {
        body = JSON.parse(x.responseText);
      } catch {}
      if (x.status >= 200 && x.status < 300) resolve(body);
      else reject(new ApiError(x.status, body.error || x.statusText));
    };
    x.onerror = () => reject(new ApiError(0, "network error"));
    x.send(file);
  });
}

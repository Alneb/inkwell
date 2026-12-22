// Smoke test of the web app against a running inkwell (INKWELL_URL, default the dev server on
// 127.0.0.1:8631, e.g. `inkwell --fake tests/fixtures/deskjet2050 serve`): every page on a phone
// and a desktop, in English and Spanish, with screenshots in test/shots/; then one real print
// from the print page (the fake printer swallows it). Fails on any console error.
import { chromium } from "playwright-core";
import { mkdirSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { chromiumPath } from "./chromium.mjs";

const base = process.env.INKWELL_URL || "http://127.0.0.1:8631";
const shots = new URL("./shots/", import.meta.url).pathname;
mkdirSync(shots, { recursive: true });

const pdf = shots + "test.pdf";
execFileSync("gs", ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=pdfwrite", "-sPAPERSIZE=a4", "-o", pdf, "-c",
  "/Helvetica findfont 28 scalefont setfont 72 700 moveto (inkwell web test) show showpage 72 700 moveto (page two) show showpage"]);

const five = shots + "five.pdf";
execFileSync("gs", ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=pdfwrite", "-sPAPERSIZE=a4", "-o", five, "-c",
  "/Helvetica-Bold findfont 300 scalefont setfont 1 1 5 { 4 string cvs 200 300 moveto show showpage } for"]);

// A stand-in Paperless (the dev config's send.paperless points here, token "smoke"): tags, a
// document posted, its task done at once.
const paperless = { posted: [] };
const PAPERLESS_PORT = Number(process.env.FAKE_PAPERLESS_PORT || 8641);
const fake = createServer((req, res) => {
  const json = (code, v) => { res.writeHead(code, { "Content-Type": "application/json" }); res.end(JSON.stringify(v)); };
  if (req.headers.authorization !== "Token smoke") return json(401, { detail: "Invalid token." });
  if (req.method === "GET" && req.url.startsWith("/api/tags/"))
    return json(200, { count: 2, next: null, results: [{ id: 3, name: "Bills", color: "#e31a1c" }, { id: 4, name: "Health", color: "#1f78b4" }] });
  if (req.method === "POST" && req.url === "/api/documents/post_document/") {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => { paperless.posted.push(Buffer.concat(chunks).toString("latin1")); json(200, "11111111-2222-4333-8444-555555555555"); });
    return;
  }
  if (req.method === "GET" && req.url.startsWith("/api/tasks/"))
    return json(200, [{ status: "SUCCESS", result: "Success. New document id 7 created", related_document: "7" }]);
  json(404, { detail: "Not found." });
});
await new Promise((r) => fake.listen(PAPERLESS_PORT, "127.0.0.1", r));

const browser = await chromium.launch({ executablePath: chromiumPath() });
const errors = [];
let failed = false;
// Polls an async condition (Playwright's waitForFunction does not wait for a promise).
async function until(what, cond, ms = 10000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await cond();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 300));
  }
}

function check(cond, what) {
  console.log((cond ? "ok   " : "FAIL ") + what);
  if (!cond) failed = true;
}

for (const [device, viewport] of [["phone", { width: 390, height: 844 }], ["desktop", { width: 1440, height: 900 }]]) {
  for (const lang of ["en", "es"]) {
    const ctx = await browser.newContext({ viewport, locale: lang === "es" ? "es-ES" : "en-GB" });
    const page = await ctx.newPage();
    page.on("console", (m) => m.type() === "error" && errors.push(`${device}/${lang}: ${m.text()}`));
    page.on("pageerror", (e) => errors.push(`${device}/${lang}: ${e.message}`));
    for (const path of ["/", "/print", "/queue", "/printer", "/scan", "/copy"]) {
      await page.goto(base + path);
      await page.waitForSelector("main h1, main .home", { timeout: 5000 });
      await page.waitForTimeout(300);
      await page.screenshot({ path: `${shots}${device}-${lang}${path === "/" ? "-home" : path.replace("/", "-")}.png`, fullPage: true });
    }
    await page.goto(base + "/");
    const word = await page.locator(".hero .word").textContent();
    check(lang === "es" ? word === "Lista" || word === "Trabajando" : word === "Ready" || word === "Working", `${device}/${lang}: status word "${word}"`);
    await ctx.close();
  }
}

// One print from the print page, followed in the queue.
{
  const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "en-GB" });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`print: ${e.message}`));
  await page.goto(base + "/printer");
  await page.fill("#name", "Smoke Test");
  await page.click("form button");
  await page.goto(base + "/print");
  await page.setInputFiles("input[type=file]", pdf);
  await page.fill("#copies", "2");
  await page.click(".go .ins-btn--primary");
  await page.waitForSelector(".sent .job", { timeout: 10000 });
  check(true, "print: job sent and shown");
  const by = await page.locator(".sent .meta").textContent();
  check(by.includes("Smoke Test"), `print: job carries the name (${by.trim()})`);
  await page.waitForFunction(() => /DONE|FAILED/.test(document.querySelector(".sent .state")?.textContent || ""), null, { timeout: 120000 });
  const state = await page.locator(".sent .state").textContent();
  check(state.trim() === "DONE", `print: job ended ${state.trim()}`);
  await page.screenshot({ path: shots + "phone-en-printed.png", fullPage: true });
  await ctx.close();
}

// Several pages per sheet, and a booklet (held after the fronts, released from the page).
{
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 }, locale: "en-GB" });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`n-up: ${e.message}`));
  await page.goto(base + "/print");
  await page.setInputFiles("input[type=file]", five);
  const pfilters = (await (await page.request.get(base + "/api/printer")).json()).choices.filters ?? [];
  check(!pfilters.length || (await page.locator("[data-testid=print-filters]").count()) === 1, `print: the boldness correction is shown with its switch (${pfilters.join(", ") || "none configured"})`);
  await page.waitForSelector(".preview figure", { timeout: 30000 });
  const summary = async () => (await page.locator(".preview .sum").textContent()).trim();
  check((await summary()) === "5 pages · 5 sheets", `preview: one page a sheet (${await summary()})`);
  await page.waitForFunction(() => [...document.querySelectorAll(".preview img")].every((i) => i.complete && i.naturalWidth > 0));
  check((await page.locator(".preview img").count()) === 5, "preview: every page drawn");
  await page.getByRole("button", { name: "4", exact: true }).click();
  check((await summary()) === "5 pages · 2 sheets" && (await page.locator(".preview figure").count()) === 2, `preview: 4 a sheet (${await summary()})`);
  await page.fill("#pages", "2-3");
  check((await summary()) === "2 pages · 1 sheet", `preview: page range (${await summary()})`);
  await page.fill("#pages", "");
  await page.screenshot({ path: shots + "desktop-en-preview-4up.png", fullPage: true });
  await page.click(".go .ins-btn--primary");
  await page.waitForSelector(".sent .job", { timeout: 10000 });
  await page.waitForFunction(() => /DONE|FAILED/.test(document.querySelector(".sent .state")?.textContent || ""), null, { timeout: 120000 });
  check((await page.locator(".sent .state").textContent()).trim() === "DONE", "4 per sheet: printed");
  const jobs = await (await page.request.get(base + "/api/jobs")).json();
  const four = (jobs.jobs ?? jobs).find((j) => j.choices?.["number-up"] === 4);
  check(!!four, "4 per sheet: the job asks for 4 pages a sheet");

  await page.goto(base + "/print");
  await page.setInputFiles("input[type=file]", five);
  await page.getByRole("button", { name: "Booklet", exact: true }).click();
  await page.waitForSelector(".preview figure", { timeout: 30000 });
  check((await summary()) === "5 pages · 2 sheets" && (await page.locator(".preview figure").count()) === 4, `preview: booklet sides (${await summary()})`);
  check((await page.locator(".preview figcaption").first().textContent()) === "Sheet 1 · front", "preview: booklet sides named");
  await page.screenshot({ path: shots + "desktop-en-preview-booklet.png", fullPage: true });
  check(await page.locator(".hint", { hasText: "fold the stack" }).isVisible(), "booklet: the folding hint shows");
  check((await page.getByText("Pages per sheet").count()) === 0, "booklet: pages per sheet hidden");
  await page.click(".go .ins-btn--primary");
  await page.waitForSelector(".sent .held", { timeout: 120000 });
  check(true, "booklet: held after the fronts");
  await page.screenshot({ path: shots + "desktop-en-booklet-held.png", fullPage: true });
  await page.click(".sent .held .ins-btn--primary");
  await page.waitForFunction(() => /DONE|FAILED/.test(document.querySelector(".sent .state")?.textContent || ""), null, { timeout: 120000 });
  check((await page.locator(".sent .state").textContent()).trim() === "DONE", "booklet: backs printed after Continue");
  await ctx.close();
}

// "Share → inkwell" from another app: a PNG posted to the share target opens the print page with it.
{
  const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "en-GB" });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`share: ${e.message}`));
  await page.goto(base + "/");
  execFileSync("gs", ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=png16m", "-r40", "-o", shots + "shot.png", pdf]);
  const { readFileSync } = await import("node:fs");
  const r = await page.request.post(base + "/share", {
    multipart: { title: "a screenshot", file: { name: "screenshot.png", mimeType: "image/png", buffer: readFileSync(shots + "shot.png") } },
    maxRedirects: 0,
  });
  const loc = r.headers()["location"] || "";
  check(r.status() === 303 && loc.startsWith("/print?shared="), `share: redirected to the print page (${r.status()} ${loc})`);
  await page.goto(base + loc);
  await page.waitForSelector(".drop .fname", { timeout: 5000 });
  check((await page.locator(".drop .fname").textContent()) === "screenshot.png", "share: the file is ready to print");
  await page.click(".go .ins-btn--primary");
  await page.waitForSelector(".sent .job", { timeout: 10000 });
  await page.waitForFunction(() => /DONE|FAILED/.test(document.querySelector(".sent .state")?.textContent || ""), null, { timeout: 120000 });
  check((await page.locator(".sent .state").textContent()).trim() === "DONE", "share: the PNG printed");
  const again = await page.request.get(base + "/api/" + loc.replace("/print?", "").replace("=", "/"));
  check(again.status() === 404, "share: the file is handed over once");
  await ctx.close();
}

// A two-page scan, then the ID copy wizard, on the fake scanner.
{
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: "en-GB" });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`scan: ${e.message}`));
  await page.goto(base + "/scan");
  await page.click("text=Grey");
  await page.click(".side .ins-btn--primary");
  await page.waitForSelector(".stage img", { timeout: 60000 });
  await page.click("text=Scan another page");
  await page.waitForFunction(() => document.querySelectorAll(".strip .thumb").length === 2, null, { timeout: 60000 });
  check(true, "scan: two pages in the document");
  const href = await page.locator("a[download]").first().getAttribute("href");
  const pdf = await page.request.get(base + href);
  check(pdf.ok() && (await pdf.body()).subarray(0, 5).toString() === "%PDF-", `scan: the PDF downloads (${pdf.status()})`);
  const loaded = () => page.waitForFunction(() => [...document.querySelectorAll(".strip img, .stage img")].every((i) => i.complete && i.naturalWidth > 0), null, { timeout: 10000 });
  await loaded();
  check(true, "scan: page pictures load");
  const docId = href.split("/")[3];
  const info = () => page.evaluate((d) => fetch(`/api/docs/${d}`).then((r) => r.json()), docId);
  // The editor: the page large, turn, each cleanup step on and off, a hand cut.
  {
    await page.click(".strip .thumb >> nth=0");
    const [w0, h0] = await info().then((j) => [j.pages[0].width, j.pages[0].height]);
    await page.click("[aria-label='Turn right']");
    await until("the page turned", async () => { const j = await info(); return j.pages[0].width === h0 && j.pages[0].height === w0 && j.pages[0].edit.turn === 1; });
    check(true, `scan: turned a quarter (${w0}×${h0} → ${h0}×${w0})`);
    const white = (await info()).pages[0].edit.white;
    await page.click("[data-testid=flag-white]");
    await until("white paper toggled", async () => (await info()).pages[0].edit.white === !white);
    await page.click("[data-testid=flag-white]");
    await until("white paper back", async () => (await info()).pages[0].edit.white === white);
    check((await info()).pages[0].raw, "scan: a cleanup step goes off and on again (from the raw scan)");
    const said = await page.locator("[data-testid=found]").textContent();
    check(/White paper/.test(said) && /Glass edges/.test(said) && /Cut out item/.test(said) && (await info()).pages[0].found, "scan: what each cleanup step found is said");
    check((await page.locator("[data-testid=compare]").count()) === 1, "scan: the original scan can be compared");
    await loaded();
    await page.click("[data-testid=page-crop]");
    await page.waitForSelector("[data-testid=crop-box]");
    const handle = await page.locator("[data-testid=crop-se]").boundingBox();
    const frameBox = await page.locator("[data-testid=crop-box]").boundingBox();
    await page.mouse.move(handle.x + handle.width / 2, handle.y + handle.height / 2);
    await page.mouse.down();
    await page.mouse.move(handle.x - frameBox.width / 2, handle.y - frameBox.height / 2, { steps: 5 });
    await page.mouse.up();
    await page.screenshot({ path: shots + "desktop-en-crop.png" });
    await page.click("[data-testid=crop-apply]");
    await page.waitForSelector("[data-testid=crop-box]", { state: "detached" });
    const p0 = (await info()).pages[0];
    // The frame starts at 5 %–95 %; its corner was dragged about halfway in.
    const near = (v, of) => v > of * 0.38 && v < of * 0.52;
    check(near(p0.width, h0) && near(p0.height, w0) && p0.base, `scan: cropped to the frame (${p0.width}×${p0.height})`);
    // Cropping again starts from the uncut page, with the cut as the frame.
    await page.click("[data-testid=page-crop]");
    await page.waitForSelector("[data-testid=crop-box]");
    check((await page.locator(".stage img").getAttribute("src")).includes("base=1"), "scan: the crop is drawn on the uncut page");
    await page.click("text=Whole page");
    await page.waitForSelector("[data-testid=crop-box]", { state: "detached" });
    check(await info().then((j) => j.pages[0].width === h0 && !j.pages[0].base), "scan: the cut is undone");
    await loaded();
  }
  // Several documents: split page 2 off, then add it back.
  {
    await page.click(".strip .thumb >> nth=1");
    await page.click("text=Split here");
    await page.waitForFunction(() => document.querySelectorAll(".tabs .tab:not(.new)").length === 2 && !document.querySelector(".strip") && document.querySelector(".stage img"), null, { timeout: 10000 });
    check(true, "scan: split into a second document");
    await page.screenshot({ path: shots + "desktop-en-split.png" });
    await page.selectOption("[data-testid=doc-merge]", { index: 1 });
    await page.waitForFunction(() => document.querySelectorAll(".tabs .tab:not(.new)").length === 1 && document.querySelectorAll(".strip .thumb").length === 2, null, { timeout: 10000 });
    check(true, "scan: merged back into one");
  }
  // PDFs: a PDF's pages come in as PDF pages; picked pages are acted on together.
  {
    const before = (await info()).pages.length;
    await page.setInputFiles(".main input[type=file]", five);
    await until("the PDF's pages added", async () => (await info()).pages.length === before + 5, 60000);
    await page.waitForFunction((n) => document.querySelectorAll(".strip .thumb").length === n, before + 5);
    check((await info()).pages.filter((p) => p.pdf).length === 5 && (await page.locator(".strip .thumb .kind").count()) === 5, "pdf: a PDF's five pages come in as PDF pages");
    await page.click(`.strip .thumb >> nth=${before}`);
    check((await page.locator("[data-testid=flag-white]").count()) === 0, "pdf: the scan cleanup is off for a PDF page");
    // Black-out: a box dragged over the page is painted into it; a PDF page goes as its picture.
    await page.click("[data-testid=page-mark]");
    await page.waitForTimeout(300); // the page view settles (it does not move, but it is measured after a frame)
    const area = await page.locator("[data-testid=mark-area]").boundingBox();
    await page.mouse.move(area.x + area.width * 0.2, area.y + area.height * 0.1);
    await page.mouse.down();
    await page.mouse.move(area.x + area.width * 0.7, area.y + area.height * 0.3, { steps: 5 });
    await page.mouse.up();
    await until("the box saved", async () => ((await info()).pages[before].edit.marks ?? []).length === 1);
    const pm = (await info()).pages[before];
    const [mx, my, mw, mh] = pm.edit.marks[0].r;
    check(pm.pdf && pm.edit.marks[0].ink === "black" && Math.abs(mx - 0.2) < 0.03 && Math.abs(my - 0.1) < 0.03 && Math.abs(mw - 0.5) < 0.03 && Math.abs(mh - 0.2) < 0.03, `mark: a black box where it was dragged (${pm.edit.marks[0].r.map((v) => v.toFixed(2))})`);
    check(pm.mm[0] > 200 && pm.width > 2000, `mark: the PDF page is drawn at 300 dpi for it (${pm.width} px, ${pm.mm[0]} mm)`);
    await page.screenshot({ path: shots + "desktop-en-mark.png" });
    const dark = await page.evaluate(async (u) => {
      const img = new Image();
      img.src = u;
      await img.decode();
      const c = document.createElement("canvas");
      [c.width, c.height] = [img.width, img.height];
      const g = c.getContext("2d");
      g.drawImage(img, 0, 0);
      return g.getImageData(Math.round(img.width * 0.45), Math.round(img.height * 0.2), 1, 1).data[0];
    }, `/api/docs/${(await info()).doc}/pages/${before}?w=800&v=${pm.file}`);
    check(dark < 20, `mark: the box is painted into the page (${dark})`);
    check(await page.locator("[data-testid=found-marks]").isVisible(), "mark: the page says what the boxes do");
    await page.click("[data-testid=unmark]");
    await until("the box removed", async () => ((await info()).pages[before].edit.marks ?? []).length === 0);
    await page.click("[data-testid=mark-done]");
    check((await info()).pages[before].pdf, "mark: the box removed, the page is PDF again");
    await page.click(`.strip .thumb >> nth=${before + 4}`, { modifiers: ["Shift"] });
    check((await page.locator(".strip .thumb.picked").count()) === 5, "pdf: Shift-click picks a run of pages");
    const part = await page.request.get(base + (await page.locator("[data-testid=pages-pdf]").getAttribute("href")));
    check(part.ok() && (await part.body()).subarray(0, 5).toString() === "%PDF-", `pdf: a PDF of the picked pages (${part.status()})`);
    await page.click("[aria-label='Turn right']");
    await until("the picked pages turned", async () => (await info()).pages.slice(before).every((p) => p.edit.turn === 1));
    { const ps = (await info()).pages; check(ps.filter((p) => p.pdf).length === 5 && ps.slice(before).every((p) => p.edit.turn === 1), `pdf: the picked pages turn together and stay PDF (${ps.map((p) => (p.pdf ? "P" : "s") + p.edit.turn).join(" ")})`); }
    await page.click("[data-testid=page-copy]");
    await until("the picked pages duplicated", async () => (await info()).pages.length === before + 10);
    await page.click(`.strip .thumb >> nth=${before}`);
    await page.click(`.strip .thumb >> nth=${before + 9}`, { modifiers: ["Shift"] });
    page.once("dialog", (d) => d.accept());
    await page.click("[data-testid=page-remove]");
    await until("the picked pages removed", async () => (await info()).pages.length === before);
    check(true, "pdf: picked pages duplicate and go together");
    await page.click(".strip .thumb >> nth=0");
    await page.click("[data-testid=page-blank]");
    await until("a blank page", async () => { const j = await info(); return j.pages.length === before + 1 && j.pages[1].pdf; });
    const fit = await page.request.get(base + `/api/docs/${(await info()).doc}/file?format=pdf&fit=a4`);
    check(fit.ok() && (await fit.body()).subarray(0, 5).toString() === "%PDF-", `pdf: the document with a blank page, every page A4 (${fit.status()})`);
    await page.click(".strip .thumb >> nth=1");
    await page.click("[data-testid=page-remove]");
    await until("the blank page removed", async () => (await info()).pages.length === before);
  }
  await page.screenshot({ path: shots + "desktop-en-scanned.png", fullPage: true });
  const send = await page.evaluate(() => fetch("/api/printer").then((r) => r.json()).then((i) => i.send));
  if (send?.paperless && send["paperless-tags"]) {
    await page.fill(".docname", "Tax 2026");
    await page.click(".tag >> text=Bills");
    await page.click("text=Send to Paperless");
    await page.waitForSelector(".send .ok, .send .error-box", { timeout: 20000 });
    const said = await page.locator(".send p").textContent();
    const body = paperless.posted[0] || "";
    check(said.includes("Filed in Paperless") && body.includes('filename="Tax 2026.pdf"') && body.includes("%PDF-") && /name="tags"\r\n\r\n3\r\n/.test(body),
      `scan: sent to Paperless with its tag (${said.trim()})`);
    await page.screenshot({ path: shots + "desktop-en-sent.png", fullPage: true });
  } else if (send?.paperless) {
    await page.fill(".docname", "Tax 2026");
    check((await page.locator(".tag").count()) === 0, "scan: no tags for Paperless's inbox");
    await page.click("text=Send to Paperless");
    await page.waitForSelector(".send .ok, .send .error-box", { timeout: 20000 });
    const said = await page.locator(".send p").textContent();
    check(/Tax 2026( \(\d+\))?\.pdf is in Paperless's inbox/.test(said), `scan: placed in Paperless's inbox (${said.trim()})`);
    await page.screenshot({ path: shots + "desktop-en-sent.png", fullPage: true });
  } else check(false, "scan: the dev config has no send.paperless");
  for (const folder of send?.folders || []) {
    await page.click(`.send .ins-seg >> text=${folder}`);
    await page.click(`text=Save in ${folder}`);
    await page.waitForSelector(`.send p:has-text("${folder}")`, { timeout: 20000 });
    const said = await page.locator(".send p").textContent();
    check(/Saved as Tax 2026( \(\d+\))?\.pdf/.test(said), `scan: stored in ${folder} (${said.trim()})`);
  }
  await page.click(".tabs .tab.new");
  await page.waitForSelector(".main .empty p.muted");

  await page.goto(base + "/copy");
  await page.click("text=ID card or passport");
  await page.click(".rows >> text=Black");
  // At 300 dpi the fake glass is empty: refused at once, with the reason.
  await page.click("text=Scan the front");
  await page.waitForSelector(".error-box", { timeout: 60000 });
  check((await page.locator(".error-box").textContent()).includes("No card found"), "ID copy: an empty glass is refused");
  // At 100 dpi the fake holds an item: the whole wizard.
  await page.selectOption("select", "100");
  await page.click("text=Scan the front");
  await page.waitForSelector("text=Scan the back", { timeout: 60000 });
  await page.selectOption("select", "100");
  await page.click("text=Scan the back");
  await page.waitForSelector("text=Print the copy", { timeout: 60000 });
  await page.screenshot({ path: shots + "desktop-en-idcopy.png", fullPage: true });
  await page.click("text=Print the copy");
  await page.waitForSelector(".job", { timeout: 60000 });
  await page.waitForFunction(() => /DONE|FAILED/.test(document.querySelector(".job .state")?.textContent || ""), null, { timeout: 120000 });
  const st = (await page.locator(".job .state").first().textContent()).trim();
  check(st === "DONE", `ID copy: job ended ${st}`);
  await ctx.close();
}

// The admin page: only for admins (the dev config trusts 127.0.0.1 as the proxy and names "admin").
{
  const guest = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: "en-GB" });
  const gp = await guest.newPage();
  await gp.goto(base + "/");
  const refused = await gp.evaluate(() => fetch("/api/admin").then((r) => r.status));
  check(refused === 403, `admin: a guest is refused (${refused})`);
  check((await gp.locator("nav.side a[href='/admin']").count()) === 0, "admin: no Admin link for a guest");
  await guest.close();

  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: "en-GB", extraHTTPHeaders: { "Remote-User": "admin" } });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`admin: ${e.message}`));
  page.on("console", (m) => m.type() === "error" && errors.push(`admin: ${m.text()}`));
  await page.goto(base + "/");
  await page.click("nav.side a[href='/admin']");
  await page.waitForSelector("table.usage tbody tr", { timeout: 10000 });
  const rows = await page.locator("table.usage tbody tr").count();
  const pages = Number(await page.locator("table.usage tfoot td").nth(2).textContent());
  check(rows >= 1 && pages >= 1, `admin: usage per person (${rows} people, ${pages} pages in 30 days)`);
  check((await page.locator("text=Queue database").count()) === 1, "admin: storage listed");
  check((await page.locator("text=Paperless").count()) >= 1, "admin: settings listed");
  const leaked = await page.evaluate(() => fetch("/api/admin").then((r) => r.text()).then((t) => /token_file|secret/i.test(t)));
  check(!leaked, "admin: no secrets in the settings");
  await page.click("text=Pause printing");
  await page.waitForSelector("text=Resume printing", { timeout: 10000 });
  const liveNow = () => page.evaluate(() => fetch("/api/printer").then((r) => r.json()).then((i) => i.live));
  const liveSays = (paused) => until(`paused=${paused}`, async () => { const l = await liveNow(); return l.reasons.includes("paused") === paused && l; });
  const live = await liveSays(true);
  check(live.state === "stopped" && live.reasons.includes("paused"), `admin: paused, the printer says so (${live.state} ${live.reasons})`);
  await page.waitForSelector(".hero .word:text('Paused')", { timeout: 10000 });
  check(true, "admin: the page says Paused");
  await page.screenshot({ path: shots + "desktop-en-admin.png", fullPage: true });
  await page.click("text=Resume printing");
  await page.waitForSelector("text=Pause printing", { timeout: 10000 });
  const after = await liveSays(false);
  check(!after.reasons.includes("paused") && after.state !== "stopped", `admin: resumed (${after.state} ${after.reasons})`);
  await page.goto(base + "/printer");
  await page.waitForSelector("[data-testid=printer-log] li", { timeout: 10000 });
  await until("the pause in the printer log", async () => (await page.locator("[data-testid=printer-log] li", { hasText: "Paused by admin" }).count()) > 0 || (await page.reload(), false), 15000);
  check(true, "printer log: the pause is in the history");
  await page.screenshot({ path: shots + "desktop-en-printer-log.png", fullPage: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(base + "/printer");
  await page.click("main a[href='/admin']");
  await page.waitForSelector("table.usage", { timeout: 10000 });
  await page.screenshot({ path: shots + "phone-en-admin.png", fullPage: true });
  check(true, "admin: reached from the printer page on a phone");
  await ctx.close();
}

await browser.close();
fake.close();
for (const e of errors) console.log("console: " + e);
check(errors.length === 0, "no console errors");
process.exit(failed ? 1 : 0);

// Writing on a page, in a real browser against a running inkwell (INKWELL_URL, as ui-smoke.mjs):
// text, highlight, pen, signature, a form's fields, undo and redo; what is delivered is checked in
// the PDF itself (its text read by Ghostscript, its picture looked at).
import { chromium } from "playwright-core";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { chromiumPath } from "./chromium.mjs";

const base = process.env.INKWELL_URL || "http://127.0.0.1:8631";
const shots = new URL("./shots/", import.meta.url).pathname;
mkdirSync(shots, { recursive: true });

// A one-page form: a text field, one with a value, a tick box, two radio buttons, a list.
const formPdf = shots + "form.pdf";
{
  const look = (s) => `<</Type/XObject/Subtype/Form/BBox[0 0 16 16]/Resources<<>>/Length ${s.length}>>stream\n${s}\nendstream`;
  const w = (rest) => `<</Type/Annot/Subtype/Widget/F 4/P 3 0 R ${rest}>>`;
  const c = "BT /F 18 Tf 60 780 Td (Application form) Tj ET";
  const o = [
    "<</Type/Catalog/Pages 2 0 R/AcroForm<</Fields[6 0 R 7 0 R 8 0 R 9 0 R 12 0 R]/DR<</Font<</F 5 0 R>>>>/DA(/F 12 Tf 0 g)>>>>",
    "<</Type/Pages/Count 1/Kids[3 0 R]>>",
    "<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Resources<</Font<</F 5 0 R>>>>/Contents 4 0 R/Annots[6 0 R 7 0 R 8 0 R 10 0 R 11 0 R 12 0 R]>>",
    `<</Length ${c.length}>>stream\n${c}\nendstream`,
    "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>",
    w("/FT/Tx/T(name)/TU(Your name)/DA(/F 12 Tf 0 g)/Rect[60 700 300 722]"),
    w("/FT/Tx/T(city)/TU(City)/V(Oldtown)/DA(/F 12 Tf 0 g)/Rect[60 660 300 682]/AP<</N 15 0 R>>"),
    w("/FT/Btn/T(agree)/TU(I agree)/AS/Off/Rect[60 620 76 636]/AP<</N<</Off 13 0 R/Yes 14 0 R>>>>"),
    "<</FT/Btn/Ff 32768/T(kind)/Kids[10 0 R 11 0 R]>>",
    w("/Parent 9 0 R/TU(First)/AS/a/Rect[60 580 76 596]/AP<</N<</Off 13 0 R/a 14 0 R>>>>"),
    w("/Parent 9 0 R/TU(Second)/AS/Off/Rect[100 580 116 596]/AP<</N<</Off 13 0 R/b 14 0 R>>>>"),
    w("/FT/Ch/Ff 131072/T(size)/TU(Size)/Opt[(Small)(Large)]/DA(/F 12 Tf 0 g)/Rect[60 540 200 562]"),
    look("0.5 0.5 15 15 re S"),
    look("0.5 0.5 15 15 re S 4 4 8 8 re f"),
    "<</Type/XObject/Subtype/Form/BBox[0 0 240 22]/Resources<</Font<</F 5 0 R>>>>/Length 34>>stream\nBT /F 12 Tf 2 6 Td (Oldtown) Tj ET\nendstream",
  ];
  let s = "%PDF-1.6\n";
  const at = o.map((x, i) => { const p = s.length; s += `${i + 1} 0 obj\n${x}\nendobj\n`; return p; });
  const x = s.length;
  s += `xref\n0 ${o.length + 1}\n0000000000 65535 f \n` + at.map((p) => String(p).padStart(10, "0") + " 00000 n \n").join("") + `trailer<</Size ${o.length + 1}/Root 1 0 R>>\nstartxref\n${x}\n%%EOF\n`;
  writeFileSync(formPdf, s, "latin1");
}

const browser = await chromium.launch({ executablePath: chromiumPath() });
const errors = [];
let failed = false;
const check = (cond, what) => {
  console.log((cond ? "ok   " : "FAIL ") + what);
  if (!cond) failed = true;
};
async function until(what, cond, ms = 15000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await cond();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: "en-GB" });
const page = await ctx.newPage();
page.setDefaultTimeout(60000);
// Paperless is not running here (ui-smoke.mjs brings its own)
page.on("console", (m) => m.type() === "error" && !m.location().url.includes("/paperless/") && errors.push(m.text()));
page.on("pageerror", (e) => errors.push(e.message));
const tid = (x) => page.locator(`[data-testid=${x}]`);

try {
  await page.goto(base + "/scan");
  await page.setInputFiles(".main input[type=file]", formPdf);
  // From the page itself: the browser may drop the big answer before the test reads it.
  const doc = await until("the form came in", () => page.evaluate(() => document.querySelector(".stage img") && localStorage.getItem("iw_scan_doc")));
  const info = async () => (await (await page.request.get(`${base}/api/docs/${doc}`)).json()).pages[0];
  const saved = async () => {
    const f = (await info()).file;
    await tid("note-done").click();
    await until("the notes saved", async () => (await info()).file !== f && !(await tid("note-area").count()));
  };
  // What is delivered: its text, and a picture of it.
  const delivered = async (name) => {
    const f = `${shots}${name}`;
    writeFileSync(f + ".pdf", await (await page.request.get(`${base}/api/docs/${doc}/file?format=pdf`)).body());
    const text = execFileSync("gs", ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=txtwrite", "-o", "-", f + ".pdf"]).toString();
    execFileSync("gs", ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=png16m", "-r72", "-o", f + ".png", f + ".pdf"]);
    return text;
  };
  // Mean colour of a part of a picture (a URL or a data URL).
  const mean = (url, r) => page.evaluate(async ([url, r]) => {
    const i = new Image();
    i.src = url;
    await i.decode();
    const c = document.createElement("canvas");
    [c.width, c.height] = [i.width, i.height];
    const g = c.getContext("2d");
    g.drawImage(i, 0, 0);
    const d = g.getImageData(r[0] * i.width, r[1] * i.height, Math.max(1, r[2] * i.width), Math.max(1, r[3] * i.height)).data;
    const s = [0, 0, 0];
    for (let k = 0; k < d.length; k += 4) for (let j = 0; j < 3; j++) s[j] += d[k + j];
    return s.map((v) => Math.round((v * 4) / d.length));
  }, [url, r]);
  const png = (name) => "data:image/png;base64," + readFileSync(`${shots}${name}.png`).toString("base64");

  // The form.
  await tid("page-note").click();
  await page.waitForSelector("[data-testid=field-text]");
  check((await tid("field-text").count()) === 2 && (await tid("field-check").count()) === 3 && (await tid("field-choice").count()) === 1, "form: its fields are there to fill");
  await page.getByLabel("Your name").fill("Zoë Ñandú");
  await page.getByLabel("City").fill("Newville");
  await page.getByLabel("I agree").click();
  await page.getByLabel("Second").click();
  check((await page.getByLabel("First").getAttribute("aria-checked")) === "false", "form: a radio button unticks its other");
  await page.getByLabel("Size", { exact: true }).selectOption("Large");
  await page.screenshot({ path: shots + "desktop-en-form.png" });
  await saved();
  let text = await delivered("form-filled");
  check(/Zoë Ñandú/.test(text) && /Newville/.test(text) && /Large/.test(text) && /Application form/.test(text), "form: the values are text in the PDF");
  check((await mean(png("form-filled"), [102 / 595, 1 - 594 / 842, 12 / 595, 12 / 842]))[0] < 200, "form: the second radio button is ticked");
  check((await mean(png("form-filled"), [64 / 595, 1 - 592 / 842, 8 / 595, 8 / 842]))[0] > 240, "form: the first is not any more");

  // Undo takes all of it back, redo brings it again.
  await tid("page-undo").click();
  await until("undone", async () => { const p = await info(); return !p.edit.notes?.length && p.redo; });
  check(!/Newville/.test(await delivered("form-undone")), "undo: the form is empty again");
  await page.keyboard.press("Control+Shift+z");
  await until("redone", async () => (await info()).edit.notes?.length === 6 && !(await info()).redo);
  check(true, "redo: the values are back");

  // Text, highlight, pen.
  await until("the page idle", async () => await tid("page-note").isEnabled());
  await tid("page-note").click();
  await tid("note-text").click();
  const area = await tid("note-area").boundingBox();
  const px = (x, y) => [area.x + area.width * x, area.y + area.height * y];
  await page.mouse.click(...px(0.3, 0.64)); // clear of the signature, which lands in the middle
  await page.keyboard.type("Hello there");
  await page.keyboard.press("Enter");
  await page.keyboard.type("line two");
  await page.keyboard.press("Escape");
  await tid("note-size").selectOption("24");
  await tid("note-highlight").click();
  await page.mouse.move(...px(0.1, 0.06));
  await page.mouse.down();
  await page.mouse.move(...px(0.5, 0.085), { steps: 4 });
  await page.mouse.up();
  await tid("note-pen").click();
  await page.mouse.move(...px(0.2, 0.8));
  await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(...px(0.2 + i * 0.03, 0.8 + Math.sin(i) * 0.03));
  await page.mouse.up();
  // Move the text: dragged by its middle, 10 % to the right.
  await tid("note-select").click();
  const t0 = await page.locator("[data-testid=note][data-kind=text]:not(.filled)").boundingBox();
  await page.mouse.move(t0.x + t0.width / 2, t0.y + t0.height / 2);
  await page.mouse.down();
  await page.mouse.move(t0.x + t0.width / 2 + area.width * 0.1, t0.y + t0.height / 2, { steps: 5 });
  await page.mouse.up();
  const t1 = await page.locator("[data-testid=note][data-kind=text]:not(.filled)").boundingBox();
  check(Math.abs(t1.x - t0.x - area.width * 0.1) < 3, "text: moved by dragging");

  // A signature, drawn.
  await tid("note-sign").click();
  const pad = await tid("sign-pad").boundingBox();
  await page.mouse.move(pad.x + 60, pad.y + 60);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(pad.x + 60 + i * 30, pad.y + 60 + (i % 2) * 70, { steps: 3 });
  await page.mouse.up();
  await page.screenshot({ path: shots + "desktop-en-sign.png" });
  await tid("sign-use").click();
  await page.waitForSelector("[data-testid=note][data-kind=image] img");
  const g0 = await page.locator("[data-kind=image]").boundingBox();
  const grip = await tid("note-grip").boundingBox();
  await page.mouse.move(grip.x + grip.width / 2, grip.y + grip.height / 2);
  await page.mouse.down();
  await page.mouse.move(grip.x + grip.width / 2 + g0.width * 0.5, grip.y + grip.height / 2, { steps: 4 });
  await page.mouse.up();
  const g1 = await page.locator("[data-kind=image]").boundingBox();
  check(Math.abs(g1.width / g0.width - 1.5) < 0.05 && Math.abs(g1.width / g1.height - g0.width / g0.height) < 0.05, `signature: made larger, its shape kept (${(g1.width / g0.width).toFixed(2)}×)`);
  await page.waitForTimeout(200);
  await page.screenshot({ path: shots + "desktop-en-notes.png" });
  await saved();
  const p = await info();
  check(p.pdf && p.edit.notes.length === 10, `notes: all kept (${p.edit.notes.map((x) => x.kind)})`);
  text = await delivered("notes");
  check(/Hello there/.test(text) && /line two/.test(text), "text: is text in the PDF");
  const yellow = await mean(png("notes"), [0.35, 0.065, 0.1, 0.01]);
  check(yellow[0] > 240 && yellow[2] < 140, `highlight: tints the page (${yellow})`);
  // The page's picture (screen, thumbnails) shows the same.
  const shown = `/api/docs/${doc}/pages/0?v=${p.file}`;
  const yellow2 = await mean(shown, [0.35, 0.065, 0.1, 0.01]);
  check(yellow2.every((v, i) => Math.abs(v - yellow[i]) < 12), `highlight: the same in the page's picture (${yellow2})`);
  const tb = p.edit.notes.find((x) => x.kind === "text" && !x.field).r;
  const [a, b] = [await mean(png("notes"), tb), await mean(shown, tb)];
  check(a[0] < 245 && Math.abs(a[0] - b[0]) < 12, `text: in its box in both (${a[0]}, ${b[0]})`);
  await page.waitForTimeout(500);
  await page.screenshot({ path: shots + "desktop-en-notes-saved.png" });

  // Turned with the page, and still changeable; then a cut leaves the PDF a PDF.
  await page.click("[aria-label='Turn right']");
  await until("turned", async () => (await info()).edit.turn === 1);
  check((await info()).edit.notes.every((x) => x.turn === 1), "turn: the notes turn with the page");
  await until("the page idle", async () => await tid("page-note").isEnabled());
  await tid("page-note").click();
  await tid("note-select").click();
  await page.locator("[data-kind=text]:not(.filled)").dblclick();
  await page.waitForSelector("[data-testid=note-input]", { timeout: 3000 });
  await page.keyboard.type("!");
  await page.keyboard.press("Escape");
  await page.screenshot({ path: shots + "desktop-en-notes-turned.png" });
  // Leaving for another document keeps what was written.
  const f = (await info()).file;
  await page.click(".tabs .tab.new");
  await until("kept on leaving", async () => (await info()).file !== f);
  check(/line two!/.test(await delivered("notes-turned")), "leaving the page keeps what was written");

  // A scan too, on a phone in Spanish: the kept signature.
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "es-ES", hasTouch: true });
  const pp = await phone.newPage();
  pp.on("pageerror", (e) => errors.push(`phone: ${e.message}`));
  await pp.goto(base + "/scan");
  const shot = shots + "notes.png";
  await pp.setInputFiles(".main input[type=file]", shot);
  const d2 = await until("the picture came in", () => pp.evaluate(() => document.querySelector(".stage img") && localStorage.getItem("iw_scan_doc")));
  await pp.locator("[data-testid=page-note]").tap();
  await pp.locator("[data-testid=note-text]").tap();
  const ar = await pp.locator("[data-testid=note-area]").boundingBox();
  await pp.touchscreen.tap(ar.x + ar.width * 0.4, ar.y + ar.height * 0.6);
  await pp.waitForSelector("[data-testid=note-input]");
  await pp.keyboard.type("Señal €5");
  await pp.screenshot({ path: shots + "phone-es-notes.png" });
  await pp.locator("[data-testid=note-done]").tap();
  const q = await until("the scan's note saved", async () => { const p = (await (await pp.request.get(`${base}/api/docs/${d2}`)).json()).pages[0]; return p.edit.notes?.length && p; });
  check(q.edit.notes[0].text === "Señal €5" && q.color, "phone: text on a picture");
  await phone.close();
} catch (e) {
  failed = true;
  console.log("FAIL " + e.message);
  await page.screenshot({ path: shots + "notes-failed.png" });
}
await browser.close();
for (const e of errors) console.log("console: " + e);
process.exit(failed || errors.length ? 1 : 0);

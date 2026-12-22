//! Scanning from the web app. Each scan adds a page to a *document* the person builds page by
//! page (kept under the spool, `scans/<doc>/`, for [`KEEP_DOCS`]); the document is then
//! downloaded (PDF, searchable when the config names an OCR program, or one JPEG per page),
//! printed (a copy), or sent on.
//!
//! - `POST /api/scan` `{doc?, color, dpi, kind, cleanup?}` starts a scan: `202 {scan, doc}`.
//! - `GET /api/scan/{scan}`: its state; `GET /api/scan/{scan}/live.jpg`: the page so far, small;
//!   `DELETE /api/scan/{scan}`: cancel.
//! - `GET|DELETE /api/docs/{doc}`, `GET|DELETE /api/docs/{doc}/pages/{n}` (`?w=` for a smaller
//!   picture), `POST /api/docs/{doc}/order` `[old indices in the new order]`,
//!   `GET /api/docs/{doc}/file?format=pdf|jpg&ocr=1&page=n`, `POST /api/docs/{doc}/print?choices`,
//!   `POST /api/docs/{doc}/pages/{n}/edit` `{white?, edges?, auto?, turn?: quarter turns clockwise
//!   to add, cut?: [x, y, w, h] (0–1 of the page before the cut; [0, 0, 1, 1] removes it)}`
//!   (`GET …/pages/{n}?base=1`: the page before the cut, to draw a new one on; `?v=<file>`
//!   names the picture: the page's, its base or its raw scan). Each page lists what its
//!   cleanup steps found (`found`: the paper's tint, the glass frame at each edge, the cut-out).
//! - Several documents: `GET /api/docs` (this person's), `POST /api/docs` `{name?}`,
//!   `PATCH /api/docs/{doc}` `{name}`, `POST /api/docs/{doc}/move` `{pages: [n…], to?: doc, at?: n}`
//!   (to a new document when `to` is left out; a document left empty is removed).
//!
//! Each page keeps the scan as the glass gave it (`raw`) and its [`Edit`]: the cleanup steps,
//! the cut-out, the turn and a hand cut are applied again from it on every change, so any of
//! them can be undone. A document belongs to the browser (or signed-in user) that started it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Json;
use axum::extract::{ConnectInfo, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use inkwell_scan::{Cleanup, Frame, Settings, Sink, Transfer};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::web::{Web, Who, err};

/// Documents untouched this long are removed.
pub const KEEP_DOCS: Duration = Duration::from_secs(24 * 3600);
/// The live picture's width at most.
const LIVE_WIDTH: u32 = 1100;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    /// The page as delivered (PDF, print, send).
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub dpi: u32,
    /// The scan as the glass gave it, edited again from; none on pages from before (then the
    /// first edit takes `file` as it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// The page before the hand cut, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The turned page before the cut without its notes, when it has some (the editor draws
    /// them on it while they are being changed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare: Option<String>,
    #[serde(default)]
    pub edit: Edit,
    /// What the edit's cleanup steps found on the raw scan.
    #[serde(default)]
    pub found: Found,
    /// A page from a PDF: where in it (it is delivered as that PDF page; `raw` is a picture of it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<crate::web_pdf::PdfSrc>,
    /// The edits before this one, oldest first, and the ones undone (the next to redo last).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub past: Vec<Edit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<Edit>,
}

/// The edits kept to undo, per page.
const MAX_PAST: usize = 30;

impl Page {
    /// Whether it is delivered as its picture: a scan, or a PDF page with boxes over it (they
    /// are in the picture, and nothing under them).
    pub(crate) fn is_picture(&self) -> bool {
        self.pdf.is_none() || !self.edit.marks.is_empty()
    }

    /// Its picture files.
    pub(crate) fn pictures(&self) -> impl Iterator<Item = &String> {
        [Some(&self.file), self.base.as_ref(), self.bare.as_ref(), self.raw.as_ref()].into_iter().flatten()
    }
}

/// What the cleanup steps found and did, shown next to their switches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// The paper's colour as scanned, per channel, made white; none when the step is off or
    /// found no paper (a photo, a dark page: then nothing is changed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub white: Option<Vec<u8>>,
    /// The glass frame found at each edge, mm at most (top, right, bottom, left): only the
    /// dark run joined to the edge is whitened there. None when the step is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edges_mm: Option<[f32; 4]>,
    /// Smart edges: `page` (a full page, left whole), `item` (one item cut out), `items`
    /// (several, the page left whole). None when the step is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<String>,
    /// The item cut out: width and height, mm, and how far it was straightened, degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_mm: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<f32>,
}

/// A box painted over the page: black (black-out: what is under it is gone from every
/// download) or white (white-out).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ink {
    Black,
    White,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub ink: Ink,
    /// Left, top, width, height as parts (0–1) of the turned page, before the cut (as the cut).
    pub r: [f64; 4],
}

/// At most this many boxes on a page.
const MAX_MARKS: usize = 200;

/// What is done to the raw scan, in this order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Edit {
    /// The paper's tint to white.
    #[serde(default)]
    pub white: bool,
    /// The dark bands at the glass edges to white.
    #[serde(default)]
    pub edges: bool,
    /// Smart edges: an item on the glass cut out (and straightened).
    #[serde(default)]
    pub auto: bool,
    /// Quarter turns clockwise.
    #[serde(default)]
    pub turn: u8,
    /// The hand cut: left, top, width, height as parts (0–1) of the turned page.
    #[serde(default)]
    pub cut: Option<[f64; 4]>,
    /// Boxes painted over the turned page (before the cut).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Mark>,
    /// What was written, drawn and filled in on the turned page (before the cut), over the boxes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<crate::web_notes::Note>,
}

impl Edit {
    fn from_cleanup(c: Cleanup) -> Self {
        Self { white: c.white, edges: c.edges, auto: c.crop, ..Default::default() }
    }

    /// Turns by `q` quarters clockwise; the cut turns with the page.
    pub(crate) fn turned(mut self, q: u8) -> Self {
        let quarter = |[x, y, w, h]: [f64; 4]| [1.0 - (y + h), x, h, w];
        for _ in 0..q % 4 {
            self.cut = self.cut.map(quarter);
            for m in &mut self.marks {
                m.r = quarter(m.r);
            }
            for n in &mut self.notes {
                n.r = quarter(n.r);
                n.turn = (n.turn + 1) % 4;
            }
        }
        self.turn = (self.turn + q) % 4;
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Doc {
    pub device: Option<String>,
    pub user: Option<String>,
    pub created: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub pages: Vec<Page>,
}

impl Doc {
    pub(crate) fn owned_by(&self, who: &Who) -> bool {
        who.admin || (self.device.is_some() && self.device == who.device) || (self.user.is_some() && self.user == who.user)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum ScanState {
    Scanning,
    Done { page: usize },
    Failed { error: String },
    Canceled,
}

/// The page so far, for the live picture.
#[derive(Default)]
struct LiveImage {
    frame: Option<Frame>,
    data: Vec<u8>,
}

impl Sink for LiveImage {
    fn frame(&mut self, f: Frame) {
        self.frame = Some(f);
        self.data.clear();
        self.data.reserve(f.bytes_per_line() * f.height as usize);
    }
    fn lines(&mut self, d: &[u8]) {
        self.data.extend_from_slice(d);
    }
}

/// A sink that shares the page with the live-picture readers.
struct Shared<'a>(&'a Mutex<LiveImage>);

impl Sink for Shared<'_> {
    fn frame(&mut self, f: Frame) {
        self.0.lock().unwrap().frame(f);
    }
    fn lines(&mut self, d: &[u8]) {
        self.0.lock().unwrap().lines(d);
    }
}

struct Active {
    id: u64,
    doc: String,
    owner: Who,
    cancel: AtomicBool,
    live: Mutex<LiveImage>,
    state: Mutex<ScanState>,
}

pub struct Scans {
    pub(crate) dir: PathBuf,
    /// Held while a `doc.json` is read, changed and written back (a scan ending, an edit, a
    /// move between documents…), so no change is lost to another made meanwhile.
    meta: Mutex<()>,
    next: AtomicU64,
    /// The scan running or last run (one scanner).
    active: Mutex<Option<Arc<Active>>>,
}

impl Scans {
    pub fn new(spool_dir: &Path) -> Self {
        Self { dir: spool_dir.join("scans"), meta: Mutex::new(()), next: AtomicU64::new(1), active: Mutex::new(None) }
    }

    /// Held around every read-change-write of a document's `doc.json`.
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.meta.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn doc_dir(&self, doc: &str) -> Option<PathBuf> {
        (doc.len() == 24 && doc.bytes().all(|b| b.is_ascii_hexdigit())).then(|| self.dir.join(doc))
    }

    pub(crate) fn load(&self, doc: &str) -> Option<Doc> {
        let d = self.doc_dir(doc)?;
        serde_json::from_slice(&std::fs::read(d.join("doc.json")).ok()?).ok()
    }

    pub(crate) fn save(&self, doc: &str, meta: &Doc) -> std::io::Result<()> {
        let d = self.doc_dir(doc).ok_or_else(|| std::io::Error::other("bad document id"))?;
        std::fs::create_dir_all(&d)?;
        let tmp = d.join("doc.json.part");
        std::fs::write(&tmp, serde_json::to_vec(meta).unwrap())?;
        std::fs::rename(tmp, d.join("doc.json"))
    }

    /// Removes documents untouched for [`KEEP_DOCS`].
    pub(crate) fn sweep(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > KEEP_DOCS);
            if old {
                tracing::info!(doc = %e.file_name().to_string_lossy(), "scan document expired");
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// 24 hex digits from the system's random source.
pub fn new_id() -> String {
    let mut b = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, &mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Nearest-neighbour downscale to at most `max_w` wide.
pub(crate) fn shrink(f: Frame, data: &[u8], max_w: u32) -> (Frame, Vec<u8>) {
    if f.width <= max_w || f.width == 0 {
        return (f, data.to_vec());
    }
    let scale = max_w as f64 / f.width as f64;
    let rows_have = data.len() / f.bytes_per_line().max(1);
    let (w, h) = (max_w, ((rows_have as f64 * scale).floor() as u32).max(1));
    let ch = f.channels as usize;
    let mut out = Vec::with_capacity(w as usize * h as usize * ch);
    for y in 0..h {
        let sy = ((y as f64 / scale) as usize).min(rows_have.saturating_sub(1));
        let row = &data[sy * f.bytes_per_line()..(sy + 1) * f.bytes_per_line()];
        for x in 0..w {
            let sx = ((x as f64 / scale) as usize).min(f.width as usize - 1);
            out.extend_from_slice(&row[sx * ch..sx * ch + ch]);
        }
    }
    (Frame { width: w, height: h, channels: f.channels }, out)
}

type St = State<Arc<Web>>;
type Peer = ConnectInfo<std::net::SocketAddr>;

macro_rules! who {
    ($w:expr, $peer:expr, $h:expr) => {
        match $w.who($peer, &$h) {
            Ok(who) => who,
            Err(r) => return r,
        }
    };
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRequest {
    #[serde(default)]
    doc: Option<String>,
    /// `color` or `gray`.
    color: String,
    dpi: u32,
    /// `document` (cleaned up and cut to the item) or `photo` (as scanned).
    kind: String,
    /// Overrides the kind's cleanup.
    #[serde(default)]
    cleanup: Option<bool>,
    /// Each cleanup step on its own (over `kind` and `cleanup`): white paper, glass edges, cut out.
    #[serde(default)]
    white: Option<bool>,
    #[serde(default)]
    edges: Option<bool>,
    #[serde(default)]
    crop: Option<bool>,
    /// `glass` (default), `a4` or `letter`: the part of the glass scanned, from its corner.
    #[serde(default)]
    area: Option<String>,
}

/// A paper size's region in 1/300 inch, from the glass corner.
fn area_region(area: Option<&str>, max: (u32, u32)) -> Result<(u32, u32, u32, u32), String> {
    let (w, h) = match area.unwrap_or("glass") {
        "glass" => max,
        "a4" => (2480, 3508),
        "letter" => (2550, 3300),
        a => return Err(format!("area: {a:?} is not glass, a4 or letter")),
    };
    Ok((0, 0, w.min(max.0), h.min(max.1)))
}

async fn start_scan(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, Json(r): Json<ScanRequest>) -> Response {
    let who = who!(w, peer, h);
    let Some(scanner) = w.scanner.clone() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "the scanner is not available");
    };
    let color = match r.color.as_str() {
        "color" => inkwell_ledm::ScanColor::Color8,
        "gray" => inkwell_ledm::ScanColor::Gray8,
        c => return err(StatusCode::BAD_REQUEST, format!("color: {c:?} is not color or gray")),
    };
    let mut cleanup = match (r.kind.as_str(), r.cleanup) {
        (_, Some(false)) => Cleanup::OFF,
        ("document", _) | ("photo", Some(true)) => Cleanup::DOCUMENT,
        ("photo", _) => Cleanup::OFF,
        (k, _) => return err(StatusCode::BAD_REQUEST, format!("kind: {k:?} is not document or photo")),
    };
    cleanup.white = r.white.unwrap_or(cleanup.white);
    cleanup.edges = r.edges.unwrap_or(cleanup.edges);
    cleanup.crop = r.crop.unwrap_or(cleanup.crop);
    let region = match area_region(r.area.as_deref(), scanner.caps.max_size) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    // The glass is read as it is; the cleanup is the page's first edit (so it can be undone).
    let edit = Edit::from_cleanup(cleanup);
    let settings = Settings { color, resolution: r.dpi, region, transfer: Transfer::Raw, cleanup: Cleanup::OFF };
    if let Err(e) = scanner.check(&settings) {
        return err(StatusCode::BAD_REQUEST, e.to_string());
    }
    let scans = &w.scans;
    // The document: the one named (if it is this person's) or a new one.
    let doc = match &r.doc {
        Some(d) => match scans.load(d) {
            Some(meta) if meta.owned_by(&who) => d.clone(),
            Some(_) => return err(StatusCode::FORBIDDEN, "this document is someone else's"),
            None => return err(StatusCode::NOT_FOUND, "no such document (documents are kept for a day)"),
        },
        None => {
            scans.sweep();
            let d = new_id();
            let meta = Doc { device: who.device.clone(), user: who.user.clone(), created: inkwell_ipp::now(), ..Default::default() };
            if let Err(e) = scans.save(&d, &meta) {
                return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            d
        }
    };
    let active = {
        let mut cur = scans.active.lock().unwrap();
        if scanner.is_busy() || cur.as_ref().is_some_and(|a| matches!(*a.state.lock().unwrap(), ScanState::Scanning)) {
            return err(StatusCode::CONFLICT, "the scanner is busy; try again when it is done");
        }
        let a = Arc::new(Active {
            id: scans.next.fetch_add(1, Ordering::Relaxed),
            doc: doc.clone(),
            owner: who,
            cancel: AtomicBool::new(false),
            live: Mutex::new(LiveImage::default()),
            state: Mutex::new(ScanState::Scanning),
        });
        *cur = Some(a.clone());
        a
    };
    let w2 = w.clone();
    let a2 = active.clone();
    std::thread::Builder::new()
        .name("web-scan".into())
        .spawn(move || {
            let end = run_scan(&w2, &scanner, &settings, edit, &a2);
            tracing::info!(scan = a2.id, doc = %a2.doc, state = ?end, "web scan ended");
            *a2.state.lock().unwrap() = end;
        })
        .map(|_| (StatusCode::ACCEPTED, Json(json!({ "scan": active.id, "doc": doc }))).into_response())
        .unwrap_or_else(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

fn run_scan(w: &Web, scanner: &inkwell_scan::Scanner, s: &Settings, edit: Edit, a: &Active) -> ScanState {
    let mut page = LiveImage::default();
    // The live picture is cleaned as the page will be.
    let mut live = LiveClean { inner: Shared(&a.live), cleaner: None, opts: Cleanup { white: edit.white, edges: edit.edges, crop: false }, dpi: s.resolution };
    let r = scanner.scan_live(s, &|| a.cancel.load(Ordering::SeqCst), &mut page, Some(&mut live));
    let frame = match r {
        Ok(f) => f,
        Err(inkwell_scan::Error::Canceled) => return ScanState::Canceled,
        Err(e) => return ScanState::Failed { error: e.to_string() },
    };
    let scans = &w.scans;
    let Some(dir) = scans.doc_dir(&a.doc) else { return ScanState::Failed { error: "bad document".into() } };
    let made = (|| -> Result<Page, String> {
        let raw = inkwell_escl::encode_jpeg(&page.data, frame, s.resolution)?;
        let (f, px, base, found) = render(frame, page.data, s.resolution, &edit)?;
        // The finished page replaces the live one (it may be cut to the item).
        {
            let mut l = a.live.lock().unwrap();
            l.frame = Some(f);
            l.data = px.clone();
        }
        let stem = format!("p{}", &new_id()[..12]);
        let raw_file = format!("{stem}.raw.jpg");
        std::fs::write(dir.join(&raw_file), &raw).map_err(|e| e.to_string())?;
        let mut p = write_page(&dir, &stem, f, &px, base, s.resolution)?;
        p.raw = Some(raw_file);
        p.edit = edit;
        p.found = found;
        Ok(p)
    })();
    let new_page = match made {
        Ok(p) => p,
        Err(error) => return ScanState::Failed { error },
    };
    let _g = scans.lock();
    let Some(mut meta) = scans.load(&a.doc) else {
        // The document went (deleted, or its pages moved away) while the glass was read.
        let _ = std::fs::remove_dir_all(&dir);
        return ScanState::Failed { error: "the document was removed during the scan".into() };
    };
    meta.pages.push(new_page);
    if let Err(e) = scans.save(&a.doc, &meta) {
        return ScanState::Failed { error: e.to_string() };
    }
    ScanState::Done { page: meta.pages.len() - 1 }
}

/// Cleans the live picture on its way (the cleanup measures the first inch, then streams).
struct LiveClean<'a> {
    inner: Shared<'a>,
    cleaner: Option<inkwell_scan::clean::Cleaner>,
    opts: Cleanup,
    dpi: u32,
}

impl Sink for LiveClean<'_> {
    fn frame(&mut self, f: Frame) {
        self.cleaner = self.opts.any().then(|| inkwell_scan::clean::Cleaner::new(f.width, f.height, f.channels, self.dpi, self.opts));
        self.inner.frame(f);
    }
    fn lines(&mut self, d: &[u8]) {
        let inner = &mut self.inner;
        match &mut self.cleaner {
            Some(c) => c.push(d, &mut |b| inner.lines(b)),
            None => inner.lines(d),
        }
    }
}

/// A picture: its frame and pixels.
pub(crate) type Picture = (Frame, Vec<u8>);

/// The page an edit makes of the raw scan: cleanup, cut-out, turn, then the hand cut. Returns
/// the page and, when there is a hand cut, the page before it.
pub(crate) fn render(f: Frame, px: Vec<u8>, dpi: u32, e: &Edit) -> Result<(Frame, Vec<u8>, Option<Picture>, Found), String> {
    render_with(f, px, dpi, e, &|f, d| Ok((f, d)))
}

/// [`render`], with `notes` drawing the edit's notes on the turned page.
fn render_with(
    f: Frame,
    px: Vec<u8>,
    dpi: u32,
    e: &Edit,
    notes: &dyn Fn(Frame, Vec<u8>) -> Result<Picture, String>,
) -> Result<(Frame, Vec<u8>, Option<Picture>, Found), String> {
    let (mut f, mut d) = (f, px);
    let mut found = Found::default();
    let mm = |px: usize| (px as f32 * 25.4 / dpi.max(1) as f32 * 10.0).round() / 10.0;
    let opts = Cleanup { white: e.white, edges: e.edges, crop: false };
    if opts.any() {
        let mut c = inkwell_scan::clean::Cleaner::new(f.width, f.height, f.channels, dpi, opts);
        let mut out = Vec::with_capacity(d.len());
        c.push(&d, &mut |b| out.extend_from_slice(b));
        c.finish(&mut |b| out.extend_from_slice(b));
        d = out;
        if let Some(cal) = c.calibration() {
            found.white = cal.white.clone().filter(|_| e.white);
            found.edges_mm = e.edges.then(|| [mm(cal.top), mm(cal.right), mm(cal.bottom), mm(cal.left)]);
        }
    }
    if e.auto {
        let (f2, d2, layout) = inkwell_scan::layout::smart_edges(d, f, dpi);
        tracing::debug!(?layout, "smart edges");
        found.auto = Some(
            match &layout {
                inkwell_scan::layout::Layout::Items(v) if v.len() == 1 => {
                    let r = &v[0];
                    found.item_mm = Some([mm((r.a1 - r.a0).abs() as usize), mm((r.b1 - r.b0).abs() as usize)]);
                    found.angle = Some((r.angle.to_degrees() * 10.0).round() / 10.0);
                    "item"
                }
                inkwell_scan::layout::Layout::Items(_) => "items",
                inkwell_scan::layout::Layout::Page => "page",
            }
            .into(),
        );
        (f, d) = (f2, d2);
    }
    if !e.turn.is_multiple_of(4) {
        (f, d) = crop_turn(f, &d, (0, 0, f.width, f.height), e.turn);
    }
    paint(f, &mut d, &e.marks);
    if !e.notes.is_empty() {
        (f, d) = notes(f, d)?;
    }
    match e.cut {
        Some(c) => {
            let r = crop_rect(c, f.width, f.height)?;
            let (cf, cd) = crop_turn(f, &d, r, 0);
            Ok((cf, cd, Some((f, d)), found))
        }
        None => Ok((f, d, None, found)),
    }
}

/// Paints the boxes over the page, every channel (black 0, white 255).
fn paint(f: Frame, px: &mut [u8], marks: &[Mark]) {
    let (w, h, c) = (f64::from(f.width), f64::from(f.height), f.channels as usize);
    let line = f.bytes_per_line();
    for m in marks {
        let [x, y, mw, mh] = m.r;
        // Outward to whole pixels: nothing half-covered is left.
        let x0 = ((x * w).floor().max(0.0) as usize).min(f.width as usize);
        let y0 = ((y * h).floor().max(0.0) as usize).min(f.height as usize);
        let x1 = (((x + mw) * w).ceil().max(0.0) as usize).min(f.width as usize);
        let y1 = (((y + mh) * h).ceil().max(0.0) as usize).min(f.height as usize);
        let v = if m.ink == Ink::Black { 0 } else { 255 };
        for row in y0..y1 {
            px[row * line + x0 * c..row * line + x1 * c].fill(v);
        }
    }
}

/// Writes a rendered page (and its uncut base) as `{stem}.jpg` (`{stem}.base.jpg`).
fn write_page(dir: &Path, stem: &str, f: Frame, px: &[u8], base: Option<Picture>, dpi: u32) -> Result<Page, String> {
    let file = format!("{stem}.jpg");
    std::fs::write(dir.join(&file), inkwell_escl::encode_jpeg(px, f, dpi)?).map_err(|e| e.to_string())?;
    let base = match base {
        Some((bf, bd)) => {
            let b = format!("{stem}.base.jpg");
            std::fs::write(dir.join(&b), inkwell_escl::encode_jpeg(&bd, bf, dpi)?).map_err(|e| e.to_string())?;
            Some(b)
        }
        None => None,
    };
    Ok(Page { file, width: f.width, height: f.height, channels: f.channels, dpi, base, ..Default::default() })
}

fn active(w: &Web, id: u64, who: &Who) -> Result<Arc<Active>, Response> {
    let cur = w.scans.active.lock().unwrap();
    match cur.as_ref() {
        Some(a) if a.id == id && (a.owner.admin || a.owner.device == who.device && who.device.is_some() || a.owner.user == who.user && who.user.is_some()) => {
            Ok(a.clone())
        }
        Some(a) if a.id == id => Err(err(StatusCode::FORBIDDEN, "this scan is someone else's")),
        _ => Err(err(StatusCode::NOT_FOUND, "no such scan")),
    }
}

async fn scan_state(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<u64>) -> Response {
    let who = who!(w, peer, h);
    let a = match active(&w, id, &who) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let state = a.state.lock().unwrap().clone();
    let (frame, lines) = {
        let l = a.live.lock().unwrap();
        (l.frame, l.frame.map(|f| l.data.len() / f.bytes_per_line().max(1)).unwrap_or(0))
    };
    let mut v = serde_json::to_value(&state).unwrap();
    v["doc"] = a.doc.clone().into();
    v["lines"] = lines.into();
    v["height"] = frame.map(|f| f.height).into();
    v["width"] = frame.map(|f| f.width).into();
    Json(v).into_response()
}

fn jpeg_response(jpeg: Vec<u8>, cache: &'static str) -> Response {
    let mut r = jpeg.into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    r
}

async fn scan_live(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<u64>) -> Response {
    let who = who!(w, peer, h);
    let a = match active(&w, id, &who) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let r = tokio::task::spawn_blocking(move || {
        let (frame, data) = {
            let l = a.live.lock().unwrap();
            let Some(f) = l.frame else { return Err("nothing scanned yet".to_string()) };
            let rows = l.data.len() / f.bytes_per_line().max(1);
            if rows == 0 {
                return Err("nothing scanned yet".to_string());
            }
            shrink(f, &l.data[..rows * f.bytes_per_line()], LIVE_WIDTH)
        };
        inkwell_escl::encode_jpeg(&data, frame, 72)
    })
    .await;
    match r {
        Ok(Ok(j)) => jpeg_response(j, "no-store"),
        Ok(Err(e)) => err(StatusCode::NOT_FOUND, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn scan_cancel(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<u64>) -> Response {
    let who = who!(w, peer, h);
    match active(&w, id, &who) {
        Ok(a) => {
            a.cancel.store(true, Ordering::SeqCst);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(r) => r,
    }
}

/// The document, if it is this person's.
pub(crate) fn doc_of(w: &Web, doc: &str, who: &Who) -> Result<(PathBuf, Doc), Response> {
    let dir = w.scans.doc_dir(doc).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such document"))?;
    let meta = w.scans.load(doc).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such document (documents are kept for a day)"))?;
    if !meta.owned_by(who) {
        return Err(err(StatusCode::FORBIDDEN, "this document is someone else's"));
    }
    Ok((dir, meta))
}

pub(crate) fn doc_json(doc: &str, meta: &Doc) -> serde_json::Value {
    json!({
        "doc": doc,
        "created": meta.created,
        "name": meta.name,
        "pages": meta.pages.iter().map(|p| json!({
            "width": p.width, "height": p.height, "dpi": p.dpi, "color": p.channels == 3,
            "mm": [(p.width as f64 * 25.4 / p.dpi as f64).round(), (p.height as f64 * 25.4 / p.dpi as f64).round()],
            "file": p.file,
            "base": p.base,
            "bare": p.bare,
            "edit": p.edit,
            "found": p.found,
            "raw": p.raw.is_some(),
            "raw_file": p.raw,
            "pdf": p.pdf.is_some(),
            "undo": !p.past.is_empty(),
            "redo": !p.next.is_empty(),
        })).collect::<Vec<_>>(),
        "ocr": false,
    })
}

async fn get_doc(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>) -> Response {
    let who = who!(w, peer, h);
    match doc_of(&w, &doc, &who) {
        Ok((_, meta)) => {
            let mut v = doc_json(&doc, &meta);
            v["ocr"] = w.cfg.ocr.is_some().into();
            Json(v).into_response()
        }
        Err(r) => r,
    }
}

async fn delete_doc(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>) -> Response {
    let who = who!(w, peer, h);
    let _g = w.scans.lock();
    match doc_of(&w, &doc, &who) {
        Ok((dir, _)) => match std::fs::remove_dir_all(dir) {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct PageQuery {
    w: Option<u32>,
    /// The page before the hand cut.
    #[serde(default)]
    base: Option<u8>,
    /// The picture's file name, as the page list gives it: when given, that picture is
    /// answered (or none), whatever page `n` is now (the answer is cached under this name).
    #[serde(default)]
    v: Option<String>,
}

async fn get_page(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, n)): UrlPath<(String, usize)>, Query(q): Query<PageQuery>) -> Response {
    let who = who!(w, peer, h);
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (p, file) = match &q.v {
        // The page, the page before its cut, or its raw scan (to compare with what was done).
        Some(v) => match meta.pages.iter().find(|p| p.pictures().any(|f| f == v)) {
            Some(p) => (p.clone(), v.clone()),
            None => return err(StatusCode::NOT_FOUND, "no such page (it changed)"),
        },
        None => {
            let Some(p) = meta.pages.get(n).cloned() else { return err(StatusCode::NOT_FOUND, "no such page") };
            let file = match (q.base, &p.base) {
                (Some(1), Some(b)) => b.clone(),
                _ => p.file.clone(),
            };
            (p, file)
        }
    };
    let r = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let full = std::fs::read(dir.join(&file)).map_err(|e| e.to_string())?;
        // The picture's own size (a base or raw scan is larger than the page).
        let (pw, ph) = inkwell_escl::pdf::jpeg_size(&full).map_or((p.width, p.height), |(w, h, _)| (w, h));
        let Some(want) = q.w.filter(|&x| x < pw.max(ph)) else { return Ok(full) };
        let want = want.clamp(64, 2000);
        let thumb = dir.join(format!("{file}.w{want}.jpg"));
        if let Ok(t) = std::fs::read(&thumb) {
            return Ok(t);
        }
        let (frame, px) = inkwell_scan::decode_jpeg(&full, p.channels).map_err(|e| e.to_string())?;
        let (f, small) = shrink(frame, &px, want);
        let j = inkwell_escl::encode_jpeg(&small, f, 72)?;
        let _ = std::fs::write(&thumb, &j);
        Ok(j)
    })
    .await;
    match r {
        // Pages never change under a name (a new scan is a new file).
        Ok(Ok(j)) => jpeg_response(j, "private, max-age=86400"),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_page(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, n)): UrlPath<(String, usize)>) -> Response {
    let who = who!(w, peer, h);
    let _g = w.scans.lock();
    let (dir, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if n >= meta.pages.len() {
        return err(StatusCode::NOT_FOUND, "no such page");
    }
    let p = meta.pages.remove(n);
    for f in p.pictures() {
        remove_page_files(&dir, f);
    }
    crate::web_pdf::prune_sources(&dir, &meta);
    match w.scans.save(&doc, &meta) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn reorder(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Json(order): Json<Vec<usize>>) -> Response {
    let who = who!(w, peer, h);
    let _g = w.scans.lock();
    let (_, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let mut seen = order.clone();
    seen.sort_unstable();
    if seen != (0..meta.pages.len()).collect::<Vec<_>>() {
        return err(StatusCode::BAD_REQUEST, "the order must name every page once");
    }
    meta.pages = order.iter().map(|&i| meta.pages[i].clone()).collect();
    match w.scans.save(&doc, &meta) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditRequest {
    #[serde(default)]
    white: Option<bool>,
    #[serde(default)]
    edges: Option<bool>,
    #[serde(default)]
    auto: Option<bool>,
    /// Quarter turns clockwise to add.
    #[serde(default)]
    turn: u8,
    /// The hand cut, of the page before it; `[0, 0, 1, 1]` removes it.
    #[serde(default)]
    cut: Option<[f64; 4]>,
    /// The page's boxes, all of them (as the edit keeps them: of the turned page before the
    /// cut); `[]` removes them.
    #[serde(default)]
    marks: Option<Vec<Mark>>,
    /// The page's notes, all of them, likewise.
    #[serde(default)]
    notes: Option<Vec<crate::web_notes::Note>>,
    /// Back to the edit before this one, or forward again (nothing else is then looked at).
    #[serde(default)]
    undo: bool,
    #[serde(default)]
    redo: bool,
}

impl EditRequest {
    /// The page's edit with this request applied, or why not.
    fn apply(&self, mut e: Edit) -> Result<Edit, String> {
        e.white = self.white.unwrap_or(e.white);
        e.edges = self.edges.unwrap_or(e.edges);
        if let Some(a) = self.auto.filter(|&a| a != e.auto) {
            // The page before the cut changes size: the cut means nothing on it now.
            e.auto = a;
            e.cut = None;
            e.marks.clear();
            e.notes.clear();
        }
        e = e.turned(self.turn);
        if let Some(m) = &self.marks {
            if m.len() > MAX_MARKS {
                return Err(format!("at most {MAX_MARKS} boxes on a page"));
            }
            for k in m {
                let [x, y, w, h] = k.r;
                if k.r.iter().any(|v| !v.is_finite()) || x < 0.0 || y < 0.0 || w < 0.001 || h < 0.001 || x + w > 1.0001 || y + h > 1.0001 {
                    return Err("box: four parts of the page, 0 to 1".into());
                }
            }
            e.marks = m.clone();
        }
        if let Some(n) = &self.notes {
            e.notes = n.clone();
        }
        if let Some(c) = self.cut {
            crop_rect(c, 10_000, 10_000)?;
            e.cut = (c != [0.0, 0.0, 1.0, 1.0]).then_some(c);
        }
        Ok(e)
    }
}

/// The pixel rectangle the cut `c` names on a `w`×`h` page, at least 16 px a side, or why not.
fn crop_rect(c: [f64; 4], w: u32, h: u32) -> Result<(u32, u32, u32, u32), String> {
    if c.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) || c[0] + c[2] > 1.0001 || c[1] + c[3] > 1.0001 {
        return Err("cut: four parts of the page, 0 to 1".into());
    }
    let x = ((c[0] * f64::from(w)).round() as u32).min(w);
    let y = ((c[1] * f64::from(h)).round() as u32).min(h);
    let cw = ((c[2] * f64::from(w)).round() as u32).min(w - x);
    let ch = ((c[3] * f64::from(h)).round() as u32).min(h - y);
    if cw < 16 || ch < 16 {
        return Err("cut: too small".into());
    }
    Ok((x, y, cw, ch))
}

/// The pixels inside `r`, then turned `turn` quarters clockwise.
fn crop_turn(f: Frame, px: &[u8], r: (u32, u32, u32, u32), turn: u8) -> (Frame, Vec<u8>) {
    let c = f.channels as usize;
    let (x0, y0, w, h) = (r.0 as usize, r.1 as usize, r.2 as usize, r.3 as usize);
    let line = f.bytes_per_line();
    let mut out = Vec::with_capacity(w * h * c);
    for y in y0..y0 + h {
        out.extend_from_slice(&px[y * line + x0 * c..y * line + (x0 + w) * c]);
    }
    let turn = turn % 4;
    if turn == 0 {
        return (Frame { width: w as u32, height: h as u32, channels: f.channels }, out);
    }
    let (nw, nh) = if turn == 2 { (w, h) } else { (h, w) };
    let mut t = vec![0u8; out.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match turn {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let (s, d) = ((y * w + x) * c, (ny * nw + nx) * c);
            t[d..d + c].copy_from_slice(&out[s..s + c]);
        }
    }
    (Frame { width: nw as u32, height: nh as u32, channels: f.channels }, t)
}

async fn edit_page(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, n)): UrlPath<(String, usize)>, Json(r): Json<EditRequest>) -> Response {
    let who = who!(w, peer, h);
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(p) = meta.pages.get(n).cloned() else { return err(StatusCode::NOT_FOUND, "no such page") };
    if p.pdf.is_some() && [r.white, r.edges, r.auto].contains(&Some(true)) {
        return err(StatusCode::BAD_REQUEST, "a page from a PDF stays PDF (sharp text): it can be turned and cut, the scan cleanup is for scans");
    }
    let (mut past, mut next) = (p.past.clone(), p.next.clone());
    let edit = if r.undo || r.redo {
        let (from, to) = if r.undo { (&mut past, &mut next) } else { (&mut next, &mut past) };
        let Some(e) = from.pop() else {
            return err(StatusCode::CONFLICT, if r.undo { "nothing to undo on this page" } else { "nothing to redo on this page" });
        };
        to.push(p.edit.clone());
        e
    } else {
        let e = match r.apply(p.edit.clone()) {
            Ok(e) => e,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        };
        if let Err(e) = r.notes.as_ref().map_or(Ok(()), |n| crate::web_notes::check(n, &dir)) {
            return err(StatusCode::BAD_REQUEST, e);
        }
        if e != p.edit {
            past.push(p.edit.clone());
            if past.len() > MAX_PAST {
                past.remove(0);
            }
            next.clear();
        }
        e
    };
    if edit == p.edit {
        return Json(doc_json(&doc, &meta)).into_response();
    }
    let (d2, old, gs) = (dir.clone(), p.clone(), w.cfg.gs.clone());
    let made = tokio::task::spawn_blocking(move || -> Result<Page, String> {
        // A page never changes under its name (pictures are cached): the edit is new files.
        let stem = format!("p{}", &new_id()[..12]);
        // A page from before raw scans were kept: what it is now is its raw scan.
        let mut raw = old.raw.clone().unwrap_or_else(|| old.file.clone());
        let (mut dpi, mut channels) = (old.dpi, old.channels);
        // A PDF page getting boxes is delivered as its picture: drawn sharp enough for that.
        if let Some(s) = old.pdf.as_ref().filter(|_| !edit.marks.is_empty() && old.dpi < crate::web_pdf::FLAT_DPI) {
            raw = crate::web_pdf::draw_flat(&d2, &gs, s, &stem)?;
            (dpi, channels) = (crate::web_pdf::FLAT_DPI, 3);
        }
        let made = (|| -> Result<Page, String> {
            let (frame, px) = inkwell_scan::decode_jpeg(&std::fs::read(d2.join(&raw)).map_err(|e| e.to_string())?, channels).map_err(|e| e.to_string())?;
            let bare = format!("{stem}.bare.jpg");
            let (f, out, base, found) = render_with(frame, px, dpi, &edit, &|f, d| {
                std::fs::write(d2.join(&bare), inkwell_escl::encode_jpeg(&d, f, dpi)?).map_err(|e| e.to_string())?;
                crate::web_notes::draw_over(&d2, &gs, f, d, dpi, &edit.notes)
            })
            .inspect_err(|_| remove_page_files(&d2, &bare))?;
            let mut page = write_page(&d2, &stem, f, &out, base, dpi)?;
            page.raw = Some(raw.clone());
            page.bare = (!edit.notes.is_empty()).then_some(bare);
            page.edit = edit;
            page.found = found;
            page.pdf = old.pdf.clone();
            page.past = past;
            page.next = next;
            Ok(page)
        })();
        if made.is_err() && Some(&raw) != old.raw.as_ref() && raw != old.file {
            let _ = std::fs::remove_file(d2.join(&raw));
        }
        made
    })
    .await;
    let page = match made {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    // The page may have changed meanwhile (another tab): edit what is there now.
    let _g = w.scans.lock();
    let Some(mut meta) = w.scans.load(&doc) else { return err(StatusCode::NOT_FOUND, "no such document") };
    let Some(slot) = meta.pages.iter_mut().find(|q| q.file == p.file) else {
        for f in [Some(&page.file), page.base.as_ref(), page.bare.as_ref()].into_iter().flatten() {
            remove_page_files(&dir, f);
        }
        if page.raw != p.raw {
            page.raw.iter().for_each(|f| remove_page_files(&dir, f));
        }
        return err(StatusCode::CONFLICT, "the page changed; try again");
    };
    *slot = page;
    if let Err(e) = w.scans.save(&doc, &meta) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    // The old page's pictures go; its raw scan stays when the new page is made from it.
    let keep = slot_raw(&meta, &p);
    for f in p.pictures().filter(|f| !keep.contains(f)) {
        remove_page_files(&dir, f);
    }
    Json(doc_json(&doc, &meta)).into_response()
}

/// The files of the old page `p` still used by the document's pages.
fn slot_raw<'a>(meta: &'a Doc, p: &Page) -> Vec<&'a String> {
    meta.pages.iter().flat_map(Page::pictures).filter(|f| p.pictures().any(|m| m == *f)).collect()
}

/// A page's file and its smaller pictures.
pub(crate) fn remove_page_files(dir: &Path, file: &str) {
    let _ = std::fs::remove_file(dir.join(file));
    if let Ok(rd) = std::fs::read_dir(dir) {
        let pre = format!("{file}.w");
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(&pre) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// The document as one PDF (pages as scanned, at their true size).
pub(crate) fn pdf_of(dir: &Path, meta: &Doc) -> Result<Vec<u8>, String> {
    if meta.pages.iter().any(|p| p.pdf.is_some()) {
        return crate::web_pdf::build_pdf(dir, &meta.pages.iter().collect::<Vec<_>>(), None);
    }
    let jpegs: Vec<Vec<u8>> = meta.pages.iter().map(|p| std::fs::read(dir.join(&p.file)).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
    let pages: Vec<inkwell_escl::pdf::JpegPage<'_>> =
        jpegs.iter().zip(&meta.pages).map(|(j, p)| (j.as_slice(), (p.width, p.height, p.channels), p.dpi)).collect();
    Ok(inkwell_escl::pdf::from_jpegs(&pages))
}

/// These pages as a searchable PDF, by the config's OCR program: it reads the pages that go as
/// pictures; pages from a PDF have their text already and go as they are.
pub(crate) fn ocr_pdf(ocr: &crate::config::OcrConfig, dir: &Path, pages: &[&Page], fit: Option<(f32, f32)>) -> Result<Vec<u8>, String> {
    let read: Vec<&Page> = pages.iter().copied().filter(|p| p.is_picture()).collect();
    if read.is_empty() {
        return crate::web_pdf::build_pdf(dir, pages, fit);
    }
    // One folder per request: two at once must not remove each other's.
    let sub = format!("ocr-{}", &new_id()[..12]);
    let work = dir.join(&sub);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let list = work.join("pages.txt");
    let names: Vec<String> = read.iter().map(|p| dir.join(&p.file).display().to_string()).collect();
    std::fs::write(&list, names.join("\n") + "\n").map_err(|e| e.to_string())?;
    let base = work.join("out");
    let mut argv = vec![ocr.tesseract.display().to_string(), list.display().to_string(), base.display().to_string(), "-l".into(), ocr.languages.clone()];
    argv.extend(ocr.args.iter().cloned());
    argv.push("pdf".into());
    let env: Vec<(&str, String)> = ocr.env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let run = inkwell_pipeline::proc::Run {
        argv: &argv,
        env: &env,
        stdin: None,
        stdout: None,
        timeout: Duration::from_secs(60 + 60 * read.len() as u64),
        cancel: None,
    };
    let r = inkwell_pipeline::proc::run_ok(&run, |l| tracing::debug!(ocr = l)).and_then(|_| {
        if read.len() == pages.len() && fit.is_none() {
            return std::fs::read(base.with_extension("pdf")).map_err(|e| e.to_string());
        }
        // Each page read is taken from the program's PDF, in its place among the others.
        let mut done = crate::web_pdf::sources(dir, &format!("{sub}/out.pdf"))?.into_iter();
        let all: Vec<Page> = pages
            .iter()
            .map(|p| match p.is_picture() {
                true => done.next().map(|s| Page { pdf: Some(s), ..Default::default() }).ok_or_else(|| "a page is missing from what was read".to_string()),
                false => Ok((*p).clone()),
            })
            .collect::<Result<_, _>>()?;
        crate::web_pdf::build_pdf(dir, &all.iter().collect::<Vec<_>>(), fit)
    });
    let _ = std::fs::remove_dir_all(&work);
    r.map_err(|e| format!("OCR failed: {e}"))
}

#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    ocr: Option<String>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    name: Option<String>,
    /// Only these pages (`0,2,5`), in that order.
    #[serde(default)]
    pages: Option<String>,
    /// Each page fitted to this paper (`a4`, `letter`).
    #[serde(default)]
    fit: Option<String>,
}

fn attachment(name: &str) -> HeaderValue {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    HeaderValue::from_str(&format!("attachment; filename=\"{safe}\"")).unwrap_or(HeaderValue::from_static("attachment"))
}

async fn get_file(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Query(q): Query<FileQuery>) -> Response {
    let who = who!(w, peer, h);
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if meta.pages.is_empty() {
        return err(StatusCode::CONFLICT, "the document has no pages yet");
    }
    let stem = q.name.as_deref().map(|n| n.trim_end_matches(".pdf").trim_end_matches(".jpg").to_string()).unwrap_or_else(|| "scan".into());
    match q.format.as_deref().unwrap_or("pdf") {
        "jpg" | "jpeg" => {
            let n = q.page.unwrap_or(0);
            let Some(p) = meta.pages.get(n) else { return err(StatusCode::NOT_FOUND, "no such page") };
            match std::fs::read(dir.join(&p.file)) {
                Ok(j) => {
                    let mut r = jpeg_response(j, "no-store");
                    let name = if meta.pages.len() > 1 { format!("{stem}-{}.jpg", n + 1) } else { format!("{stem}.jpg") };
                    r.headers_mut().insert(header::CONTENT_DISPOSITION, attachment(&name));
                    r
                }
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        "pdf" => {
            let want_ocr = matches!(q.ocr.as_deref(), Some("1" | "true"));
            let ocr = w.cfg.ocr.clone();
            let fit = match crate::web_pdf::paper(q.fit.as_deref()) {
                Ok(f) => f,
                Err(e) => return err(StatusCode::BAD_REQUEST, e),
            };
            let some = q.pages.as_deref().is_some_and(|s| !s.trim().is_empty());
            let r = tokio::task::spawn_blocking(move || match (want_ocr, ocr) {
                (true, Some(o)) => ocr_pdf(&o, &dir, &crate::web_pdf::pick(&meta, q.pages.as_deref())?, fit),
                (true, None) => Err("text recognition (OCR) is not set up on this server".into()),
                (false, _) if some || fit.is_some() => crate::web_pdf::build_pdf(&dir, &crate::web_pdf::pick(&meta, q.pages.as_deref())?, fit),
                (false, _) => pdf_of(&dir, &meta),
            })
            .await;
            match r {
                Ok(Ok(pdf)) => {
                    let mut r = pdf.into_response();
                    let hd = r.headers_mut();
                    hd.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"));
                    hd.insert(header::CONTENT_DISPOSITION, attachment(&format!("{stem}.pdf")));
                    hd.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    r
                }
                Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        f => err(StatusCode::BAD_REQUEST, format!("format {f:?}: pdf or jpg")),
    }
}

/// Prints the document (a copy): its PDF, queued with the choices in the query.
async fn print_doc(
    State(w): St,
    ConnectInfo(peer): Peer,
    h: HeaderMap,
    UrlPath(doc): UrlPath<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let who = who!(w, peer, h);
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if meta.pages.is_empty() {
        return err(StatusCode::CONFLICT, "the document has no pages yet");
    }
    let (mut choices, title) = match crate::web::choices_from_query(&query) {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    // A copy is printed at its true size unless asked otherwise.
    choices.scaling.get_or_insert_with(|| "none".into());
    let title = title.unwrap_or_else(|| "copy".into());
    let incoming = w.cfg.spool_dir.join("incoming");
    let path = incoming.join(format!("copy-{doc}-{}.pdf", &new_id()[..8]));
    let p2 = path.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&incoming).map_err(|e| e.to_string())?;
        std::fs::write(&p2, pdf_of(&dir, &meta)?).map_err(|e| e.to_string())
    })
    .await;
    match r {
        Ok(Ok(())) => crate::web::submit(&w, who, &choices, title, path).await,
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Whether a page is the whole glass (nothing was cut out): an ID copy needs the card itself.
fn whole_glass(p: &Page, caps_mm: (f64, f64)) -> bool {
    let mm = |px: u32| px as f64 * 25.4 / p.dpi as f64;
    mm(p.width) > caps_mm.0 * 0.9 && mm(p.height) > caps_mm.1 * 0.9
}

/// An ID or passport copy: page 1 (the front) and page 2 (the back) at true size on one sheet.
async fn id_copy(
    State(w): St,
    ConnectInfo(peer): Peer,
    h: HeaderMap,
    UrlPath(doc): UrlPath<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let who = who!(w, peer, h);
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if meta.pages.len() != 2 {
        return err(StatusCode::CONFLICT, "an ID copy needs exactly two scans: the front, then the back");
    }
    let (choices, _) = match crate::web::choices_from_query(&query) {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let glass = w.scanner.as_ref().map(|s| (s.caps.max_size.0 as f64 * 25.4 / 300.0, s.caps.max_size.1 as f64 * 25.4 / 300.0)).unwrap_or((216.0, 297.0));
    if let Some(i) = meta.pages.iter().position(|p| whole_glass(p, glass)) {
        return err(StatusCode::CONFLICT, format!("no card found on scan {}: put the card on the glass and close the lid, then scan it again", i + 1));
    }
    let path = w.cfg.spool_dir.join("incoming").join(format!("idcopy-{doc}-{}.ras", &new_id()[..8]));
    let p2 = path.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let mut sides = Vec::new();
        for p in &meta.pages {
            let j = std::fs::read(dir.join(&p.file)).map_err(|e| e.to_string())?;
            let (f, px) = inkwell_scan::decode_jpeg(&j, p.channels).map_err(|e| e.to_string())?;
            sides.push((f, px, p.dpi));
        }
        let [front, back] = [0, 1].map(|i| {
            let (f, px, dpi) = &sides[i];
            inkwell_pipeline::copies::Image {
                width: f.width as usize,
                height: f.height as usize,
                channels: f.channels as usize,
                dpi: *dpi as f64,
                data: px.as_slice(),
            }
        });
        let (page, placed) = inkwell_pipeline::copies::id_sheet(&front, &back, &inkwell_pipeline::copies::Media::a4(300)).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(p2.parent().unwrap()).map_err(|e| e.to_string())?;
        crate::write_raster(&p2, &page)?;
        Ok(json!(placed.iter().map(|p| json!({ "mm": [p.mm[2], p.mm[3]], "scale": p.scale })).collect::<Vec<_>>()))
    })
    .await;
    match r {
        Ok(Ok(sizes)) => {
            tracing::info!(%doc, %sizes, "ID copy sheet made");
            crate::web::submit(&w, who, &choices, "ID copy".into(), path).await
        }
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> axum::Router<Arc<Web>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/docs", get(crate::web_docs::list).post(crate::web_docs::create))
        .route("/api/docs/{doc}/move", post(crate::web_docs::move_pages))
        .route("/api/docs/{doc}/import", post(crate::web_pdf::import))
        .route("/api/docs/{doc}/blank", post(crate::web_pdf::blank))
        .route("/api/docs/{doc}/remove", post(crate::web_pdf::remove))
        .route("/api/docs/{doc}/images", post(crate::web_notes::image))
        .route("/api/docs/{doc}/images/{file}", get(crate::web_notes::get_image))
        .route("/api/docs/{doc}/pages/{n}/fields", get(crate::web_notes::fields))
        .route("/api/docs/{doc}/pages/{n}/copy", post(crate::web_pdf::copy))
        .route("/api/scan", post(start_scan))
        .route("/api/scan/{id}", get(scan_state).delete(scan_cancel))
        .route("/api/scan/{id}/live.jpg", get(scan_live))
        .route("/api/docs/{doc}", get(get_doc).delete(delete_doc).patch(crate::web_docs::rename))
        .route("/api/docs/{doc}/pages/{n}", get(get_page).delete(delete_page))
        .route("/api/docs/{doc}/pages/{n}/edit", post(edit_page))
        .route("/api/docs/{doc}/order", post(reorder))
        .route("/api/docs/{doc}/file", get(get_file))
        .route("/api/docs/{doc}/print", post(print_doc))
        .route("/api/docs/{doc}/idcopy", post(id_copy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_keeps_the_picture() {
        // 4x2 grey, left half black, right white → 2x1.
        let f = Frame { width: 4, height: 2, channels: 1 };
        let d = [0, 0, 255, 255, 0, 0, 255, 255];
        let (g, out) = shrink(f, &d, 2);
        assert_eq!((g.width, g.height, out), (2, 1, vec![0, 255]));
        // A partial page (one line of two) shrinks to what is there.
        let (g, _) = shrink(f, &d[..4], 2);
        assert_eq!((g.width, g.height), (2, 1));
    }

    #[test]
    fn documents_belong_to_their_browser() {
        let d = Doc { device: Some("a".into()), ..Default::default() };
        assert!(d.owned_by(&Who { device: Some("a".into()), ..Default::default() }));
        assert!(!d.owned_by(&Who { device: Some("b".into()), ..Default::default() }));
        assert!(!d.owned_by(&Who::default()), "no device, no user: not the owner");
        assert!(d.owned_by(&Who { admin: true, ..Default::default() }));
    }

    #[test]
    fn ocr_runs_tesseract_on_the_page_list() {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("tesseract");
        // Writes its arguments, the list it was given, and a stand-in PDF at <out>.pdf.
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"$@\" > \"$(dirname \"$1\")/../args\"\ncat \"$1\" >> \"$(dirname \"$1\")/../args\"\nprintf '%%PDF-ocr' > \"$2.pdf\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let page = |f: &str| Page { file: f.into(), width: 10, height: 10, channels: 1, dpi: 300, ..Default::default() };
        let meta = Doc { pages: vec![page("a.jpg"), page("b.jpg")], ..Default::default() };
        let ocr = crate::config::OcrConfig { tesseract: fake, languages: "spa+eng".into(), args: vec!["--dpi".into(), "300".into()], env: Default::default() };
        let pdf = ocr_pdf(&ocr, d.path(), &meta.pages.iter().collect::<Vec<_>>(), None).unwrap();
        assert_eq!(pdf, b"%PDF-ocr");
        let args = std::fs::read_to_string(d.path().join("args")).unwrap();
        let mut lines = args.lines();
        let argv = lines.next().unwrap();
        assert!(argv.ends_with("-l spa+eng --dpi 300 pdf"), "{argv}");
        assert_eq!(lines.collect::<Vec<_>>(), [d.path().join("a.jpg").display().to_string(), d.path().join("b.jpg").display().to_string()]);
        assert!(!std::fs::read_dir(d.path()).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("ocr-")), "work dir left behind");
    }

    #[test]
    fn crop_and_turn() {
        // 3x2 grey: 1 2 3 / 4 5 6.
        let f = Frame { width: 3, height: 2, channels: 1 };
        let d = [1, 2, 3, 4, 5, 6];
        assert_eq!(crop_turn(f, &d, (1, 0, 2, 2), 0).1, [2, 3, 5, 6]);
        let (g, t) = crop_turn(f, &d, (0, 0, 3, 2), 1);
        assert_eq!((g.width, g.height, t), (2, 3, vec![4, 1, 5, 2, 6, 3]));
        assert_eq!(crop_turn(f, &d, (0, 0, 3, 2), 2).1, [6, 5, 4, 3, 2, 1]);
        assert_eq!(crop_turn(f, &d, (0, 0, 3, 2), 3).1, [3, 6, 2, 5, 1, 4]);
        // RGB keeps its pixels whole.
        let f = Frame { width: 2, height: 1, channels: 3 };
        assert_eq!(crop_turn(f, &[1, 2, 3, 4, 5, 6], (0, 0, 2, 1), 1).1, [1, 2, 3, 4, 5, 6]);
        assert_eq!(crop_turn(f, &[1, 2, 3, 4, 5, 6], (0, 0, 2, 1), 2).1, [4, 5, 6, 1, 2, 3]);
    }

    #[test]
    fn a_cut_turns_with_the_page() {
        // The top-left quarter, turned clockwise, is the top-right quarter.
        let e = Edit { cut: Some([0.0, 0.0, 0.5, 0.5]), ..Default::default() }.turned(1);
        assert_eq!((e.turn, e.cut), (1, Some([0.5, 0.0, 0.5, 0.5])));
        // A strip along the left, turned three quarters (left), lies along the bottom.
        let e = Edit { cut: Some([0.0, 0.0, 0.25, 1.0]), ..Default::default() }.turned(3);
        assert_eq!((e.turn, e.cut), (3, Some([0.0, 0.75, 1.0, 0.25])));
        assert_eq!(Edit::default().turned(4), Edit::default());
        // Boxes turn as the cut does.
        let e = Edit { marks: vec![Mark { ink: Ink::Black, r: [0.0, 0.0, 0.5, 0.5] }], ..Default::default() }.turned(1);
        assert_eq!(e.marks[0].r, [0.5, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn boxes_are_painted_before_the_cut() {
        // A white 100×50 grey page; a black box on its right half, a white one inside it.
        let f = Frame { width: 100, height: 50, channels: 1 };
        let e = Edit {
            marks: vec![Mark { ink: Ink::Black, r: [0.5, 0.0, 0.5, 1.0] }, Mark { ink: Ink::White, r: [0.7, 0.4, 0.1, 0.2] }],
            cut: Some([0.4, 0.0, 0.6, 1.0]),
            ..Default::default()
        };
        let (cf, px, base, _) = render(f, vec![200u8; 100 * 50], 100, &e).unwrap();
        assert_eq!((cf.width, cf.height), (60, 50));
        let at = |x: usize, y: usize| px[y * 60 + x];
        assert_eq!(at(5, 25), 200, "left of the box: untouched");
        assert_eq!(at(15, 2), 0, "under the black box");
        assert_eq!(at(59, 49), 0);
        assert_eq!(at(35, 25), 255, "the white box over it");
        // The page before the cut has them too (a new crop is drawn on it).
        let (bf, bd) = base.unwrap();
        assert_eq!(bd[25 * bf.width as usize + 99], 0);
    }

    #[test]
    fn edits_are_applied_from_the_raw_scan() {
        // 4x2 grey: a left column of 1s, the rest 9s.
        let f = Frame { width: 4, height: 2, channels: 1 };
        let px = vec![1, 9, 9, 9, 1, 9, 9, 9];
        let e = Edit { turn: 1, ..Default::default() };
        let (g, d, base, _) = render(f, px.clone(), 300, &e).unwrap();
        assert_eq!((g.width, g.height, base.is_none()), (2, 4, true));
        assert_eq!(&d[..2], [1, 1], "the left column is on top after a right turn");
        let page = |w: u32, h: u32| Frame { width: w, height: h, channels: 1 };
        let big = vec![200u8; 100 * 100];
        let e = Edit { cut: Some([0.0, 0.0, 0.5, 0.25]), ..Default::default() };
        let (g, _, base, _) = render(page(100, 100), big, 300, &e).unwrap();
        assert_eq!((g.width, g.height), (50, 25));
        assert_eq!(base.map(|b| (b.0.width, b.0.height)), Some((100, 100)), "the uncut page is kept to cut again");
    }

    #[test]
    fn edit_requests() {
        let req = |j: &str| serde_json::from_str::<EditRequest>(j).unwrap();
        let black = Mark { ink: Ink::Black, r: [0.1, 0.2, 0.3, 0.1] };
        let e = Edit { white: true, edges: true, auto: true, turn: 0, cut: Some([0.1, 0.1, 0.5, 0.5]), marks: vec![black], notes: vec![] };
        assert_eq!(req(r#"{"white": false}"#).apply(e.clone()).unwrap(), Edit { white: false, ..e.clone() });
        let off = req(r#"{"auto": false}"#).apply(e.clone()).unwrap();
        assert_eq!((off.cut, off.marks.len()), (None, 0), "a new cut-out drops the hand cut and the boxes");
        assert_eq!(req(r#"{"cut": [0, 0, 1, 1]}"#).apply(e.clone()).unwrap().cut, None);
        assert!(req(r#"{"cut": [0.9, 0, 0.5, 1]}"#).apply(e.clone()).is_err());
        // Boxes: the whole list each time; white and black; checked.
        let two = req(r#"{"marks": [{"ink": "black", "r": [0, 0, 0.5, 0.5]}, {"ink": "white", "r": [0.5, 0.5, 0.5, 0.5]}]}"#).apply(e.clone()).unwrap();
        assert_eq!(two.marks.len(), 2);
        assert_eq!(two.marks[1].ink, Ink::White);
        assert!(req(r#"{"marks": []}"#).apply(e.clone()).unwrap().marks.is_empty());
        assert!(req(r#"{"marks": [{"ink": "black", "r": [0.8, 0, 0.5, 0.5]}]}"#).apply(e.clone()).is_err(), "off the page");
        assert!(req(r#"{"marks": [{"ink": "black", "r": [0, 0, 0, 0.5]}]}"#).apply(e.clone()).is_err(), "no width");
        assert!(serde_json::from_str::<EditRequest>(r#"{"marks": [{"ink": "red", "r": [0, 0, 1, 1]}]}"#).is_err(), "black or white");
        assert!(serde_json::from_str::<EditRequest>(r#"{"crop": [0, 0, 1, 1]}"#).is_err(), "unknown fields are refused");
    }

    #[test]
    fn scan_areas() {
        let glass = (2550, 3508);
        assert_eq!(area_region(None, glass), Ok((0, 0, 2550, 3508)));
        assert_eq!(area_region(Some("a4"), glass), Ok((0, 0, 2480, 3508)));
        assert_eq!(area_region(Some("letter"), glass), Ok((0, 0, 2550, 3300)));
        assert_eq!(area_region(Some("letter"), (2000, 3000)), Ok((0, 0, 2000, 3000)));
        assert!(area_region(Some("legal"), glass).is_err());
    }

    #[test]
    fn crops_are_checked() {
        assert_eq!(crop_rect([0.1, 0.2, 0.5, 0.5], 1000, 2000), Ok((100, 400, 500, 1000)));
        assert!(crop_rect([0.6, 0.0, 0.6, 1.0], 1000, 1000).is_err(), "past the edge");
        assert!(crop_rect([0.0, 0.0, 0.001, 1.0], 1000, 1000).is_err(), "too thin");
        assert!(crop_rect([f64::NAN, 0.0, 1.0, 1.0], 1000, 1000).is_err());
    }

    #[test]
    fn document_ids_are_checked() {
        let s = Scans::new(Path::new("/x"));
        assert!(s.doc_dir("../../etc").is_none());
        assert!(s.doc_dir(&new_id()).is_some());
    }
}

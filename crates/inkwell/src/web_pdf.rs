//! PDFs and pictures in scan documents, and the document's pages as one PDF.
//!
//! - `POST /api/docs/{doc}/import?at=n&name=` (`doc` = `new` for a new document), the file as
//!   the body: a PDF's pages, or a picture (JPEG, PNG) as one page, go in before page `at` (at
//!   the end when left out).
//! - `POST /api/docs/{doc}/pages/{n}/copy`: the page again, after it.
//! - `POST /api/docs/{doc}/blank?at=n`: an empty A4 page.
//! - `POST /api/docs/{doc}/remove` `{pages: [n…]}`: several pages at once.
//! - `GET /api/docs/{doc}/file?format=pdf&pages=0,2&fit=a4|letter`: only those pages, each
//!   scaled down to fit (never up) and centred on that paper.
//!
//! A PDF's page stays PDF: its text, lines and fonts go into the document as they are (picked
//! with lopdf), turned (`/Rotate`) and cut (`/CropBox`) as edited. What the editor shows of it is
//! a picture Ghostscript draws at [`PREVIEW_DPI`]: the page's `raw`, edited like a scan's (turn
//! and cut only: the cleanup steps are for scans). The PDF itself is kept in the document's
//! folder (`s….pdf`) while a page uses it.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use inkwell_scan::Frame;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::web::{Web, err};
use crate::web_scan::{Doc, Page, doc_json, doc_of, new_id};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<std::net::SocketAddr>;

/// The pictures drawn of a PDF's pages, dpi.
pub const PREVIEW_DPI: u32 = 150;
/// The most pages taken from one PDF.
const MAX_PAGES: usize = 500;
/// A4 and US Letter, points.
pub const A4: (f32, f32) = (595.276, 841.89);
pub const LETTER: (f32, f32) = (612.0, 792.0);
/// How deep an object is followed when a page is copied (a deeper one is left out).
const MAX_DEPTH: usize = 64;

/// Where a page comes from in a PDF.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfSrc {
    /// The PDF, in the document's folder.
    pub file: String,
    /// The page in it, from 1.
    pub page: u32,
    /// Its own `/Rotate`, degrees clockwise (0, 90, 180, 270).
    pub rotate: i64,
    /// Its visible box (the crop box, else the media box), points: left, bottom, right, top.
    pub bbox: [f32; 4],
}

// ---------------------------------------------------------------------------------------------
// Reading a PDF.

/// Loads a PDF (one locked only against changes opens; one that needs a password does not).
pub(crate) fn load(path: &Path) -> Result<Document, String> {
    let mut d = Document::load_with_password(path, "").or_else(|_| Document::load(path)).map_err(|e| format!("this PDF cannot be read: {e}"))?;
    if d.is_encrypted() && d.decrypt("").is_err() {
        return Err("this PDF is locked with a password".into());
    }
    Ok(d)
}

/// A page attribute, from the page or the page tree above it.
fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut id = page;
    for _ in 0..MAX_DEPTH {
        let d = doc.get_dictionary(id).ok()?;
        if let Ok(v) = d.get(key) {
            return Some(v);
        }
        id = d.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

fn number(o: &Object) -> Option<f32> {
    match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

/// A rectangle, normalised (left, bottom, right, top).
pub(crate) fn rect(doc: &Document, o: &Object) -> Option<[f32; 4]> {
    let o = match o {
        Object::Reference(id) => doc.get_object(*id).ok()?,
        o => o,
    };
    let a = o.as_array().ok()?;
    let v: Vec<f32> = a.iter().filter_map(number).collect();
    (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

fn page_box(doc: &Document, page: ObjectId) -> [f32; 4] {
    let media = inherited(doc, page, b"MediaBox").and_then(|o| rect(doc, o)).unwrap_or([0.0, 0.0, A4.0, A4.1]);
    match inherited(doc, page, b"CropBox").and_then(|o| rect(doc, o)) {
        // The crop box, inside the media box.
        Some(c) => {
            let b = [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])];
            if b[2] - b[0] > 1.0 && b[3] - b[1] > 1.0 { b } else { media }
        }
        None => media,
    }
}

fn page_rotate(doc: &Document, page: ObjectId) -> i64 {
    let r = inherited(doc, page, b"Rotate").and_then(|o| o.as_i64().ok()).unwrap_or(0);
    r.rem_euclid(360) / 90 * 90
}

/// Every page of a PDF in `dir`, as a page's source.
pub(crate) fn sources(dir: &Path, file: &str) -> Result<Vec<PdfSrc>, String> {
    let d = load(&dir.join(file))?;
    Ok(d.get_pages().iter().map(|(&n, &id)| PdfSrc { file: file.into(), page: n, rotate: page_rotate(&d, id), bbox: page_box(&d, id) }).collect())
}

// ---------------------------------------------------------------------------------------------
// Importing.

/// What a file is.
enum Kind {
    Pdf,
    Jpeg,
    Png,
}

fn sniff(path: &Path) -> Option<Kind> {
    let mut head = [0u8; 1024];
    let n = std::io::Read::read(&mut std::fs::File::open(path).ok()?, &mut head).ok()?;
    let head = &head[..n];
    if head.starts_with(b"\xff\xd8\xff") {
        Some(Kind::Jpeg)
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else if head.windows(5).any(|w| w == b"%PDF-") {
        Some(Kind::Pdf)
    } else {
        None
    }
}

/// A page whose picture is `raw` (a JPEG already in `dir`): its delivered file is a copy.
fn picture_page(dir: &Path, stem: &str, raw: String, dpi: u32, pdf: Option<PdfSrc>) -> Result<Page, String> {
    let j = std::fs::read(dir.join(&raw)).map_err(|e| e.to_string())?;
    let (w, h, c) = inkwell_escl::pdf::jpeg_size(&j).ok_or("the picture cannot be read")?;
    if c != 1 && c != 3 {
        return Err("only colour (RGB) and grey pictures can be added".into());
    }
    let file = format!("{stem}.jpg");
    std::fs::copy(dir.join(&raw), dir.join(&file)).map_err(|e| e.to_string())?;
    Ok(Page { file, width: w, height: h, channels: c, dpi, raw: Some(raw), pdf, ..Default::default() })
}

/// Pages from an uploaded file (moved into `dir`).
pub(crate) fn import_file(dir: &Path, gs: &Path, upload: &Path) -> Result<Vec<Page>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    match sniff(upload).ok_or("only PDFs and pictures (JPEG, PNG) can be added")? {
        Kind::Pdf => import_pdf(dir, gs, upload),
        k => {
            if matches!(k, Kind::Png) {
                crate::web::png_to_jpeg(upload).map_err(|e| format!("this PNG picture cannot be read: {e}"))?;
            }
            let stem = format!("p{}", &new_id()[..12]);
            let raw = format!("{stem}.raw.jpg");
            std::fs::rename(upload, dir.join(&raw)).or_else(|_| std::fs::copy(upload, dir.join(&raw)).map(|_| ())).map_err(|e| e.to_string())?;
            let j = std::fs::read(dir.join(&raw)).map_err(|e| e.to_string())?;
            let (w, h, _) = inkwell_escl::pdf::jpeg_size(&j).ok_or("the picture cannot be read")?;
            // As large as A4 on its longer side; a small picture at its own size (72 dpi).
            let dpi = ((w.max(h) as f32 / 11.69).ceil() as u32).max(72);
            let p = picture_page(dir, &stem, raw.clone(), dpi, None);
            if p.is_err() {
                let _ = std::fs::remove_file(dir.join(&raw));
            }
            Ok(vec![p?])
        }
    }
}

fn import_pdf(dir: &Path, gs: &Path, upload: &Path) -> Result<Vec<Page>, String> {
    let mut doc = load(upload)?;
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err("this PDF has no pages".into());
    }
    if pages.len() > MAX_PAGES {
        return Err(format!("this PDF has {} pages; at most {MAX_PAGES} can be added at once", pages.len()));
    }
    let src = format!("s{}.pdf", &new_id()[..12]);
    // Kept as it came, unless it was locked: then the unlocked copy.
    let kept = if doc.was_encrypted() {
        doc.save(dir.join(&src)).map(|_| ()).map_err(|e| e.to_string())
    } else {
        std::fs::rename(upload, dir.join(&src)).or_else(|_| std::fs::copy(upload, dir.join(&src)).map(|_| ())).map_err(|e| e.to_string())
    };
    kept?;
    let r = (|| {
        let work = dir.join(format!("import-{}", &new_id()[..8]));
        std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        let argv = draw_argv(gs, PREVIEW_DPI, None, &work.join("%d.jpg"), &dir.join(&src));
        let run = inkwell_pipeline::proc::Run {
            argv: &argv,
            env: &[],
            stdin: None,
            stdout: None,
            timeout: Duration::from_secs(30 + 3 * pages.len() as u64),
            cancel: None,
        };
        let drawn = inkwell_pipeline::proc::run_ok(&run, |l| tracing::debug!(gs = l));
        let mut out = Vec::new();
        let made = drawn.and_then(|_| {
            for (&n, &id) in &pages {
                let stem = format!("p{}", &new_id()[..12]);
                let raw = format!("{stem}.raw.jpg");
                std::fs::rename(work.join(format!("{n}.jpg")), dir.join(&raw)).map_err(|e| format!("page {n} was not drawn: {e}"))?;
                let pdf = PdfSrc { file: src.clone(), page: n, rotate: page_rotate(&doc, id), bbox: page_box(&doc, id) };
                out.push(picture_page(dir, &stem, raw, PREVIEW_DPI, Some(pdf))?);
            }
            Ok(())
        });
        let _ = std::fs::remove_dir_all(&work);
        if let Err(e) = made {
            for p in &out {
                for f in [Some(&p.file), p.raw.as_ref()].into_iter().flatten() {
                    let _ = std::fs::remove_file(dir.join(f));
                }
            }
            return Err(e);
        }
        Ok(out)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(dir.join(&src));
    }
    r
}

/// Ghostscript drawing `pdf`'s pages (or one) as JPEGs at `dpi`, as they are shown (their
/// crop box, turned by their /Rotate).
fn draw_argv(gs: &Path, dpi: u32, page: Option<usize>, out: &Path, pdf: &Path) -> Vec<String> {
    let mut v: Vec<String> = vec![
        gs.display().to_string(),
        "-q".into(),
        "-dSAFER".into(),
        "-dBATCH".into(),
        "-dNOPAUSE".into(),
        "-sDEVICE=jpeg".into(),
        "-dJPEGQ=88".into(),
        format!("-r{dpi}"),
        "-dUseCropBox".into(),
        "-dTextAlphaBits=4".into(),
        "-dGraphicsAlphaBits=4".into(),
    ];
    if let Some(n) = page {
        v.push(format!("-dFirstPage={n}"));
        v.push(format!("-dLastPage={n}"));
    }
    v.push(format!("-sOutputFile={}", out.display()));
    v.push(pdf.display().to_string());
    v
}

/// The dpi a PDF page with boxes is drawn at: it is delivered as that picture.
pub(crate) const FLAT_DPI: u32 = 300;

/// Draws a PDF page at [`FLAT_DPI`] as `{stem}.raw.jpg` in `dir` (its new raw picture, when
/// boxes go over it: then nothing under them is left in what is delivered).
pub(crate) fn draw_flat(dir: &Path, gs: &Path, s: &PdfSrc, stem: &str) -> Result<String, String> {
    let raw = format!("{stem}.raw.jpg");
    let argv = draw_argv(gs, FLAT_DPI, Some(s.page as usize), &dir.join(&raw), &dir.join(&s.file));
    let run = inkwell_pipeline::proc::Run { argv: &argv, env: &[], stdin: None, stdout: None, timeout: Duration::from_secs(60), cancel: None };
    inkwell_pipeline::proc::run_ok(&run, |l| tracing::debug!(gs = l)).map_err(|e| format!("the page could not be drawn: {e}"))?;
    if !dir.join(&raw).is_file() {
        return Err("the page could not be drawn".into());
    }
    Ok(raw)
}

/// Makes `d` a document of one page.
pub(crate) fn one_page(d: &mut Document, size: (f32, f32), resources: Dictionary, content: Vec<u8>) {
    let pages_id = d.new_object_id();
    let content = d.add_object(Stream::new(Dictionary::new(), content));
    let page = d.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", real_array([0.0, 0.0, size.0, size.1])),
        ("Resources", Object::Dictionary(resources)),
        ("Contents", Object::Reference(content)),
    ]));
    d.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter([("Type", Object::Name(b"Pages".to_vec())), ("Kids", Object::Array(vec![page.into()])), ("Count", 1.into())])),
    );
    let cat = d.add_object(Dictionary::from_iter([("Type", Object::Name(b"Catalog".to_vec())), ("Pages", Object::Reference(pages_id))]));
    d.trailer.set("Root", cat);
}

/// An empty page of `size` points, as a one-page PDF in `dir`.
pub(crate) fn blank_page(dir: &Path, size: (f32, f32)) -> Result<Page, String> {
    let mut d = Document::with_version("1.5");
    one_page(&mut d, size, Dictionary::new(), Vec::new());
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let src = format!("s{}.pdf", &new_id()[..12]);
    d.save(dir.join(&src)).map_err(|e| e.to_string())?;
    let (w, h) = ((size.0 / 72.0 * PREVIEW_DPI as f32).round() as u32, (size.1 / 72.0 * PREVIEW_DPI as f32).round() as u32);
    let white = inkwell_escl::encode_jpeg(&vec![255u8; (w * h) as usize], Frame { width: w, height: h, channels: 1 }, PREVIEW_DPI)?;
    let stem = format!("p{}", &new_id()[..12]);
    let raw = format!("{stem}.raw.jpg");
    std::fs::write(dir.join(&raw), white).map_err(|e| e.to_string())?;
    picture_page(dir, &stem, raw, PREVIEW_DPI, Some(PdfSrc { file: src, page: 1, rotate: 0, bbox: [0.0, 0.0, size.0, size.1] }))
}

/// The page again, under new file names (the PDF it comes from is shared).
pub(crate) fn copy_page(dir: &Path, p: &Page) -> Result<Page, String> {
    let stem = format!("p{}", &new_id()[..12]);
    let mut q = p.clone();
    let cp = |from: &String, tail: &str| -> Result<String, String> {
        let n = format!("{stem}{tail}");
        std::fs::copy(dir.join(from), dir.join(&n)).map_err(|e| e.to_string())?;
        Ok(n)
    };
    let raw_is_file = p.raw.as_ref() == Some(&p.file);
    q.file = cp(&p.file, ".jpg")?;
    q.raw = match &p.raw {
        Some(_) if raw_is_file => Some(q.file.clone()),
        Some(r) => Some(cp(r, ".raw.jpg")?),
        None => None,
    };
    q.base = p.base.as_ref().map(|b| cp(b, ".base.jpg")).transpose()?;
    q.bare = p.bare.as_ref().map(|b| cp(b, ".bare.jpg")).transpose()?;
    Ok(q)
}

/// Removes the document's PDFs and note pictures no page uses any more (a picture just sent is
/// not on a page yet: it stays a while; one an undo could bring back stays too).
pub(crate) fn prune_sources(dir: &Path, meta: &Doc) {
    let used: HashSet<&str> = meta.pages.iter().filter_map(|p| p.pdf.as_ref().map(|s| s.file.as_str())).collect();
    let pictures: HashSet<&String> =
        meta.pages.iter().flat_map(|p| std::iter::once(&p.edit).chain(&p.past).chain(&p.next)).flat_map(|e| crate::web_notes::images(&e.notes)).collect();
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with('n') && n.ends_with(".png") && !pictures.contains(&n) {
            let fresh = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|a| a < Duration::from_secs(3600));
            if !fresh {
                let _ = std::fs::remove_file(e.path());
            }
        }
        if n.starts_with('s') && n.ends_with(".pdf") && !used.contains(n.as_str()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Writing the document.

/// Copies `obj` (and what it refers to) from `src` into `out`. References to pages: to the
/// page's copy when it has one, else left out (a link to a page not taken).
struct Copier<'a> {
    src: &'a Document,
    map: HashMap<ObjectId, ObjectId>,
    pages: HashSet<ObjectId>,
}

impl Copier<'_> {
    fn copy(&mut self, out: &mut Document, obj: &Object, depth: usize) -> Object {
        if depth > MAX_DEPTH {
            return Object::Null;
        }
        match obj {
            Object::Reference(id) => {
                if let Some(n) = self.map.get(id) {
                    return Object::Reference(*n);
                }
                if self.pages.contains(id) {
                    return Object::Null;
                }
                let n = out.new_object_id();
                self.map.insert(*id, n);
                let o = self.src.get_object(*id).cloned().unwrap_or(Object::Null);
                let c = self.copy(out, &o, depth + 1);
                out.objects.insert(n, c);
                Object::Reference(n)
            }
            Object::Array(a) => Object::Array(a.iter().map(|o| self.copy(out, o, depth + 1)).collect()),
            Object::Dictionary(d) => Object::Dictionary(self.copy_dict(out, d, depth)),
            Object::Stream(s) => {
                let mut c = s.clone();
                c.dict = self.copy_dict(out, &s.dict, depth);
                Object::Stream(c)
            }
            o => o.clone(),
        }
    }

    fn copy_dict(&mut self, out: &mut Document, d: &Dictionary, depth: usize) -> Dictionary {
        let mut n = Dictionary::new();
        for (k, v) in d.iter() {
            n.set(k.clone(), self.copy(out, v, depth + 1));
        }
        n
    }
}

/// The cut (parts of the page as shown) on the page before its turns: `q` quarter turns
/// clockwise undone.
pub(crate) fn unturn(c: [f64; 4], q: i64) -> [f64; 4] {
    let mut c = c;
    for _ in 0..q.rem_euclid(4) {
        let [x, y, w, h] = c;
        c = [y, 1.0 - x - w, h, w];
    }
    c
}

fn real_array(v: [f32; 4]) -> Object {
    Object::Array(v.iter().map(|&x| Object::Real(x)).collect())
}

fn add_scan_page(out: &mut Document, pages_id: ObjectId, dir: &Path, p: &Page) -> Result<ObjectId, String> {
    let j = std::fs::read(dir.join(&p.file)).map_err(|e| e.to_string())?;
    let (w, h, c) = inkwell_escl::pdf::jpeg_size(&j).unwrap_or((p.width, p.height, p.channels));
    let cs = if c == 1 { "DeviceGray" } else { "DeviceRGB" };
    let img = Stream::new(
        Dictionary::from_iter([
            ("Type", Object::Name(b"XObject".to_vec())),
            ("Subtype", Object::Name(b"Image".to_vec())),
            ("Width", (w as i64).into()),
            ("Height", (h as i64).into()),
            ("ColorSpace", Object::Name(cs.as_bytes().to_vec())),
            ("BitsPerComponent", 8.into()),
            ("Filter", Object::Name(b"DCTDecode".to_vec())),
        ]),
        j,
    )
    .with_compression(false);
    let img = out.add_object(img);
    let dpi = p.dpi.max(1) as f32;
    let (pw, ph) = (w as f32 * 72.0 / dpi, h as f32 * 72.0 / dpi);
    let content = out.add_object(Stream::new(Dictionary::new(), format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im0 Do Q").into_bytes()));
    Ok(out.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", real_array([0.0, 0.0, pw, ph])),
        ("Resources", Object::Dictionary(Dictionary::from_iter([("XObject", Object::Dictionary(Dictionary::from_iter([("Im0", Object::Reference(img))])))]))),
        ("Contents", Object::Reference(content)),
    ])))
}

/// `whole`: every form field becomes part of the page, not only the filled ones (a page that is
/// scaled loses its annotations).
fn add_pdf_page(out: &mut Document, pages_id: ObjectId, dir: &Path, p: &Page, s: &PdfSrc, cp: &mut Copier<'_>, whole: bool) -> Result<ObjectId, String> {
    let src = cp.src;
    let id = *src.get_pages().get(&s.page).ok_or_else(|| format!("page {} is missing from its PDF", s.page))?;
    let mut d = src.get_dictionary(id).map_err(|e| e.to_string())?.clone();
    for k in [&b"Parent"[..], b"B", b"StructParents", b"Thumb", b"PieceInfo", b"Metadata"] {
        d.remove(k);
    }
    for k in [&b"Resources"[..], b"MediaBox", b"CropBox"] {
        if !d.has(k)
            && let Some(v) = inherited(src, id, k)
        {
            d.set(k.to_vec(), v.clone());
        }
    }
    // The fields filled here (their look, then the value over it, are drawn into the page).
    let filled: HashSet<&str> = p.edit.notes.iter().filter_map(|n| n.field.as_deref()).collect();
    let (looks, look_names, gone) = crate::web_notes::flatten(src, id, &|f| whole || filled.contains(f));
    if !gone.is_empty()
        && let Some(a) = d.get(b"Annots").ok().and_then(|a| src.dereference(a).ok()).and_then(|(_, a)| a.as_array().ok())
    {
        let left: Vec<Object> = a.iter().filter(|o| !o.as_reference().is_ok_and(|r| gone.contains(&r))).cloned().collect();
        d.set("Annots", Object::Array(left));
    }
    let new_id = out.new_object_id();
    // Links to this page (from its own annotations) point to its copy.
    let prior = cp.map.insert(id, new_id);
    let mut nd = cp.copy_dict(out, &d, 0);
    if let Some(prev) = prior {
        cp.map.insert(id, prev);
    }
    nd.set("Parent", Object::Reference(pages_id));
    let turn = i64::from(p.edit.turn % 4);
    if !looks.is_empty() || !p.edit.notes.is_empty() {
        let [l, b, r, t] = s.bbox.map(f64::from);
        // As shown (turned by its /Rotate and here), then back into the page's own space.
        let k = s.rotate / 90 + turn;
        let (sw, sh) = if k % 2 == 0 { (r - l, t - b) } else { (t - b, r - l) };
        let (ops, names) = crate::web_notes::overlay(out, dir, &p.edit.notes, (sw, sh))?;
        let m = crate::web_notes::turned(sw, sh, -k);
        let mut c = b"Q\n".to_vec();
        c.extend_from_slice(&looks);
        c.extend_from_slice(format!("q 1 0 0 1 {l:.3} {b:.3} cm {} {} {} {} {:.3} {:.3} cm\n", m[0], m[1], m[2], m[3], m[4], m[5]).as_bytes());
        c.extend_from_slice(&ops);
        c.extend_from_slice(b"Q\n");
        let before = out.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
        let after = out.add_object(Stream::new(Dictionary::new(), c));
        let mut contents = vec![Object::Reference(before)];
        match nd.get(b"Contents").ok().cloned() {
            Some(Object::Reference(c)) => match out.get_object(c) {
                Ok(Object::Array(a)) => contents.extend(a.iter().cloned()),
                Ok(Object::Stream(_)) => contents.push(Object::Reference(c)),
                _ => {}
            },
            Some(Object::Array(a)) => contents.extend(a),
            _ => {}
        }
        contents.push(Object::Reference(after));
        nd.set("Contents", Object::Array(contents));
        let mut res = nd.get(b"Resources").ok().and_then(|o| crate::web_notes::dict_of(out, o)).cloned().unwrap_or_default();
        crate::web_notes::add_names(&mut res, out, &names);
        let mut xo = res.get(b"XObject").ok().and_then(|o| crate::web_notes::dict_of(out, o)).cloned().unwrap_or_default();
        for (name, look) in look_names {
            let copy = cp.copy(out, &Object::Reference(look), 0);
            xo.set(name, copy);
        }
        res.set("XObject", Object::Dictionary(xo));
        nd.set("Resources", Object::Dictionary(res));
    }
    nd.set("Rotate", Object::Integer((s.rotate + 90 * turn).rem_euclid(360)));
    if let Some(cut) = p.edit.cut {
        // The cut is of the page as shown: turned by its own /Rotate and the edit's turns.
        let [x, y, w, h] = unturn(cut, s.rotate / 90 + turn);
        let [l, b, r, t] = s.bbox;
        let (bw, bh) = (f64::from(r - l), f64::from(t - b));
        let x0 = f64::from(l) + x * bw;
        let y1 = f64::from(t) - y * bh;
        nd.set("CropBox", real_array([x0 as f32, (y1 - h * bh) as f32, (x0 + w * bw) as f32, y1 as f32]));
    } else {
        nd.set("CropBox", real_array(s.bbox));
    }
    out.objects.insert(new_id, Object::Dictionary(nd));
    Ok(new_id)
}

/// Draws the page scaled down (never up) and centred on `paper` (points; turned to the page's
/// way). Annotations go: they would sit where the page was.
fn fit_page(out: &mut Document, page: ObjectId, paper: (f32, f32)) -> Result<(), String> {
    let d = out.get_dictionary(page).map_err(|e| e.to_string())?.clone();
    let bx = d.get(b"CropBox").ok().or_else(|| d.get(b"MediaBox").ok()).and_then(|o| rect(out, o)).ok_or("a page without a size")?;
    let rot = d.get(b"Rotate").ok().and_then(|o| o.as_i64().ok()).unwrap_or(0).rem_euclid(360) / 90 * 90;
    let mut content = Vec::new();
    for cid in out.get_page_contents(page) {
        let Ok(Object::Stream(s)) = out.get_object(cid) else { continue };
        let c = if s.dict.has(b"Filter") { s.decompressed_content().map_err(|e| format!("a page's contents cannot be read: {e}"))? } else { s.content.clone() };
        content.extend_from_slice(&c);
        content.push(b'\n');
    }
    let resources = d.get(b"Resources").cloned().unwrap_or(Object::Dictionary(Dictionary::new()));
    let form = out.add_object(Stream::new(
        Dictionary::from_iter([
            ("Type", Object::Name(b"XObject".to_vec())),
            ("Subtype", Object::Name(b"Form".to_vec())),
            ("BBox", real_array(bx)),
            ("Resources", resources),
        ]),
        content,
    ));
    let (bw, bh) = (bx[2] - bx[0], bx[3] - bx[1]);
    let (rw, rh) = if rot % 180 == 0 { (bw, bh) } else { (bh, bw) };
    let (pw, ph) = if (rw > rh) == (paper.0 > paper.1) { paper } else { (paper.1, paper.0) };
    let s = (pw / rw).min(ph / rh).min(1.0);
    let (ox, oy) = ((pw - s * rw) / 2.0, (ph - s * rh) / 2.0);
    let (x0, y0) = (bx[0], bx[1]);
    // The form's box, turned clockwise by the page's /Rotate, scaled, moved to the middle.
    let m = match rot {
        90 => [0.0, -s, s, 0.0, ox - s * y0, oy + s * (bw + x0)],
        180 => [-s, 0.0, 0.0, -s, ox + s * (bw + x0), oy + s * (bh + y0)],
        270 => [0.0, s, -s, 0.0, ox + s * (bh + y0), oy - s * x0],
        _ => [s, 0.0, 0.0, s, ox - s * x0, oy - s * y0],
    };
    let draw = format!("q {:.5} {:.5} {:.5} {:.5} {:.3} {:.3} cm /Fm0 Do Q", m[0], m[1], m[2], m[3], m[4], m[5]);
    let content = out.add_object(Stream::new(Dictionary::new(), draw.into_bytes()));
    let p = out.get_dictionary_mut(page).map_err(|e| e.to_string())?;
    for k in [&b"CropBox"[..], b"Rotate", b"Annots", b"BleedBox", b"TrimBox", b"ArtBox"] {
        p.remove(k);
    }
    p.set("MediaBox", real_array([0.0, 0.0, pw, ph]));
    p.set("Contents", Object::Reference(content));
    p.set("Resources", Object::Dictionary(Dictionary::from_iter([("XObject", Object::Dictionary(Dictionary::from_iter([("Fm0", Object::Reference(form))])))])));
    Ok(())
}

/// The pages as one PDF: scans as their pictures, PDF pages as PDF; each fitted to `fit`
/// when given.
pub(crate) fn build_pdf(dir: &Path, pages: &[&Page], fit: Option<(f32, f32)>) -> Result<Vec<u8>, String> {
    let mut out = Document::with_version("1.7");
    let pages_id = out.new_object_id();
    // Each PDF used is read once; its pages are known up front (links between taken pages).
    let mut srcs: HashMap<&str, Document> = HashMap::new();
    for p in pages {
        if let Some(s) = &p.pdf
            && !srcs.contains_key(s.file.as_str())
        {
            srcs.insert(s.file.as_str(), load(&dir.join(&s.file))?);
        }
    }
    let mut copiers: HashMap<&str, Copier<'_>> =
        srcs.iter().map(|(k, d)| (*k, Copier { src: d, map: HashMap::new(), pages: d.get_pages().values().copied().collect() })).collect();
    let mut kids = Vec::new();
    for p in pages {
        let id = match &p.pdf {
            // Boxes over it: the page goes as its picture (the boxes are in it, nothing under them).
            Some(_) if p.is_picture() => add_scan_page(&mut out, pages_id, dir, p)?,
            Some(s) => add_pdf_page(&mut out, pages_id, dir, p, s, copiers.get_mut(s.file.as_str()).expect("loaded"), fit.is_some())?,
            None => add_scan_page(&mut out, pages_id, dir, p)?,
        };
        kids.push(id);
    }
    if let Some(paper) = fit {
        for &k in &kids {
            fit_page(&mut out, k, paper)?;
        }
    }
    out.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter([
            ("Type", Object::Name(b"Pages".to_vec())),
            ("Count", (kids.len() as i64).into()),
            ("Kids", Object::Array(kids.into_iter().map(Object::Reference).collect())),
        ])),
    );
    let cat = out.add_object(Dictionary::from_iter([("Type", Object::Name(b"Catalog".to_vec())), ("Pages", Object::Reference(pages_id))]));
    out.trailer.set("Root", cat);
    out.compress();
    let mut buf = Vec::new();
    out.save_to(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// `pages=0,2,5` → those pages, in that order.
pub(crate) fn pick<'a>(meta: &'a Doc, pages: Option<&str>) -> Result<Vec<&'a Page>, String> {
    match pages.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(meta.pages.iter().collect()),
        Some(s) => s
            .split(',')
            .map(|n| n.trim().parse::<usize>().ok().and_then(|i| meta.pages.get(i)).ok_or_else(|| format!("pages: {n:?} is not a page of this document")))
            .collect(),
    }
}

pub(crate) fn paper(fit: Option<&str>) -> Result<Option<(f32, f32)>, String> {
    match fit.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("none") => Ok(None),
        Some("a4") => Ok(Some(A4)),
        Some("letter") => Ok(Some(LETTER)),
        Some(f) => Err(format!("fit: {f:?} is not a4 or letter")),
    }
}

// ---------------------------------------------------------------------------------------------
// Routes.

#[derive(Deserialize)]
pub struct AtQuery {
    #[serde(default)]
    at: Option<usize>,
    #[serde(default)]
    name: Option<String>,
}

/// Puts `new` into the document (before `at`) and saves it, or removes their files.
fn insert(w: &Web, doc: &str, meta: &mut Doc, at: Option<usize>, new: Vec<Page>) -> Result<(), Response> {
    let at = at.unwrap_or(meta.pages.len()).min(meta.pages.len());
    meta.pages.splice(at..at, new);
    w.scans.save(doc, meta).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub async fn import(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Query(q): Query<AtQuery>, body: Body) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    // The document: this person's, or a new one named after the file.
    let (doc, dir, fresh) = if doc == "new" {
        let id = new_id();
        let Some(d) = w.scans.doc_dir(&id) else { return err(StatusCode::INTERNAL_SERVER_ERROR, "bad document id") };
        w.scans.sweep();
        (id, d, true)
    } else {
        match doc_of(&w, &doc, &who) {
            Ok((d, _)) => (doc, d, false),
            Err(r) => return r,
        }
    };
    let upload = match crate::web::body_to_file(&w.cfg.spool_dir.join("incoming"), "import", body, w.max_body()).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (gs, d2, u2) = (w.cfg.gs.clone(), dir.clone(), upload.clone());
    let made = tokio::task::spawn_blocking(move || import_file(&d2, &gs, &u2)).await;
    let _ = std::fs::remove_file(&upload);
    let new = match made {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            if fresh {
                let _ = std::fs::remove_dir_all(&dir);
            }
            return err(StatusCode::BAD_REQUEST, e);
        }
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let n = new.len();
    let _g = w.scans.lock();
    let mut meta = if fresh {
        let name = q
            .name
            .as_deref()
            .map(|n| n.trim().trim_end_matches(".pdf").trim_end_matches(".PDF"))
            .filter(|n| !n.is_empty())
            .map(|n| n.chars().filter(|c| !c.is_control()).take(120).collect());
        Doc { device: who.device.clone(), user: who.user.clone(), created: inkwell_ipp::now(), name, pages: vec![] }
    } else {
        match w.scans.load(&doc) {
            Some(m) => m,
            None => return err(StatusCode::NOT_FOUND, "no such document"),
        }
    };
    if let Err(r) = insert(&w, &doc, &mut meta, q.at, new) {
        return r;
    }
    tracing::info!(%doc, pages = n, "pages added from a file");
    (StatusCode::CREATED, Json(doc_json(&doc, &meta))).into_response()
}

pub async fn copy(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, n)): UrlPath<(String, usize)>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let _g = w.scans.lock();
    let (dir, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(p) = meta.pages.get(n) else { return err(StatusCode::NOT_FOUND, "no such page") };
    let q = match copy_page(&dir, p) {
        Ok(q) => q,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    match insert(&w, &doc, &mut meta, Some(n + 1), vec![q]) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(r) => r,
    }
}

pub async fn blank(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Query(q): Query<AtQuery>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let _g = w.scans.lock();
    let (dir, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let p = match blank_page(&dir, A4) {
        Ok(p) => p,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    match insert(&w, &doc, &mut meta, q.at, vec![p]) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveBody {
    pages: Vec<usize>,
}

pub async fn remove(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Json(b): Json<RemoveBody>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let _g = w.scans.lock();
    let (dir, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let gone: HashSet<usize> = b.pages.iter().copied().collect();
    if gone.is_empty() || gone.iter().any(|&i| i >= meta.pages.len()) {
        return err(StatusCode::BAD_REQUEST, "pages: pages of this document");
    }
    let mut keep = Vec::new();
    for (i, p) in std::mem::take(&mut meta.pages).into_iter().enumerate() {
        if gone.contains(&i) {
            for f in [Some(&p.file), p.base.as_ref(), p.raw.as_ref()].into_iter().flatten() {
                crate::web_scan::remove_page_files(&dir, f);
            }
        } else {
            keep.push(p);
        }
    }
    meta.pages = keep;
    prune_sources(&dir, &meta);
    match w.scans.save(&doc, &meta) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn gs() -> Option<PathBuf> {
        let p = PathBuf::from("/usr/bin/gs");
        p.exists().then_some(p)
    }

    /// A two-page PDF made by Ghostscript, the second page turned by /Rotate 90.
    fn two_pages(dir: &Path) -> PathBuf {
        let a = dir.join("a.pdf");
        let ps = "<</PageSize [595 842]>> setpagedevice /Helvetica findfont 40 scalefont setfont 50 700 moveto (One) show showpage 50 700 moveto (Two) show showpage";
        let st = std::process::Command::new("gs")
            .args(["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=pdfwrite", "-o"])
            .arg(&a)
            .args(["-c", ps])
            .status()
            .unwrap();
        assert!(st.success());
        let mut d = Document::load(&a).unwrap();
        let p2 = d.get_pages()[&2];
        d.get_dictionary_mut(p2).unwrap().set("Rotate", 90);
        d.save(&a).unwrap();
        a
    }

    #[test]
    fn a_cut_is_undone_through_the_turns() {
        // A cut of the left half of a page shown turned once: the top half of the page.
        assert_eq!(unturn([0.0, 0.0, 0.5, 1.0], 1), [0.0, 0.5, 1.0, 0.5]);
        assert_eq!(unturn([0.1, 0.2, 0.3, 0.4], 4), [0.1, 0.2, 0.3, 0.4]);
        let c = [0.1, 0.2, 0.3, 0.4];
        let back = unturn(crate::web_scan::Edit { cut: Some(c), ..Default::default() }.turned(3).cut.unwrap(), 3);
        assert!(back.iter().zip(c).all(|(a, b)| (a - b).abs() < 1e-9), "{back:?}");
    }

    #[test]
    fn a_pdf_comes_in_and_goes_out_as_pdf() {
        let Some(gs) = gs() else { return };
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("doc");
        let up = two_pages(t.path());
        let pages = import_file(&dir, &gs, &up).unwrap();
        assert_eq!(pages.len(), 2);
        let (a, b) = (&pages[0], &pages[1]);
        assert_eq!((a.width, a.height), (1240, 1754), "A4 at 150 dpi");
        assert_eq!((b.width, b.height), (1754, 1240), "the turned page is drawn turned");
        assert_eq!(b.pdf.as_ref().unwrap().rotate, 90);
        // Out: page 2 first, turned once more and cut; page 1 again.
        let mut b2 = b.clone();
        b2.edit.turn = 1;
        b2.edit.cut = Some([0.0, 0.0, 0.5, 1.0]);
        let pdf = build_pdf(&dir, &[&b2, a, a], None).unwrap();
        let d = Document::load_mem(&pdf).unwrap();
        let ps = d.get_pages();
        assert_eq!(ps.len(), 3);
        let first = d.get_dictionary(ps[&1]).unwrap();
        assert_eq!(first.get(b"Rotate").unwrap().as_i64().unwrap(), 180);
        let crop = rect(&d, first.get(b"CropBox").unwrap()).unwrap();
        // Shown turned 180°, its left half is the page's right half.
        assert!((crop[0] - 297.5).abs() < 1.0 && (crop[2] - 595.0).abs() < 1.0 && crop[1].abs() < 1.0 && (crop[3] - 842.0).abs() < 1.0, "{crop:?}");
        // The text is still text.
        assert!(d.get_page_content(ps[&2]).windows(2).any(|w| w == b"Tj" || w == b"TJ"));
        // Fitted to Letter: every page Letter, the content drawn through a form.
        let fitted = Document::load_mem(&build_pdf(&dir, &[a, &b2], Some(LETTER)).unwrap()).unwrap();
        for (_, id) in fitted.get_pages() {
            let p = fitted.get_dictionary(id).unwrap();
            let m = rect(&fitted, p.get(b"MediaBox").unwrap()).unwrap();
            assert!((m[2] - 612.0).abs() < 0.5 && (m[3] - 792.0).abs() < 0.5 || (m[2] - 792.0).abs() < 0.5 && (m[3] - 612.0).abs() < 0.5, "{m:?}");
            assert!(String::from_utf8_lossy(&fitted.get_page_content(id)).contains("/Fm0 Do"));
        }
    }

    #[test]
    fn a_pdf_page_with_a_box_goes_as_its_picture() {
        let Some(gs) = gs() else { return };
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("doc");
        let up = two_pages(t.path());
        let pages = import_file(&dir, &gs, &up).unwrap();
        let mut a = pages[0].clone();
        let raw = draw_flat(&dir, &gs, a.pdf.as_ref().unwrap(), "pflat").unwrap();
        let j = std::fs::read(dir.join(&raw)).unwrap();
        assert_eq!(inkwell_escl::pdf::jpeg_size(&j).map(|s| (s.0, s.1)), Some((2479, 3508)), "595×842 pt at 300 dpi");
        // With a box, the page is the picture: no text left in it.
        a.edit.marks = vec![crate::web_scan::Mark { ink: crate::web_scan::Ink::Black, r: [0.0, 0.0, 1.0, 0.3] }];
        let d = Document::load_mem(&build_pdf(&dir, &[&a, &pages[1]], None).unwrap()).unwrap();
        let ps = d.get_pages();
        let first = d.get_page_content(ps[&1]);
        assert!(String::from_utf8_lossy(&first).contains("/Im0 Do") && !first.windows(2).any(|w| w == b"Tj" || w == b"TJ"));
        assert!(d.get_page_content(ps[&2]).windows(2).any(|w| w == b"Tj" || w == b"TJ"), "the other page is still PDF");
    }

    #[test]
    fn pictures_blanks_and_copies() {
        let Some(gs) = gs() else { return };
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("doc");
        let jpg = t.path().join("x.jpg");
        std::fs::write(&jpg, inkwell_escl::encode_jpeg(&vec![128u8; 300 * 200 * 3], Frame { width: 300, height: 200, channels: 3 }, 72).unwrap()).unwrap();
        let p = import_file(&dir, &gs, &jpg).unwrap().remove(0);
        assert!(p.pdf.is_none() && p.raw.is_some() && p.dpi == 72, "a small picture keeps its size: {}", p.dpi);
        let b = blank_page(&dir, A4).unwrap();
        let c = copy_page(&dir, &b).unwrap();
        assert_ne!(c.file, b.file);
        assert_eq!(c.pdf, b.pdf);
        let pdf = Document::load_mem(&build_pdf(&dir, &[&p, &b, &c], Some(A4)).unwrap()).unwrap();
        assert_eq!(pdf.get_pages().len(), 3);
        // A PDF no page uses goes.
        let meta = Doc { pages: vec![p.clone()], ..Default::default() };
        prune_sources(&dir, &meta);
        assert!(!dir.join(&b.pdf.unwrap().file).exists());
        let text = std::fs::write(t.path().join("t.txt"), "hello");
        assert!(text.is_ok() && import_file(&dir, &gs, &t.path().join("t.txt")).is_err());
    }

    #[test]
    fn picks_and_papers() {
        let meta = Doc { pages: vec![Page { file: "a".into(), ..Default::default() }, Page { file: "b".into(), ..Default::default() }], ..Default::default() };
        let f = |s| pick(&meta, s).map(|v| v.iter().map(|p| p.file.clone()).collect::<Vec<_>>());
        assert_eq!(f(Some("1,0")).unwrap(), ["b", "a"]);
        assert_eq!(f(None).unwrap(), ["a", "b"]);
        assert!(f(Some("2")).is_err());
        assert_eq!(paper(Some("a4")).unwrap(), Some(A4));
        assert!(paper(Some("a3")).is_err());
    }
}

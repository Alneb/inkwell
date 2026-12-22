//! What a person adds on a page (the Okular part of the scan editor): text, highlights, pen
//! strokes, a signature picture, and the values typed into a PDF form's fields.
//!
//! A [`Note`] sits in a box of the turned page before the cut, like a black-out box, and turns
//! with the page. All of them are drawn by one piece of code, as PDF operators ([`overlay`]):
//! - on a page from a PDF they go into the delivered PDF as they are (text stays text, lines
//!   stay lines), over the page's own contents;
//! - in the page's picture (a scan as delivered, and the preview of every page) Ghostscript
//!   draws the same operators over it ([`draw_over`]), so both look the same.
//!
//! Text is Helvetica, which every PDF reader has: Western European letters only
//! ([`win_ansi`]); a letter it lacks is refused by name, never dropped.
//!
//! Form fields (`GET /api/docs/{doc}/pages/{n}/fields`): the page's fillable fields. A value is a
//! note that names its field; in the delivered PDF that field is then part of the page (its own
//! look, then the value), no longer a field.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use inkwell_scan::Frame;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::web::{Web, err};
use crate::web_pdf::{PdfSrc, rect};
use crate::web_scan::{doc_of, new_id};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<std::net::SocketAddr>;

const MAX_NOTES: usize = 500;
const MAX_TEXT: usize = 5000;
const MAX_POINTS: usize = 5000;
/// A signature picture, at most.
const MAX_IMAGE_BYTES: usize = 8 << 20;
const MAX_IMAGE_SIDE: u32 = 4000;
/// Text lines are this far apart, and the first one's foot this far down, in text sizes (as a
/// browser sets Helvetica at `line-height: 1.2`, so the editor and the page agree).
const LEADING: f64 = 1.2;
const ASCENT: f64 = 0.9465;
/// A form field's text starts this far in, points.
const FIELD_PAD: f64 = 2.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// Left, top, width, height as parts (0–1) of the turned page, before the cut.
    pub r: [f64; 4],
    /// Quarter turns clockwise of the page since the note was made (it turned with it).
    #[serde(default)]
    pub turn: u8,
    /// The form field this is the value of (its object number in the PDF).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// White under it: the field held another value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cover: bool,
    #[serde(flatten)]
    pub shape: Shape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Shape {
    /// Lines as written (`\n`), from the box's top left; `size` in points.
    Text { text: String, size: f64, color: String },
    /// The box tinted, what is under it still readable.
    Highlight { color: String },
    /// One stroke of the pen: points as parts of the box; `width` in points.
    Ink { points: Vec<[f64; 2]>, width: f64, color: String },
    /// A picture (PNG) of the document's folder, filling the box.
    Image { file: String },
    /// A ticked box: a cross.
    Check { color: String },
}

/// `#rrggbb` as three parts 0–1.
fn colour(s: &str) -> Option<[f64; 3]> {
    let h = s.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([16, 8, 0].map(|s| f64::from(v >> s & 255) / 255.0))
}

/// The text in the encoding Helvetica is used with (WinAnsi, Windows-1252), or the first letter
/// it does not have.
fn win_ansi(s: &str) -> Result<Vec<u8>, char> {
    const HIGH: [char; 32] = [
        '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ',
        '\0', 'ž', 'Ÿ',
    ];
    s.chars()
        .map(|c| match c {
            '\t' => Ok(b' '),
            ' '..='~' | '\u{a0}'..='ÿ' => Ok(c as u32 as u8),
            '\0' => Err(c),
            _ => HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i as u8).ok_or(c),
        })
        .collect()
}

/// Whether `file` is a note picture's name (and nothing else in, or out of, the folder).
fn image_name(file: &str) -> bool {
    file.strip_prefix('n').and_then(|f| f.strip_suffix(".png")).is_some_and(|f| f.len() == 12 && f.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Checks the notes a person sent, or says what is wrong.
pub(crate) fn check(notes: &[Note], dir: &Path) -> Result<(), String> {
    if notes.len() > MAX_NOTES {
        return Err(format!("at most {MAX_NOTES} notes on a page"));
    }
    let within = |v: f64, lo: f64, hi: f64| v.is_finite() && (lo..=hi).contains(&v);
    let tint = |c: &str| colour(c).map(|_| ()).ok_or_else(|| format!("note: {c:?} is not a colour (#rrggbb)"));
    for n in notes {
        let [x, y, w, h] = n.r;
        // A note may hang over the page's edge a little (a wide text at the side).
        if !(within(x, -1.0, 1.0) && within(y, -1.0, 1.0) && within(w, 0.0001, 2.0) && within(h, 0.0001, 2.0)) || n.turn > 3 {
            return Err("note: a box on the page, in parts of it".into());
        }
        match &n.shape {
            Shape::Text { text, size, color } => {
                tint(color)?;
                if !within(*size, 3.0, 300.0) || text.chars().count() > MAX_TEXT {
                    return Err(format!("text: 3 to 300 points, at most {MAX_TEXT} letters"));
                }
                for l in text.lines() {
                    win_ansi(l).map_err(|c| format!("text: the letter {c:?} cannot be written (Western European letters only)"))?;
                }
            }
            Shape::Highlight { color } | Shape::Check { color } => tint(color)?,
            Shape::Ink { points, width, color } => {
                tint(color)?;
                if points.is_empty() || points.len() > MAX_POINTS || !within(*width, 0.1, 100.0) || points.iter().flatten().any(|v| !within(*v, -0.01, 1.01)) {
                    return Err("pen: points inside its box, 0.1 to 100 points wide".into());
                }
            }
            Shape::Image { file } => {
                if !image_name(file) || !dir.join(file).is_file() {
                    return Err("the picture is not here any more: add it again".into());
                }
            }
        }
    }
    Ok(())
}

/// The note pictures these notes use.
pub(crate) fn images(notes: &[Note]) -> impl Iterator<Item = &String> {
    notes.iter().filter_map(|n| match &n.shape {
        Shape::Image { file } => Some(file),
        _ => None,
    })
}

// ---------------------------------------------------------------------------------------------
// Drawing.

type Matrix = [f64; 6];

/// From a `w`×`h` sheet (points, y up) to the same sheet turned `q` quarters clockwise, its
/// lower left corner back at 0, 0.
pub(crate) fn turned(w: f64, h: f64, q: i64) -> Matrix {
    match q.rem_euclid(4) {
        1 => [0.0, -1.0, 1.0, 0.0, 0.0, w],
        2 => [-1.0, 0.0, 0.0, -1.0, w, h],
        3 => [0.0, 1.0, -1.0, 0.0, h, 0.0],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    }
}

fn apply(m: Matrix, x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// What the overlay's operators name: goes into the page's resources.
#[derive(Default)]
pub(crate) struct Names {
    pub font: Option<ObjectId>,
    pub gs: Option<ObjectId>,
    pub images: Vec<(String, ObjectId)>,
}

/// The notes as PDF operators on a page `w`×`h` points as shown before the cut (origin at its
/// lower left).
pub(crate) fn overlay(out: &mut Document, dir: &Path, notes: &[Note], (w, h): (f64, f64)) -> Result<(Vec<u8>, Names), String> {
    use std::fmt::Write;
    let mut c: Vec<u8> = Vec::new();
    let mut names = Names::default();
    let rgb = |s: &str, op: &str| colour(s).map(|[r, g, b]| format!("{r:.3} {g:.3} {b:.3} {op} ")).unwrap_or_default();
    for n in notes {
        let q = i64::from(n.turn);
        // The sheet as it was when the note was made: the note is upright there.
        let (w0, h0) = if q % 2 == 0 { (w, h) } else { (h, w) };
        let [x, y, nw, nh] = crate::web_pdf::unturn(n.r, q);
        let (bx, by, bw, bh) = (x * w0, h0 - (y + nh) * h0, nw * w0, nh * h0);
        let m = turned(w0, h0, q);
        let mut s = format!("q {:.4} {:.4} {:.4} {:.4} {:.3} {:.3} cm ", m[0], m[1], m[2], m[3], m[4], m[5]);
        if n.cover {
            // Inside the field's border.
            let i = (bw.min(bh) * 0.08).min(1.5);
            let _ = write!(s, "1 1 1 rg {:.3} {:.3} {:.3} {:.3} re f ", bx + i, by + i, bw - 2.0 * i, bh - 2.0 * i);
        }
        c.extend_from_slice(s.as_bytes());
        let mut s = String::new();
        match &n.shape {
            Shape::Text { text, size, color } => {
                names.font.get_or_insert_with(|| {
                    out.add_object(Dictionary::from_iter([
                        ("Type", Object::Name(b"Font".to_vec())),
                        ("Subtype", Object::Name(b"Type1".to_vec())),
                        ("BaseFont", Object::Name(b"Helvetica".to_vec())),
                        ("Encoding", Object::Name(b"WinAnsiEncoding".to_vec())),
                    ]))
                });
                // In a form's field: a little in from its side, and one line in its middle.
                let (mut left, mut top) = (bx, by + bh - ASCENT * size);
                if n.field.is_some() {
                    left += FIELD_PAD;
                    if text.lines().count() < 2 && bh < 3.0 * size {
                        top = by + (bh + LEADING * size) / 2.0 - ASCENT * size;
                    }
                }
                let _ = write!(s, "BT {}/IwF {size:.2} Tf {:.3} TL {left:.3} {top:.3} Td ", rgb(color, "rg"), LEADING * size);
                for l in text.lines() {
                    let bytes = win_ansi(l).map_err(|ch| format!("text: the letter {ch:?} cannot be written"))?;
                    s.push('<');
                    bytes.iter().for_each(|b| {
                        let _ = write!(s, "{b:02x}");
                    });
                    s.push_str("> Tj T* ");
                }
                s.push_str("ET ");
            }
            Shape::Highlight { color } => {
                names.gs.get_or_insert_with(|| {
                    out.add_object(Dictionary::from_iter([("Type", Object::Name(b"ExtGState".to_vec())), ("BM", Object::Name(b"Multiply".to_vec()))]))
                });
                let _ = write!(s, "/IwM gs {}{bx:.3} {by:.3} {bw:.3} {bh:.3} re f ", rgb(color, "rg"));
            }
            Shape::Ink { points, width, color } => {
                let _ = write!(s, "1 J 1 j {width:.2} w {}", rgb(color, "RG"));
                let p: Vec<(f64, f64)> = points.iter().map(|[px, py]| (bx + px * bw, by + bh - py * bh)).collect();
                let _ = write!(s, "{:.2} {:.2} m ", p[0].0, p[0].1);
                // Through the middles between points, each point pulling the curve (as the editor
                // draws it): a hand's line, not corners.
                for k in 1..p.len().saturating_sub(1) {
                    let (a, b) = (p[k], p[k + 1]);
                    let from = if k == 1 { p[0] } else { ((p[k - 1].0 + a.0) / 2.0, (p[k - 1].1 + a.1) / 2.0) };
                    let to = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
                    let third = |e: (f64, f64)| (e.0 + (a.0 - e.0) * 2.0 / 3.0, e.1 + (a.1 - e.1) * 2.0 / 3.0);
                    let (c1, c2) = (third(from), third(to));
                    let _ = write!(s, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c ", c1.0, c1.1, c2.0, c2.1, to.0, to.1);
                }
                // The last point; a tap is a dot.
                let l = p[p.len() - 1];
                let _ = write!(s, "{:.2} {:.2} l S ", l.0, l.1);
            }
            Shape::Image { file } => {
                let name = match names.images.iter().position(|(f, _)| f == file) {
                    Some(i) => i,
                    None => {
                        if !image_name(file) {
                            return Err("bad picture name".into());
                        }
                        let bytes = std::fs::read(dir.join(file)).map_err(|e| format!("the picture of a note: {e}"))?;
                        names.images.push((file.clone(), add_png(out, &bytes)?));
                        names.images.len() - 1
                    }
                };
                let _ = write!(s, "{bw:.3} 0 0 {bh:.3} {bx:.3} {by:.3} cm /IwI{name} Do ");
            }
            Shape::Check { color } => {
                let side = bw.min(bh) * 0.6;
                let (cx, cy) = (bx + bw / 2.0, by + bh / 2.0);
                let d = side / 2.0;
                let _ = write!(
                    s,
                    "1 J {:.2} w {}{:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} m {:.2} {:.2} l S ",
                    (side * 0.14).max(0.6),
                    rgb(color, "RG"),
                    cx - d,
                    cy - d,
                    cx + d,
                    cy + d,
                    cx - d,
                    cy + d,
                    cx + d,
                    cy - d
                );
            }
        }
        s.push_str("Q\n");
        c.extend_from_slice(s.as_bytes());
    }
    Ok((c, names))
}

/// A PNG as colour and grey levels of opacity.
fn read_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, Vec<u8>), String> {
    let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), png::Limits { bytes: 128 << 20 });
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let (w, h) = (r.info().width, r.info().height);
    if w == 0 || h == 0 || w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE {
        return Err(format!("at most {MAX_IMAGE_SIDE} × {MAX_IMAGE_SIDE} dots"));
    }
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let px = &buf[..info.buffer_size()];
    let n = info.color_type.samples();
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let mut alpha = Vec::with_capacity((w * h) as usize);
    for p in px.chunks_exact(n) {
        match n {
            1 | 2 => rgb.extend_from_slice(&[p[0]; 3]),
            _ => rgb.extend_from_slice(&p[..3]),
        }
        alpha.push(if n % 2 == 0 { p[n - 1] } else { 255 });
    }
    Ok((w, h, rgb, alpha))
}

fn image_stream(w: u32, h: u32, space: &str, data: Vec<u8>) -> Stream {
    Stream::new(
        Dictionary::from_iter([
            ("Type", Object::Name(b"XObject".to_vec())),
            ("Subtype", Object::Name(b"Image".to_vec())),
            ("Width", i64::from(w).into()),
            ("Height", i64::from(h).into()),
            ("ColorSpace", Object::Name(space.as_bytes().to_vec())),
            ("BitsPerComponent", 8.into()),
        ]),
        data,
    )
}

fn add_png(out: &mut Document, bytes: &[u8]) -> Result<ObjectId, String> {
    let (w, h, rgb, alpha) = read_png(bytes).map_err(|e| format!("the picture cannot be read: {e}"))?;
    let mask = out.add_object(image_stream(w, h, "DeviceGray", alpha));
    let mut s = image_stream(w, h, "DeviceRGB", rgb);
    s.dict.set("SMask", Object::Reference(mask));
    Ok(out.add_object(s))
}

/// Adds the overlay's names to a page's resources.
pub(crate) fn add_names(res: &mut Dictionary, out: &Document, names: &Names) {
    let mut put = |kind: &str, name: String, id: ObjectId| {
        // The page's own dictionary may be shared with other pages: a copy gets the name.
        let mut d = res.get(kind.as_bytes()).ok().and_then(|o| dict_of(out, o)).cloned().unwrap_or_default();
        d.set(name, Object::Reference(id));
        res.set(kind, Object::Dictionary(d));
    };
    if let Some(f) = names.font {
        put("Font", "IwF".into(), f);
    }
    if let Some(g) = names.gs {
        put("ExtGState", "IwM".into(), g);
    }
    for (i, (_, id)) in names.images.iter().enumerate() {
        put("XObject", format!("IwI{i}"), *id);
    }
}

pub(crate) fn dict_of<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Dictionary> {
    match o {
        Object::Reference(id) => doc.get_object(*id).ok().and_then(|o| dict_of(doc, o)),
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

/// The page's picture with the notes over it, in colour.
pub(crate) fn draw_over(dir: &Path, gs: &Path, f: Frame, px: Vec<u8>, dpi: u32, notes: &[Note]) -> Result<(Frame, Vec<u8>), String> {
    let dpi = dpi.max(1);
    let (w, h) = (f64::from(f.width) * 72.0 / f64::from(dpi), f64::from(f.height) * 72.0 / f64::from(dpi));
    let mut d = Document::with_version("1.5");
    let (ops, names) = overlay(&mut d, dir, notes, (w, h))?;
    let img = d.add_object(image_stream(f.width, f.height, if f.channels == 1 { "DeviceGray" } else { "DeviceRGB" }, px));
    let mut res = Dictionary::from_iter([("XObject", Object::Dictionary(Dictionary::from_iter([("Im0", Object::Reference(img))])))]);
    add_names(&mut res, &d, &names);
    let mut c = format!("q {w:.4} 0 0 {h:.4} 0 0 cm /Im0 Do Q\n").into_bytes();
    c.extend_from_slice(&ops);
    crate::web_pdf::one_page(&mut d, (w as f32, h as f32), res, c);
    let work = dir.join(format!("notes-{}", &new_id()[..12]));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let r = (|| {
        let (pdf, ppm) = (work.join("page.pdf"), work.join("page.ppm"));
        d.save(&pdf).map_err(|e| e.to_string())?;
        let argv: Vec<String> = [gs.display().to_string()]
            .into_iter()
            .chain(
                ["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=ppmraw", "-dTextAlphaBits=4", "-dGraphicsAlphaBits=4", "-dFIXEDMEDIA", "-dNOINTERPOLATE"]
                    .map(String::from),
            )
            .chain([format!("-r{dpi}"), format!("-g{}x{}", f.width, f.height), format!("-sOutputFile={}", ppm.display()), pdf.display().to_string()])
            .collect();
        let run = inkwell_pipeline::proc::Run { argv: &argv, env: &[], stdin: None, stdout: None, timeout: Duration::from_secs(90), cancel: None };
        inkwell_pipeline::proc::run_ok(&run, |l| tracing::debug!(gs = l)).map_err(|e| format!("the page could not be drawn: {e}"))?;
        let mut out = Vec::new();
        std::fs::File::open(&ppm).and_then(|mut p| p.read_to_end(&mut out)).map_err(|e| e.to_string())?;
        let want = (f.width * f.height * 3) as usize;
        // `P6`, a comment, the size, 255, then the pixels: they are the end of the file.
        if !out.starts_with(b"P6") || out.len() < want {
            return Err("the page could not be drawn".to_string());
        }
        Ok(out.split_off(out.len() - want))
    })();
    let _ = std::fs::remove_dir_all(&work);
    Ok((Frame { channels: 3, ..f }, r?))
}

// ---------------------------------------------------------------------------------------------
// Form fields.

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Field {
    /// Its object number in the PDF.
    pub id: String,
    /// What it asks for, as the form says it.
    pub name: String,
    /// `text`, `check` or `choice`.
    pub kind: &'static str,
    /// On the turned page before the cut, as a note's.
    pub r: [f64; 4],
    pub turn: u8,
    pub value: String,
    /// Radio buttons that go together: ticking one unticks the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// A ticked box.
    pub on: bool,
    pub multiline: bool,
    pub options: Vec<String>,
    /// The text size the form asks for, points; 0: as fits.
    pub size: f64,
}

/// A field attribute, from the widget or the field above it.
fn up<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    let mut d = d;
    for _ in 0..16 {
        if let Ok(v) = d.get(key) {
            return match v {
                Object::Reference(id) => doc.get_object(*id).ok(),
                v => Some(v),
            };
        }
        d = dict_of(doc, d.get(b"Parent").ok()?)?;
    }
    None
}

/// A PDF text string: UTF-16 with its mark, UTF-8 with its mark, else (nearly) Latin-1.
fn text_of(o: &Object) -> String {
    let b = match o {
        Object::String(b, _) | Object::Name(b) => b.as_slice(),
        _ => return String::new(),
    };
    match b {
        [0xfe, 0xff, r @ ..] => String::from_utf16_lossy(&r.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        [0xef, 0xbb, 0xbf, r @ ..] => String::from_utf8_lossy(r).into_owned(),
        b => b.iter().map(|&c| c as char).collect(),
    }
}

fn resolved<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(id) => doc.get_object(*id).unwrap_or(o),
        o => o,
    }
}

/// The page's form widgets that are shown: their object and dictionary.
pub(crate) fn widgets(doc: &Document, page: ObjectId) -> Vec<(ObjectId, &Dictionary)> {
    let Some(annots) = doc.get_dictionary(page).ok().and_then(|p| p.get(b"Annots").ok()).and_then(|a| resolved(doc, a).as_array().ok()) else {
        return Vec::new();
    };
    annots
        .iter()
        .filter_map(|a| Some((a.as_reference().ok()?, dict_of(doc, a)?)))
        .filter(|(_, d)| d.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Widget"))
        // Hidden, or not to be viewed.
        .filter(|(_, d)| d.get(b"F").and_then(Object::as_i64).unwrap_or(0) & (2 | 32) == 0)
        .collect()
}

fn fields_of(doc: &Document, page: ObjectId, s: &PdfSrc, turn: u8) -> Vec<Field> {
    let (pw, ph) = (f64::from(s.bbox[2] - s.bbox[0]), f64::from(s.bbox[3] - s.bbox[1]));
    let q = s.rotate / 90;
    let m = turned(pw, ph, q);
    let (sw, sh) = if q % 2 == 0 { (pw, ph) } else { (ph, pw) };
    let mut out = Vec::new();
    for (id, d) in widgets(doc, page) {
        let flags = up(doc, d, b"Ff").and_then(|o| o.as_i64().ok()).unwrap_or(0);
        let kind = match up(doc, d, b"FT").and_then(|o| o.as_name().ok()) {
            Some(b"Tx") => "text",
            Some(b"Ch") => "choice",
            // Not a push button.
            Some(b"Btn") if flags & 0x1_0000 == 0 => "check",
            _ => continue,
        };
        let Some(b) = d.get(b"Rect").ok().and_then(|o| rect(doc, o)) else { continue };
        if flags & 1 != 0 {
            continue; // read only
        }
        let (x0, y0) = apply(m, f64::from(b[0] - s.bbox[0]), f64::from(b[1] - s.bbox[1]));
        let (x1, y1) = apply(m, f64::from(b[2] - s.bbox[0]), f64::from(b[3] - s.bbox[1]));
        let r = [x0.min(x1) / sw, 1.0 - y0.max(y1) / sh, (x1 - x0).abs() / sw, (y1 - y0).abs() / sh];
        if r[2] <= 0.0 || r[3] <= 0.0 || r[0] >= 1.0 || r[1] >= 1.0 || r[0] + r[2] <= 0.0 || r[1] + r[3] <= 0.0 {
            continue; // off the visible page
        }
        // Turned with the page as edited.
        let e = crate::web_scan::Edit { cut: Some(r), ..Default::default() }.turned(turn);
        let options = up(doc, d, b"Opt")
            .and_then(|o| o.as_array().ok())
            .map(|a| {
                a.iter()
                    .map(|o| match resolved(doc, o) {
                        // [what is stored, what is shown]
                        Object::Array(p) => p.last().map(|o| text_of(resolved(doc, o))).unwrap_or_default(),
                        o => text_of(o),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let name = up(doc, d, b"TU").map(text_of).filter(|s| !s.trim().is_empty()).or_else(|| up(doc, d, b"T").map(text_of)).unwrap_or_default();
        // `/Helv 10 Tf 0 g`
        let da = up(doc, d, b"DA").map(text_of).unwrap_or_default();
        let words: Vec<&str> = da.split_whitespace().collect();
        let size = words
            .iter()
            .position(|w| *w == "Tf")
            .and_then(|i| words.get(i.checked_sub(1)?))
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite())
            .unwrap_or(0.0);
        out.push(Field {
            id: format!("{} {}", id.0, id.1),
            name,
            kind,
            r: e.cut.unwrap_or(r),
            turn: e.turn,
            value: if kind == "check" { String::new() } else { up(doc, d, b"V").map(text_of).unwrap_or_default() },
            group: d.get(b"Parent").and_then(Object::as_reference).ok().filter(|_| kind == "check" && flags & 0x8000 != 0).map(|p| p.0.to_string()),
            on: kind == "check" && d.get(b"AS").and_then(Object::as_name).is_ok_and(|n| n != b"Off"),
            multiline: kind == "text" && flags & 0x1000 != 0,
            options,
            size,
        });
    }
    out
}

/// Turns the form fields `which` picks into part of the page: their looks as drawing operators
/// (in the page's own space), and the names those use. Returns the widgets taken.
pub(crate) fn flatten(doc: &Document, page: ObjectId, which: &dyn Fn(&str) -> bool) -> (Vec<u8>, Vec<(String, ObjectId)>, HashSet<ObjectId>) {
    let (mut ops, mut names, mut gone) = (String::new(), Vec::new(), HashSet::new());
    for (id, d) in widgets(doc, page) {
        if !which(&format!("{} {}", id.0, id.1)) {
            continue;
        }
        gone.insert(id);
        let normal = d.get(b"AP").ok().and_then(|o| dict_of(doc, o)).and_then(|ap| ap.get(b"N").ok());
        // One look, or one for each state (a tick box).
        let look = match normal {
            Some(n) if matches!(resolved(doc, n), Object::Stream(_)) => n.as_reference().ok(),
            Some(n) => dict_of(doc, n).zip(d.get(b"AS").and_then(Object::as_name).ok()).and_then(|(m, s)| m.get(s).ok()).and_then(|o| o.as_reference().ok()),
            None => None,
        };
        let (Some(look), Some(r)) = (look, d.get(b"Rect").ok().and_then(|o| rect(doc, o))) else { continue };
        let Some(form) = doc.get_object(look).ok().and_then(|o| o.as_stream().ok()) else { continue };
        let Some(b) = form.dict.get(b"BBox").ok().and_then(|o| rect(doc, o)) else { continue };
        let num = |o: &Object| match o {
            Object::Integer(i) => *i as f64,
            Object::Real(r) => f64::from(*r),
            _ => 0.0,
        };
        let m: Matrix = form
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|o| resolved(doc, o).as_array().ok())
            .filter(|a| a.len() == 6)
            .map_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], |a| std::array::from_fn(|i| num(&a[i])));
        // Its box, as its matrix places it, onto the field's rectangle (PDF 32000, 12.5.5).
        let c: Vec<(f64, f64)> = [(0, 1), (2, 1), (2, 3), (0, 3)].iter().map(|&(i, j)| apply(m, f64::from(b[i]), f64::from(b[j]))).collect();
        let lo = |f: fn(&(f64, f64)) -> f64| c.iter().map(f).fold(f64::INFINITY, f64::min);
        let hi = |f: fn(&(f64, f64)) -> f64| c.iter().map(f).fold(f64::NEG_INFINITY, f64::max);
        let (x0, x1, y0, y1) = (lo(|p| p.0), hi(|p| p.0), lo(|p| p.1), hi(|p| p.1));
        if x1 - x0 <= 0.0 || y1 - y0 <= 0.0 {
            continue;
        }
        let (sx, sy) = (f64::from(r[2] - r[0]) / (x1 - x0), f64::from(r[3] - r[1]) / (y1 - y0));
        let name = format!("IwW{}", names.len());
        ops.push_str(&format!("q {sx:.5} 0 0 {sy:.5} {:.3} {:.3} cm /{name} Do Q\n", f64::from(r[0]) - sx * x0, f64::from(r[1]) - sy * y0));
        names.push((name, look));
    }
    (ops.into_bytes(), names, gone)
}

// ---------------------------------------------------------------------------------------------
// Routes.

/// `GET /api/docs/{doc}/pages/{n}/fields`: the page's fillable form fields.
pub async fn fields(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, n)): UrlPath<(String, usize)>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (dir, meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(p) = meta.pages.get(n).cloned() else { return err(StatusCode::NOT_FOUND, "no such page") };
    let r = tokio::task::spawn_blocking(move || -> Result<Vec<Field>, String> {
        let Some(s) = &p.pdf else { return Ok(vec![]) };
        let d = crate::web_pdf::load(&dir.join(&s.file))?;
        let id = *d.get_pages().get(&s.page).ok_or("the page is missing from its PDF")?;
        Ok(fields_of(&d, id, s, p.edit.turn))
    })
    .await;
    match r {
        Ok(Ok(f)) => Json(json!({ "fields": f })).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `GET /api/docs/{doc}/images/{file}`: a note's picture, for the editor.
pub async fn get_image(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((doc, file)): UrlPath<(String, String)>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let dir = match doc_of(&w, &doc, &who) {
        Ok((d, _)) => d,
        Err(r) => return r,
    };
    if !image_name(&file) {
        return err(StatusCode::NOT_FOUND, "no such picture");
    }
    match tokio::fs::read(dir.join(&file)).await {
        Ok(b) => ([("content-type", "image/png"), ("cache-control", "private, max-age=86400"), ("x-content-type-options", "nosniff")], b).into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "no such picture"),
    }
}

/// `POST /api/docs/{doc}/images`: a PNG (a signature) for a note; answers `{file, width, height}`.
pub async fn image(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, body: Body) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let dir = match doc_of(&w, &doc, &who) {
        Ok((d, _)) => d,
        Err(r) => return r,
    };
    let Ok(b) = axum::body::to_bytes(body, MAX_IMAGE_BYTES).await else {
        return err(StatusCode::PAYLOAD_TOO_LARGE, format!("a picture of at most {} MB", MAX_IMAGE_BYTES >> 20));
    };
    let r = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let (w, h, ..) = read_png(&b).map_err(|e| format!("this PNG picture cannot be read: {e}"))?;
        let file = format!("n{}.png", &new_id()[..12]);
        std::fs::write(dir.join(&file), &b).map_err(|e| e.to_string())?;
        Ok(json!({ "file": file, "width": w, "height": h }))
    })
    .await;
    match r {
        Ok(Ok(v)) => (StatusCode::CREATED, Json(v)).into_response(),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_scan::{Edit, Page};
    use std::path::PathBuf;

    fn gs() -> Option<PathBuf> {
        Some(PathBuf::from("/usr/bin/gs")).filter(|p| p.exists())
    }

    fn note(r: [f64; 4], shape: Shape) -> Note {
        Note { r, turn: 0, field: None, cover: false, shape }
    }

    fn black() -> String {
        "#000000".into()
    }

    #[test]
    fn letters_are_written_or_refused_by_name() {
        assert_eq!(win_ansi("Año 5 €").unwrap(), [b'A', 0xf1, b'o', b' ', b'5', b' ', 0x80]);
        assert_eq!(win_ansi("Łódź"), Err('Ł'));
        let t = tempfile::tempdir().unwrap();
        let text = |s: &str| note([0.1, 0.1, 0.2, 0.1], Shape::Text { text: s.into(), size: 12.0, color: black() });
        assert!(check(&[text("Hola\n¿qué?")], t.path()).is_ok());
        assert!(check(&[text("日本")], t.path()).unwrap_err().contains('日'));
        assert!(check(&[note([0.1, 0.1, 0.2, 0.1], Shape::Highlight { color: "red".into() })], t.path()).is_err());
        assert!(check(&[note([f64::NAN, 0.1, 0.2, 0.1], Shape::Highlight { color: black() })], t.path()).is_err());
        // A picture is one of the document's own note pictures, never another path.
        for f in ["../../etc/passwd", "doc.json", "n000000000000.png"] {
            assert!(check(&[note([0.1, 0.1, 0.2, 0.1], Shape::Image { file: f.into() })], t.path()).is_err(), "{f}");
        }
    }

    #[test]
    fn notes_are_kept_as_flat_json() {
        let n = note([0.0, 0.0, 0.5, 0.5], Shape::Ink { points: vec![[0.0, 0.0], [1.0, 1.0]], width: 2.0, color: black() });
        let j = serde_json::to_value(&n).unwrap();
        assert_eq!((j["kind"].as_str(), j.get("cover"), j.get("field")), (Some("ink"), None, None));
        assert_eq!(serde_json::from_value::<Note>(j).unwrap(), n);
    }

    /// A two-page form: a text field, a tick box and a list on page 1; page 2 is turned 90.
    fn form(path: &Path) {
        let mut d = Document::with_version("1.5");
        let pages = d.new_object_id();
        let s = |t: &str| Object::string_literal(t);
        let name = |t: &str| Object::Name(t.as_bytes().to_vec());
        let arr = |v: [i64; 4]| Object::Array(v.map(Object::from).to_vec());
        // A tick box's looks: an outlined square; on, filled.
        let look = |d: &mut Document, ops: &str| {
            d.add_object(Stream::new(
                Dictionary::from_iter([
                    ("Type", name("XObject")),
                    ("Subtype", name("Form")),
                    ("BBox", arr([0, 0, 10, 10])),
                    ("Resources", Object::Dictionary(Dictionary::new())),
                ]),
                ops.as_bytes().to_vec(),
            ))
        };
        let (off, on) = (look(&mut d, "1 1 8 8 re S"), look(&mut d, "1 1 8 8 re B"));
        let text = d.add_object(Dictionary::from_iter([
            ("Subtype", name("Widget")),
            ("FT", name("Tx")),
            ("T", s("name")),
            ("TU", s("Your name")),
            ("DA", s("/Helv 11 Tf 0 g")),
            ("V", s("Old")),
            ("Rect", arr([100, 700, 300, 720])),
        ]));
        let tick = d.add_object(Dictionary::from_iter([
            ("Subtype", name("Widget")),
            ("FT", name("Btn")),
            ("T", s("ok")),
            ("AS", name("Off")),
            ("Rect", arr([100, 600, 120, 620])),
            (
                "AP",
                Object::Dictionary(Dictionary::from_iter([(
                    "N",
                    Object::Dictionary(Dictionary::from_iter([("Off", Object::Reference(off)), ("Yes", Object::Reference(on))])),
                )])),
            ),
        ]));
        let list = d.add_object(Dictionary::from_iter([
            ("Subtype", name("Widget")),
            ("FT", name("Ch")),
            ("T", s("size")),
            ("Opt", Object::Array(vec![s("S"), Object::Array(vec![s("m"), s("Medium")])])),
            ("Rect", arr([100, 500, 200, 520])),
        ]));
        let locked = d.add_object(Dictionary::from_iter([
            ("Subtype", name("Widget")),
            ("FT", name("Tx")),
            ("Ff", 1.into()),
            ("T", s("no")),
            ("Rect", arr([100, 400, 200, 420])),
        ]));
        let mut kids = Vec::new();
        for (i, annots) in [vec![text, tick, list, locked], vec![]].into_iter().enumerate() {
            let c = d.add_object(Stream::new(Dictionary::new(), b"0.9 g 50 50 20 20 re f".to_vec()));
            kids.push(d.add_object(Dictionary::from_iter([
                ("Type", name("Page")),
                ("Parent", Object::Reference(pages)),
                ("MediaBox", arr([0, 0, 595, 842])),
                ("Contents", Object::Reference(c)),
                ("Rotate", (90 * i as i64).into()),
                ("Annots", Object::Array(annots.into_iter().map(Object::Reference).collect())),
            ])));
        }
        d.objects.insert(
            pages,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", name("Pages")),
                ("Count", 2.into()),
                ("Kids", Object::Array(kids.into_iter().map(Object::Reference).collect())),
            ])),
        );
        let cat = d.add_object(Dictionary::from_iter([("Type", name("Catalog")), ("Pages", Object::Reference(pages))]));
        d.trailer.set("Root", cat);
        d.save(path).unwrap();
    }

    fn import(dir: &Path, gs: &Path) -> Vec<Page> {
        std::fs::create_dir_all(dir).unwrap();
        let up = dir.join("up.pdf");
        form(&up);
        crate::web_pdf::import_file(dir, gs, &up).unwrap()
    }

    #[test]
    fn a_forms_fields_are_found_and_filled() {
        let Some(gs) = gs() else { return };
        let t = tempfile::tempdir().unwrap();
        let mut p = import(t.path(), &gs).remove(0);
        let s = p.pdf.clone().unwrap();
        let d = crate::web_pdf::load(&t.path().join(&s.file)).unwrap();
        let f = fields_of(&d, d.get_pages()[&1], &s, 0);
        assert_eq!(
            f.iter().map(|f| (f.name.as_str(), f.kind)).collect::<Vec<_>>(),
            [("Your name", "text"), ("ok", "check"), ("size", "choice")],
            "read only ones are left out"
        );
        assert_eq!((f[0].value.as_str(), f[0].size, f[1].on), ("Old", 11.0, false));
        assert_eq!(f[2].options, ["S", "Medium"]);
        let near = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(f[0].r, [100.0 / 595.0, 1.0 - 720.0 / 842.0, 200.0 / 595.0, 20.0 / 842.0]), "{:?}", f[0].r);
        // On the page turned once, the field is where the page's turn puts it.
        let g = fields_of(&d, d.get_pages()[&1], &s, 1);
        assert!(near(crate::web_pdf::unturn(g[0].r, 1), f[0].r) && g[0].turn == 1);

        p.edit.notes = vec![
            Note { field: Some(f[0].id.clone()), cover: true, ..note(f[0].r, Shape::Text { text: "Ana".into(), size: 11.0, color: black() }) },
            Note { field: Some(f[1].id.clone()), ..note(f[1].r, Shape::Check { color: black() }) },
        ];
        let out = Document::load_mem(&crate::web_pdf::build_pdf(t.path(), &[&p], None).unwrap()).unwrap();
        let page = out.get_pages()[&1];
        assert_eq!(widgets(&out, page).len(), 2, "the filled fields are part of the page, the others stay");
        let c = String::from_utf8_lossy(&out.get_page_content(page)).into_owned();
        assert!(c.contains("<416e61> Tj") && c.contains("/IwW0 Do"), "the value, and the tick box's own look: {c}");
        // Scaled to a paper, every field is part of the page.
        let out = Document::load_mem(&crate::web_pdf::build_pdf(t.path(), &[&p], Some(crate::web_pdf::A4)).unwrap()).unwrap();
        assert!(widgets(&out, out.get_pages()[&1]).is_empty());
    }

    /// Where the dark dots of a picture are: left, top, right, bottom, parts of it.
    fn dark(f: Frame, px: &[u8]) -> [f64; 4] {
        let (mut x0, mut y0, mut x1, mut y1) = (f.width, f.height, 0, 0);
        for y in 0..f.height {
            for x in 0..f.width {
                if px[((y * f.width + x) * u32::from(f.channels)) as usize] < 90 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                }
            }
        }
        [x0 as f64 / f.width as f64, y0 as f64 / f.height as f64, x1 as f64 / f.width as f64, y1 as f64 / f.height as f64]
    }

    #[test]
    fn a_note_is_at_the_same_place_in_the_pdf_and_in_its_picture() {
        let Some(gs) = gs() else { return };
        let t = tempfile::tempdir().unwrap();
        let png = {
            let mut b = Vec::new();
            let mut e = png::Encoder::new(&mut b, 20, 10);
            e.set_color(png::ColorType::Rgba);
            e.write_header().unwrap().write_image_data(&[0, 0, 0, 255].repeat(200)).unwrap();
            b
        };
        std::fs::write(t.path().join("n0123456789ab.png"), png).unwrap();
        // One page as it is and one with its own /Rotate, each turned 0 and 1 times after.
        for mut p in import(t.path(), &gs) {
            p.edit.notes = Vec::new();
            for (turn, shape) in [
                (0, Shape::Text { text: "Hello\nthere".into(), size: 30.0, color: black() }),
                (1, Shape::Text { text: "Hello\nthere".into(), size: 30.0, color: black() }),
                (1, Shape::Image { file: "n0123456789ab.png".into() }),
                (3, Shape::Ink { points: vec![[0.0, 0.0], [0.5, 0.9], [1.0, 1.0]], width: 4.0, color: black() }),
            ] {
                let e = Edit { notes: vec![note([0.6, 0.3, 0.2, 0.1], shape.clone())], ..Default::default() }.turned(turn);
                let q = Page { edit: e.clone(), ..p.clone() };
                std::fs::write(t.path().join("out.pdf"), crate::web_pdf::build_pdf(t.path(), &[&q], None).unwrap()).unwrap();
                let s = &crate::web_pdf::sources(t.path(), "out.pdf").unwrap()[0];
                let raw = crate::web_pdf::draw_flat(t.path(), &gs, s, "flat").unwrap();
                let (f1, px1) = inkwell_scan::decode_jpeg(&std::fs::read(t.path().join(raw)).unwrap(), 3).unwrap();
                let blank = Frame { channels: 1, ..f1 };
                let (f2, px2) = draw_over(t.path(), &gs, blank, vec![255; (f1.width * f1.height) as usize], 300, &e.notes).unwrap();
                let (a, b) = (dark(f1, &px1), dark(f2, &px2));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.003), "{shape:?} turned {turn}: {a:?} in the PDF, {b:?} in the picture");
                assert!(b[0] < b[2], "something was drawn");
                // Inside its box, with a little room for the pen's width and the letters' feet.
                let r = e.notes[0].r;
                if !matches!(shape, Shape::Text { .. }) {
                    assert!(a[0] > r[0] - 0.01 && a[1] > r[1] - 0.01 && a[2] < r[0] + r[2] + 0.01 && a[3] < r[1] + r[3] + 0.01, "{a:?} in {r:?}");
                }
            }
        }
    }
}

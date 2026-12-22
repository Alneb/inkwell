//! Print previews. A file picked on the print page is uploaded once as a draft: the server
//! counts its pages and draws small pictures of them (Ghostscript for PDF and PostScript, the
//! picture itself for JPEG/PNG), the page lays them out on sheets as the chosen options will
//! print them, and Print sends the draft to the queue with those options. Drafts belong to the
//! browser that made them and are kept two hours under `spool/drafts/<id>/`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{ConnectInfo, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::job::DocFormat;
use crate::web::{Web, Who, err};

const KEEP: Duration = Duration::from_secs(2 * 3600);
/// Pictures for at most this many pages (the rest print, they are just not drawn).
const MAX_PREVIEWS: usize = 60;
/// Picture resolution: an A4 page comes out ~300 px wide, enough for a phone's sharp screen.
const PREVIEW_DPI: u32 = 36;

type St = State<Arc<Web>>;
type Peer = ConnectInfo<SocketAddr>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Draft {
    device: Option<String>,
    user: Option<String>,
    title: String,
    created: i64,
    /// pdf, postscript, jpeg or raster.
    format: String,
    /// Pages in the document, when known (PostScript only knows once drawn).
    pages: Option<usize>,
    /// Pictures drawn: `p-1.jpg` …
    previews: usize,
    /// Page sizes in points, for the pictures drawn.
    sizes: Vec<(f64, f64)>,
}

impl Draft {
    fn owned_by(&self, who: &Who) -> bool {
        who.admin || (self.device.is_some() && self.device == who.device) || (self.user.is_some() && self.user == who.user)
    }
}

fn dir_of(w: &Web, id: &str) -> Option<PathBuf> {
    (id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| w.cfg.spool_dir.join("drafts").join(id))
}

fn load(w: &Web, id: &str, who: &Who) -> Result<(PathBuf, Draft), Response> {
    let dir = dir_of(w, id).ok_or_else(|| err(StatusCode::NOT_FOUND, "no such draft"))?;
    let d: Draft = std::fs::read(dir.join("draft.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such draft (they are kept two hours)"))?;
    if !d.owned_by(who) {
        return Err(err(StatusCode::FORBIDDEN, "this file is someone else's"));
    }
    Ok((dir, d))
}

fn sweep(drafts: &Path) {
    let Ok(rd) = std::fs::read_dir(drafts) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > KEEP);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn draft_json(id: &str, d: &Draft) -> serde_json::Value {
    json!({ "id": id, "title": d.title, "format": d.format, "pages": d.pages, "previews": d.previews, "sizes": d.sizes })
}

/// What drawing a document found.
#[derive(Debug, Default)]
struct Drawn {
    /// Pages in the document, when known.
    pages: Option<usize>,
    /// Each drawn page's size in points.
    sizes: Vec<(f64, f64)>,
}

/// Draws the pictures of `doc` into `dir` as `p-N.jpg` (from 1).
fn draw(gs: &Path, doc: &Path, format: DocFormat, dir: &Path) -> Result<Drawn, String> {
    match format {
        DocFormat::Pdf | DocFormat::PostScript => {
            let g = inkwell_pipeline::render::Ghostscript { program: gs.to_path_buf(), ..Default::default() };
            let total = match format {
                DocFormat::Pdf => Some(g.pdf_page_sizes(doc).map_err(|e| e.to_string())?.len()),
                _ => None,
            };
            let argv: Vec<String> = vec![
                gs.display().to_string(),
                "-q".into(),
                "-dSAFER".into(),
                "-dBATCH".into(),
                "-dNOPAUSE".into(),
                "-sDEVICE=jpeg".into(),
                "-dJPEGQ=80".into(),
                format!("-r{PREVIEW_DPI}"),
                "-dTextAlphaBits=4".into(),
                "-dGraphicsAlphaBits=4".into(),
                format!("-dLastPage={MAX_PREVIEWS}"),
                format!("-sOutputFile={}", dir.join("p-%d.jpg").display()),
                doc.display().to_string(),
            ];
            inkwell_pipeline::proc::run_ok(
                &inkwell_pipeline::proc::Run {
                    argv: &argv,
                    env: &[("TMPDIR", dir.display().to_string())],
                    stdin: None,
                    stdout: None,
                    timeout: Duration::from_secs(90),
                    cancel: None,
                },
                |line| tracing::debug!(target: "gs", "{line}"),
            )?;
            let mut sizes = Vec::new();
            for n in 1.. {
                let Ok(j) = std::fs::read(dir.join(format!("p-{n}.jpg"))) else { break };
                let mut d = jpeg_decoder::Decoder::new(&j[..]);
                d.read_info().map_err(|e| e.to_string())?;
                let info = d.info().ok_or("picture without a header")?;
                let pt = |px: u16| px as f64 * 72.0 / PREVIEW_DPI as f64;
                sizes.push((pt(info.width), pt(info.height)));
            }
            Ok(Drawn { pages: total.or(Some(sizes.len())), sizes })
        }
        DocFormat::Jpeg => {
            let full = std::fs::read(doc).map_err(|e| e.to_string())?;
            let mut d = jpeg_decoder::Decoder::new(&full[..]);
            d.read_info().map_err(|e| e.to_string())?;
            let info = d.info().ok_or("picture without a header")?;
            let (frame, px) = inkwell_scan::decode_jpeg(&full, 3).map_err(|e| e.to_string())?;
            let (f, small) = crate::web_scan::shrink(frame, &px, 400);
            std::fs::write(dir.join("p-1.jpg"), inkwell_escl::encode_jpeg(&small, f, 80)?).map_err(|e| e.to_string())?;
            // Pictures have no page size: report their proportions, as an A4-wide page.
            let (w, h) = (info.width as f64, info.height as f64);
            Ok(Drawn { pages: Some(1), sizes: vec![(595.0, 595.0 * h / w)] })
        }
        _ => Ok(Drawn::default()),
    }
}

#[derive(Deserialize)]
struct NewDraft {
    title: Option<String>,
}

/// `POST /api/drafts?title=…` with the file as the body.
async fn create(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, Query(q): Query<NewDraft>, body: Body) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let drafts = w.cfg.spool_dir.join("drafts");
    let id = crate::web_scan::new_id();
    let dir = drafts.join(&id);
    let path = match crate::web::body_to_file(&dir, "doc", body, w.max_body()).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let title: String = q.title.unwrap_or_else(|| "untitled".into()).chars().filter(|c| !c.is_control()).take(200).collect();
    let gs = w.cfg.gs.clone();
    let r = tokio::task::spawn_blocking({
        let (dir, drafts) = (dir.clone(), drafts.clone());
        move || -> Result<Draft, (StatusCode, String)> {
            sweep(&drafts);
            let doc = dir.join("doc");
            std::fs::rename(&path, &doc).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if crate::web::is_png(&doc) {
                crate::web::png_to_jpeg(&doc).map_err(|e| (StatusCode::BAD_REQUEST, format!("unreadable PNG: {e}")))?;
            }
            let format = DocFormat::sniff(&doc).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if format == DocFormat::Unknown {
                return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "this kind of file cannot be printed: PDF, pictures or PostScript".into()));
            }
            let t = std::time::Instant::now();
            let Drawn { pages, sizes } = draw(&gs, &doc, format, &dir).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "preview not drawn");
                Drawn::default()
            });
            tracing::info!(?format, ?pages, previews = sizes.len(), secs = t.elapsed().as_secs_f32(), "draft");
            let d = Draft {
                device: who.device.clone(),
                user: who.user.clone(),
                title,
                created: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
                format: format.name().into(),
                pages,
                previews: sizes.len(),
                sizes,
            };
            std::fs::write(dir.join("draft.json"), serde_json::to_vec(&d).unwrap()).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            Ok(d)
        }
    })
    .await;
    match r {
        Ok(Ok(d)) => (StatusCode::CREATED, Json(draft_json(&id, &d))).into_response(),
        Ok(Err((code, e))) => {
            let _ = std::fs::remove_dir_all(&dir);
            err(code, e)
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn info(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    match load(&w, &id, &who) {
        Ok((_, d)) => Json(draft_json(&id, &d)).into_response(),
        Err(r) => r,
    }
}

async fn remove(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    match load(&w, &id, &who) {
        Ok((dir, _)) => {
            let _ = std::fs::remove_dir_all(dir);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(r) => r,
    }
}

/// `GET /api/drafts/{id}/pages/{n}` (from 1).
async fn picture(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath((id, n)): UrlPath<(String, usize)>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let (dir, d) = match load(&w, &id, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if n == 0 || n > d.previews {
        return err(StatusCode::NOT_FOUND, "no picture of that page");
    }
    match tokio::fs::read(dir.join(format!("p-{n}.jpg"))).await {
        Ok(j) => {
            let mut r = j.into_response();
            r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=7200"));
            r
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `POST /api/drafts/{id}/print?…` with the same choices as `POST /api/jobs`. The draft stays,
/// to print again with other options.
async fn print(
    State(w): St,
    ConnectInfo(peer): Peer,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let (dir, d) = match load(&w, &id, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (choices, title) = match crate::web::choices_from_query(&query) {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let title = title.unwrap_or(d.title);
    if let Err(e) = w.printer.template_for(&choices, &title) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let incoming = w.cfg.spool_dir.join("incoming");
    let path = incoming.join(format!("draft-{id}-{}", crate::web_scan::new_id()));
    let p2 = path.clone();
    let copied = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&incoming)?;
        // A hard link when the spool is one file system; a copy otherwise.
        std::fs::hard_link(dir.join("doc"), &p2).or_else(|_| std::fs::copy(dir.join("doc"), &p2).map(|_| ()))
    })
    .await;
    match copied {
        Ok(Ok(())) => crate::web::submit(&w, who, &choices, title, path).await,
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/api/drafts", post(create))
        .route("/api/drafts/{id}", get(info).delete(remove))
        .route("/api/drafts/{id}/pages/{n}", get(picture))
        .route("/api/drafts/{id}/print", post(print))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gs() -> Option<PathBuf> {
        std::process::Command::new("gs").arg("--version").output().ok().filter(|o| o.status.success()).map(|_| PathBuf::from("gs"))
    }

    #[test]
    fn pdf_pages_are_drawn_small() {
        let Some(gs) = gs() else { return };
        let d = tempfile::tempdir().unwrap();
        let pdf = d.path().join("three.pdf");
        let ok = std::process::Command::new(&gs)
            .args(["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=pdfwrite", "-sPAPERSIZE=a4"])
            .arg(format!("-sOutputFile={}", pdf.display()))
            .args(["-c", "showpage showpage << /PageSize [842 595] >> setpagedevice showpage"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let Drawn { pages, sizes } = draw(&gs, &pdf, DocFormat::Pdf, d.path()).unwrap();
        assert_eq!(pages, Some(3));
        assert_eq!(sizes.len(), 3);
        assert!((sizes[0].0 - 595.0).abs() < 3.0 && (sizes[0].1 - 842.0).abs() < 3.0, "{sizes:?}");
        assert!(sizes[2].0 > sizes[2].1, "the third page is landscape: {sizes:?}");
        let j = std::fs::read(d.path().join("p-1.jpg")).unwrap();
        assert_eq!(&j[..2], b"\xff\xd8");
        assert!(j.len() < 30_000);
    }

    #[test]
    fn drafts_belong_to_their_browser() {
        let d =
            Draft { device: Some("a".repeat(24)), user: None, title: "t".into(), created: 0, format: "pdf".into(), pages: Some(1), previews: 1, sizes: vec![] };
        let me = Who { user: None, name: None, device: Some("a".repeat(24)), admin: false };
        let other = Who { device: Some("b".repeat(24)), ..me.clone() };
        let admin = Who { admin: true, ..other.clone() };
        assert!(d.owned_by(&me) && !d.owned_by(&other) && d.owned_by(&admin));
    }
}

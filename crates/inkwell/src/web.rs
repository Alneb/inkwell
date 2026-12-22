//! The web app's JSON API and live events, served by `inkwell serve` beside IPP and eSCL.
//!
//! - `GET /api/printer`: who the printer is, its state and ink, what a job may choose, and who
//!   is asking.
//! - `GET /api/jobs`, `POST /api/jobs` (the document is the body, the choices are the query, as
//!   IPP names them), `POST /api/jobs/{id}/cancel`, `POST /api/jobs/{id}/release`.
//! - `GET /api/events`: Server-Sent Events, one `state` event (printer and jobs) on every change.
//!
//! Who: from the reverse proxy (an address in `web.trusted_proxies`), the signed-in user is the
//! `web.user_header` header and the client is the last X-Forwarded-For hop. Without a signed-in
//! user, the client must be on a guest network. The browser names itself with a random
//! device id (cookie `iw_device` or header `X-Inkwell-Device`) and, optionally, a display name
//! (cookie `iw_name` or header `X-Inkwell-Name`, percent-encoded); a guest may cancel the jobs
//! its own browser sent.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use inkwell_ipp::Choices;
use inkwell_spool::{CancelResult, Job, NewJob, Spool};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::config::{Config, WebConfig};

/// How often the events thread looks at the spool and the printer.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Jobs shown (newest first).
const JOBS_SHOWN: usize = 60;

pub struct Web {
    pub cfg: Arc<Config>,
    pub printer: Arc<inkwell_ipp::Printer>,
    pub scanner: Option<Arc<inkwell_scan::Scanner>>,
    /// The device itself, for what it says about itself (web_device).
    pub device: Arc<dyn inkwell_device::Printer>,
    pub scans: crate::web_scan::Scans,
    web: WebConfig,
    guests: Vec<inkwell_sane::Net>,
    max_body: u64,
    state: watch::Receiver<Arc<Snapshot>>,
}

/// What every client sees change.
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    printer: Value,
    jobs: Vec<Job>,
}

/// The person (or browser) asking.
#[derive(Clone, Debug, Default)]
pub struct Who {
    /// Signed in through the reverse proxy.
    pub user: Option<String>,
    /// The display name a guest gave.
    pub name: Option<String>,
    pub device: Option<String>,
    pub admin: bool,
}

impl Who {
    /// The name jobs are recorded under.
    pub fn job_user(&self) -> String {
        self.user.clone().or_else(|| self.name.clone()).unwrap_or_else(|| "guest".into())
    }

    /// Admins any job; signed-in users their own; a browser the jobs it sent. Jobs sent over IPP
    /// (no web owner) anyone allowed here, as IPP itself allows on the local network.
    pub fn may_change(&self, job: &Job) -> bool {
        if self.admin {
            return true;
        }
        let device = job.attrs.get("web-device").and_then(|v| v.as_str());
        let web_user = job.attrs.get("web-user").and_then(|v| v.as_str());
        match (device, web_user) {
            (None, None) => true,
            _ => (self.device.is_some() && self.device.as_deref() == device) || (self.user.is_some() && self.user.as_deref() == web_user),
        }
    }
}

pub fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// `%`-decoding for the name header (headers are ASCII; names need not be).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A cookie's value (the browser keeps the device id and name as cookies, since an
/// EventSource cannot send headers).
fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn header_str<'a>(h: &'a HeaderMap, n: &str) -> Option<&'a str> {
    h.get(n).and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty())
}

impl Web {
    pub fn new(
        cfg: Arc<Config>,
        printer: Arc<inkwell_ipp::Printer>,
        scanner: Option<Arc<inkwell_scan::Scanner>>,
        device: Arc<dyn inkwell_device::Printer>,
    ) -> Result<Arc<Self>, String> {
        let web = cfg.web.clone();
        let guests = web.guest_nets()?;
        let max_body = printer.cfg.max_document_bytes;
        let first = Arc::new(snapshot(&cfg, &printer));
        let (tx, rx) = watch::channel(first);
        {
            let (cfg, printer) = (cfg.clone(), printer.clone());
            std::thread::Builder::new()
                .name("web-events".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(LOOK_EVERY);
                        let s = snapshot(&cfg, &printer);
                        tx.send_if_modified(|cur| {
                            let changed = **cur != s;
                            if changed {
                                *cur = Arc::new(s);
                            }
                            changed
                        });
                        if tx.is_closed() {
                            break;
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        let scans = crate::web_scan::Scans::new(&cfg.spool_dir);
        Ok(Arc::new(Self { cfg, printer, scanner, device, scans, web, guests, max_body, state: rx }))
    }

    /// The largest upload accepted, in bytes.
    pub fn max_body(&self) -> u64 {
        self.max_body
    }
    /// Who is asking, or why they may not.
    pub fn who(&self, peer: SocketAddr, h: &HeaderMap) -> Result<Who, Response> {
        identify(&self.web, &self.guests, peer, h).map_err(|e| err(StatusCode::FORBIDDEN, e))
    }
}

/// See the module's notes on who.
fn identify(web: &WebConfig, guests: &[inkwell_sane::Net], peer: SocketAddr, h: &HeaderMap) -> Result<Who, &'static str> {
    let peer_ip = peer.ip().to_canonical();
    let via_proxy = web.trusted_proxies.iter().any(|p| p.to_canonical() == peer_ip);
    let (user, client) = if via_proxy {
        let user = header_str(h, &web.user_header).map(str::to_string);
        // No X-Forwarded-For: the request was made on the proxy's own machine, not proxied.
        let client = match header_str(h, "x-forwarded-for") {
            Some(v) => v.rsplit(',').next().and_then(|v| v.trim().parse::<IpAddr>().ok()),
            None => Some(peer_ip),
        };
        (user, client.map(|c| c.to_canonical()))
    } else {
        (None, Some(peer_ip))
    };
    if user.is_none() && !client.is_some_and(|c| guests.iter().any(|n| n.contains(c))) {
        return Err("sign in to use the printer from outside the home network");
    }
    let admin = user.as_ref().is_some_and(|u| web.admins.iter().any(|a| a == u));
    let device = header_str(h, "x-inkwell-device")
        .or_else(|| cookie(h, "iw_device"))
        .filter(|d| d.len() <= 64 && d.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(str::to_string);
    let name = header_str(h, "x-inkwell-name")
        .or_else(|| cookie(h, "iw_name"))
        .map(percent_decode)
        .map(|n| n.chars().filter(|c| !c.is_control()).take(40).collect::<String>())
        .filter(|n| !n.trim().is_empty());
    Ok(Who { user, name, device, admin })
}

fn snapshot(cfg: &Config, printer: &inkwell_ipp::Printer) -> Snapshot {
    let jobs = Spool::open(&cfg.spool_dir).and_then(|s| s.list(JOBS_SHOWN)).unwrap_or_else(|e| {
        tracing::warn!("web: spool unreadable: {e}");
        vec![]
    });
    Snapshot { printer: live_json(&printer.live()), jobs }
}

fn live_json(l: &inkwell_ipp::Live) -> Value {
    json!({
        "state": format!("{:?}", l.state).to_lowercase(),
        "reasons": l.reasons.iter().filter(|r| *r != "none").collect::<Vec<_>>(),
        "message": l.message,
        "changed": l.changed,
        "queued": l.queued,
        "supplies": l.supplies.iter().map(|s| json!({ "name": s.name, "color": s.color, "level": s.level })).collect::<Vec<_>>(),
    })
}

#[derive(Serialize)]
struct JobView<'a> {
    id: i64,
    user: &'a str,
    title: &'a str,
    state: &'static str,
    copies: u32,
    created: i64,
    started: Option<i64>,
    finished: Option<i64>,
    pages: Option<i64>,
    progress: Option<&'a str>,
    reason: Option<&'a str>,
    message: Option<&'a str>,
    /// What the person must do before the job goes on (two-sided: turn the stack over).
    held: Option<&'a str>,
    choices: serde_json::Map<String, Value>,
    mine: bool,
    may_change: bool,
}

fn job_view<'a>(j: &'a Job, who: &Who) -> JobView<'a> {
    let choices = j
        .attrs
        .iter()
        .filter(|(k, _)| {
            [
                "media",
                "media-type",
                "print-color-mode",
                "print-quality",
                "sides",
                "page-ranges",
                "print-scaling",
                "number-up",
                "imposition-template",
                inkwell_ipp::NO_FILTERS,
            ]
            .contains(&k.as_str())
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let device = j.attrs.get("web-device").and_then(|v| v.as_str());
    let mine = (who.device.is_some() && who.device.as_deref() == device)
        || (who.user.is_some() && who.user.as_deref() == j.attrs.get("web-user").and_then(|v| v.as_str()));
    JobView {
        id: j.id,
        user: &j.user,
        title: &j.title,
        state: j.state.as_str(),
        copies: j.copies,
        created: j.created,
        started: j.started,
        finished: j.finished,
        pages: j.pages,
        progress: j.progress.as_deref(),
        reason: j.reason.as_deref(),
        message: j.message.as_deref(),
        held: j.held.as_deref(),
        choices,
        mine,
        may_change: !j.state.is_terminal() && who.may_change(j),
    }
}

fn state_json(s: &Snapshot, who: &Who) -> Value {
    json!({ "printer": s.printer, "jobs": s.jobs.iter().map(|j| job_view(j, who)).collect::<Vec<_>>() })
}

type St = State<Arc<Web>>;
type Peer = ConnectInfo<SocketAddr>;

async fn printer_info(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let p = &w.printer;
    let st = &p.st;
    let default_of = |m| inkwell_ipp::attrs::default_of(m, &st.defaults).map(str::to_string);
    let media_default = st.defaults.get("PageSize").and_then(|ps| st.media.iter().find(|m| &m.ppd == ps)).unwrap_or(&st.media[0]);
    let duplex = w.cfg.manual_duplex.as_ref().map(|d| {
        json!({ "instructions": d.instructions, "translations": d.translations, "reverse_backs": d.reverse_backs,
                "turn_long_edge": d.turn_long_edge, "turn_short_edge": d.turn_short_edge })
    });
    let snap = w.state.borrow().clone();
    Json(json!({
        "name": p.cfg.name,
        "info": p.cfg.info,
        "location": p.cfg.location,
        "model": st.make_and_model,
        "live": snap.printer,
        "choices": {
            "media": st.media.iter().map(|m| json!({ "name": m.pwg, "ppd": m.ppd, "size": [m.size.0, m.size.1] })).collect::<Vec<_>>(),
            "media-default": media_default.pwg,
            "media-type": p.cfg.media_types.keys().collect::<Vec<_>>(),
            "media-type-default": default_of(&p.cfg.media_types),
            "color-mode": p.cfg.color_modes.keys().collect::<Vec<_>>(),
            "color-mode-default": default_of(&p.cfg.color_modes),
            "quality": p.cfg.qualities.keys().filter_map(|k| k.parse::<i32>().ok()).collect::<Vec<_>>(),
            "quality-default": default_of(&p.cfg.qualities).and_then(|q| q.parse::<i32>().ok()),
            "sides": if st.two_sided { vec!["one-sided", "two-sided-long-edge", "two-sided-short-edge"] } else { vec!["one-sided"] },
            "scaling": ["auto", "fit", "fill", "none"],
            "number-up": inkwell_pipeline::impose::NUMBER_UP,
            "booklet": st.two_sided,
            // What is done to every page before the driver, each can be left out per job.
            "filters": w.cfg.filters.iter().filter(|f| f.enabled).map(|f| f.name.clone()).collect::<Vec<_>>(),
            "max-bytes": w.max_body,
        },
        "duplex": duplex,
        "scanner": w.scanner.as_ref().map(|s| {
            let colors = inkwell_scan::colors(&s.caps);
            let res = |c| inkwell_scan::resolutions(&s.caps, c);
            json!({
                "gray": colors.contains(&inkwell_ledm::ScanColor::Gray8).then(|| res(inkwell_ledm::ScanColor::Gray8)),
                "color": colors.contains(&inkwell_ledm::ScanColor::Color8).then(|| res(inkwell_ledm::ScanColor::Color8)),
                "glass-mm": [(s.caps.max_size.0 as f64 * 25.4 / 300.0).round(), (s.caps.max_size.1 as f64 * 25.4 / 300.0).round()],
                "ocr": w.cfg.ocr.is_some(),
            })
        }),
        "send": crate::send::targets(&w, &who),
        "me": { "user": who.user, "name": who.name, "admin": who.admin },
    }))
    .into_response()
}

async fn jobs(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let snap = w.state.borrow().clone();
    Json(state_json(&snap, &who)["jobs"].clone()).into_response()
}

async fn events(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let rx = w.state.clone();
    // The current state at once, then every change.
    let stream = futures_util::stream::unfold((rx, true), move |(mut rx, first)| {
        let who = who.clone();
        async move {
            if !first && rx.changed().await.is_err() {
                return None;
            }
            let snap = rx.borrow_and_update().clone();
            let ev = Event::default().event("state").data(state_json(&snap, &who).to_string());
            Some((Ok::<_, std::convert::Infallible>(ev), (rx, false)))
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response()
}

static UPLOAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Streams a request body to a file under the spool, bounded.
pub async fn body_to_file(dir: &std::path::Path, prefix: &str, body: Body, max: u64) -> Result<std::path::PathBuf, Response> {
    let path = dir.join(format!("{prefix}-{}-{}", std::process::id(), UPLOAD.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let r: Result<u64, (StatusCode, String)> = async {
        tokio::fs::create_dir_all(dir).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut f = tokio::fs::File::create(&path).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut stream = body.into_data_stream();
        let mut n = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            n += chunk.len() as u64;
            if n > max {
                return Err((StatusCode::PAYLOAD_TOO_LARGE, format!("the file is larger than {} MB", max / 1_000_000)));
            }
            tokio::io::AsyncWriteExt::write_all(&mut f, &chunk).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        tokio::io::AsyncWriteExt::flush(&mut f).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok(n)
    }
    .await;
    match r {
        Ok(0) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(err(StatusCode::BAD_REQUEST, "the file is empty"))
        }
        Ok(_) => Ok(path),
        Err((code, e)) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(err(code, e))
        }
    }
}

/// The print choices from a query string (`copies=2&color-mode=monochrome&page-ranges=1-3`), as
/// IPP names them; the job's title is `title`.
pub fn choices_from_query(q: &std::collections::HashMap<String, String>) -> Result<(Choices, Option<String>), String> {
    let mut c = Choices::default();
    let int = |k: &str, v: &str| v.parse::<i32>().map_err(|_| format!("{k}: {v:?} is not a number"));
    let mut title = None;
    for (k, v) in q {
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match k.as_str() {
            "title" => title = Some(v.to_string()),
            "copies" => c.copies = Some(int(k, v)?),
            "quality" => c.quality = Some(int(k, v)?),
            "media" => c.media = Some(v.into()),
            "media-type" => c.media_type = Some(v.into()),
            "color-mode" => c.color_mode = Some(v.into()),
            "sides" => c.sides = Some(v.into()),
            "scaling" => c.scaling = Some(v.into()),
            "page-ranges" => c.page_ranges = Some(v.into()),
            "number-up" => c.number_up = Some(int(k, v)?),
            "booklet" => c.booklet = matches!(v, "1" | "true" | "yes"),
            // The boldness correction (the config's filters): on unless `filters=off`.
            "filters" => c.no_filters = matches!(v, "off" | "0" | "false" | "no"),
            _ => return Err(format!("unknown choice {k:?}")),
        }
    }
    Ok((c, title))
}

async fn print(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, Query(query): Query<std::collections::HashMap<String, String>>, body: Body) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let (choices, title) = match choices_from_query(&query) {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let title: String = title.unwrap_or_else(|| "untitled".into()).chars().filter(|c| !c.is_control()).take(200).collect();
    // Refuse bad choices before taking the upload.
    if let Err(e) = w.printer.template_for(&choices, &title) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let dir = w.cfg.spool_dir.join("incoming");
    let path = match body_to_file(&dir, "web", body, w.max_body).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    submit(&w, who, &choices, title, path).await
}

pub(crate) fn is_png(p: &std::path::Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).is_ok() && head == *b"\x89PNG\r\n\x1a\n"
}

/// Rewrites a PNG (screenshots, shared pictures) as a JPEG in place: the print path takes
/// JPEG. Transparency is laid on white.
pub(crate) fn png_to_jpeg(p: &std::path::Path) -> Result<(), String> {
    let mut dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).map_err(|e| e.to_string())?));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let px = &buf[..info.buffer_size()];
    let (w, h) = (info.width, info.height);
    let over_white = |v: u8, a: u8| ((v as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
    let (channels, data): (u8, Vec<u8>) = match info.color_type {
        png::ColorType::Grayscale => (1, px.to_vec()),
        png::ColorType::GrayscaleAlpha => (1, px.as_chunks::<2>().0.iter().map(|c| over_white(c[0], c[1])).collect()),
        png::ColorType::Rgb => (3, px.to_vec()),
        png::ColorType::Rgba => {
            (3, px.as_chunks::<4>().0.iter().flat_map(|c| [over_white(c[0], c[3]), over_white(c[1], c[3]), over_white(c[2], c[3])]).collect())
        }
        png::ColorType::Indexed => return Err("palette not expanded".into()),
    };
    let dpi = r.info().pixel_dims.filter(|d| d.unit == png::Unit::Meter).map(|d| (d.xppu as f64 * 0.0254).round() as u32).filter(|&d| d >= 50).unwrap_or(150);
    let jpeg = inkwell_escl::encode_jpeg(&data, inkwell_scan::Frame { width: w, height: h, channels }, dpi)?;
    std::fs::write(p, jpeg).map_err(|e| e.to_string())
}

/// Queues the file at `path` (removed afterwards) with these choices, as this person's job.
pub async fn submit(w: &Arc<Web>, who: Who, choices: &Choices, title: String, path: std::path::PathBuf) -> Response {
    let tmpl = match w.printer.template_for(choices, &title) {
        Ok(t) => t,
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            return err(StatusCode::BAD_REQUEST, e);
        }
    };
    let w2 = w.clone();
    let p2 = path.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<i64, (StatusCode, String)> {
        if is_png(&p2) {
            png_to_jpeg(&p2).map_err(|e| (StatusCode::BAD_REQUEST, format!("this PNG picture cannot be read: {e}")))?;
        }
        match crate::job::DocFormat::sniff(&p2) {
            Ok(crate::job::DocFormat::Unknown) => {
                return Err((
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "this kind of file cannot be printed yet: send a PDF, a picture (JPEG, PNG) or a PostScript file".into(),
                ));
            }
            Ok(_) => {}
            Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
        }
        let mut attrs = tmpl.attrs;
        if let Some(d) = &who.device {
            attrs.insert("web-device".into(), d.clone().into());
        }
        if let Some(u) = &who.user {
            attrs.insert("web-user".into(), u.clone().into());
        }
        let mut spool = Spool::open(&w2.cfg.spool_dir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let id = spool
            .submit(&NewJob { user: who.job_user(), title, options: tmpl.options, copies: tmpl.copies, attrs }, &p2)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok(id)
    })
    .await;
    let _ = tokio::fs::remove_file(&path).await;
    match r {
        Ok(Ok(id)) => {
            tracing::info!(job = id, "web job queued");
            (StatusCode::CREATED, Json(json!({ "id": id }))).into_response()
        }
        Ok(Err((code, e))) => err(code, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(serde::Deserialize)]
struct LogQuery {
    limit: Option<usize>,
    before: Option<i64>,
}

/// The printer log (faults, pauses, ink levels, server starts), newest first.
async fn printer_log(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, axum::extract::Query(q): axum::extract::Query<LogQuery>) -> Response {
    if let Err(r) = w.who(peer, &h) {
        return r;
    }
    let dir = w.cfg.spool_dir.clone();
    let limit = q.limit.unwrap_or(30).clamp(1, 500);
    let r = tokio::task::spawn_blocking(move || Spool::open(&dir).and_then(|s| s.events(limit, q.before))).await;
    match r {
        Ok(Ok(e)) => Json(e).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn job_action(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, Path((id, action)): Path<(i64, String)>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let w2 = w.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<(), (StatusCode, String)> {
        let ise = |e: inkwell_spool::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        let mut spool = Spool::open(&w2.cfg.spool_dir).map_err(ise)?;
        let job = spool.get(id).map_err(|_| (StatusCode::NOT_FOUND, format!("no job {id}")))?;
        if !who.may_change(&job) {
            return Err((StatusCode::FORBIDDEN, "this job is someone else's".into()));
        }
        match action.as_str() {
            "cancel" => match spool.cancel(id, &format!("canceled by {} (web)", who.job_user())).map_err(ise)? {
                CancelResult::AlreadyEnded(_) => Err((StatusCode::CONFLICT, "the job has already ended".into())),
                _ => Ok(()),
            },
            "release" => match spool.release(id).map_err(ise)? {
                true => Ok(()),
                false => Err((StatusCode::CONFLICT, "the job is not waiting".into())),
            },
            _ => Err((StatusCode::NOT_FOUND, format!("unknown action {action}"))),
        }
    })
    .await;
    match r {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err((code, e))) => err(code, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Shared files wait this long for the print page to take them.
const KEEP_SHARED: Duration = Duration::from_secs(3600);

/// The installed app's share target (manifest `share_target`): Android's "Share → inkwell" posts
/// the file here; it is kept under an unguessable id and the print page opens with it.
async fn share(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, mut form: axum::extract::Multipart) -> Response {
    if let Err(r) = w.who(peer, &h) {
        return r;
    }
    let dir = w.cfg.spool_dir.join("shared");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            if e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > KEEP_SHARED) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    loop {
        let field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return err(StatusCode::BAD_REQUEST, e.body_text()),
        };
        if field.name() != Some("file") {
            continue;
        }
        let name: String = field.file_name().unwrap_or("shared").chars().filter(|c| !c.is_control() && *c != '/').take(120).collect();
        let id = crate::web_scan::new_id();
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        let mut field = field;
        let tmp = dir.join(format!("part-{id}"));
        let written: Result<(), (StatusCode, String)> = async {
            let mut f = tokio::fs::File::create(&tmp).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let mut n = 0u64;
            while let Some(chunk) = field.chunk().await.map_err(|e| (StatusCode::BAD_REQUEST, e.body_text()))? {
                n += chunk.len() as u64;
                if n > w.max_body {
                    return Err((StatusCode::PAYLOAD_TOO_LARGE, format!("the file is larger than {} MB", w.max_body / 1_000_000)));
                }
                tokio::io::AsyncWriteExt::write_all(&mut f, &chunk).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            }
            tokio::io::AsyncWriteExt::flush(&mut f).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
        }
        .await;
        if let Err((code, e)) = written {
            let _ = tokio::fs::remove_file(&tmp).await;
            return err(code, e);
        }
        let dest = dir.join(format!("{id}-{name}"));
        if let Err(e) = tokio::fs::rename(&tmp, &dest).await {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        tracing::info!(%id, %name, "file shared to the app");
        return axum::response::Redirect::to(&format!("/print?shared={id}")).into_response();
    }
    axum::response::Redirect::to("/print").into_response()
}

/// A shared file, once, for the print page.
async fn shared(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = w.who(peer, &h) {
        return r;
    }
    if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err(StatusCode::NOT_FOUND, "no such shared file");
    }
    let dir = w.cfg.spool_dir.join("shared");
    let found = std::fs::read_dir(&dir).ok().and_then(|rd| rd.flatten().find(|e| e.file_name().to_string_lossy().starts_with(&format!("{id}-"))));
    let Some(e) = found else { return err(StatusCode::NOT_FOUND, "the shared file has gone (they are kept for an hour)") };
    let name = e.file_name().to_string_lossy()[25..].to_string();
    match tokio::fs::read(e.path()).await {
        Ok(data) => {
            let _ = tokio::fs::remove_file(e.path()).await;
            let mut r = data.into_response();
            let hd = r.headers_mut();
            hd.insert("x-file-name", axum::http::HeaderValue::from_str(&percent_encode(&name)).unwrap_or(axum::http::HeaderValue::from_static("shared")));
            hd.insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            r
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn percent_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn router(w: Arc<Web>) -> axum::Router {
    axum::Router::new()
        .route("/api/printer", axum::routing::get(printer_info))
        .route("/api/jobs", axum::routing::get(jobs).post(print))
        .route("/api/jobs/{id}/{action}", axum::routing::post(job_action))
        .route("/api/events", axum::routing::get(events))
        .route("/api/printer/log", axum::routing::get(printer_log))
        .route("/share", axum::routing::post(share))
        .route("/api/shared/{id}", axum::routing::get(shared))
        .merge(crate::web_scan::routes())
        .merge(crate::web_draft::routes())
        .merge(crate::send::routes())
        .merge(crate::web_admin::routes())
        .merge(crate::web_device::routes())
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(w)
        .fallback(crate::spa::serve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_percent_decoded() {
        assert_eq!(percent_decode("Mar%C3%ADa%20Jos%C3%A9"), "María José");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        h
    }

    #[test]
    fn who_is_asking() {
        let web = WebConfig { admins: vec!["alice".into()], ..Default::default() };
        let guests = web.guest_nets().unwrap();
        let lan: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        let proxy: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let outside: SocketAddr = "203.0.113.9:5000".parse().unwrap();

        // A guest at home, named by cookie.
        let w = identify(&web, &guests, lan, &headers(&[("cookie", "a=1; iw_device=abc123; iw_name=Mar%C3%ADa")])).unwrap();
        assert_eq!((w.user, w.name.as_deref(), w.device.as_deref(), w.admin), (None, Some("María"), Some("abc123"), false));
        // The user header is ignored unless the proxy sent it.
        let w = identify(&web, &guests, lan, &headers(&[("remote-user", "alice")])).unwrap();
        assert_eq!((w.user, w.admin), (None, false));
        // From outside, straight in: refused, whatever the headers claim.
        assert!(identify(&web, &guests, outside, &headers(&[("remote-user", "alice")])).is_err());
        // Through the proxy: signed in (an admin), or refused when the proxy forwards an outsider unsigned.
        let w = identify(&web, &guests, proxy, &headers(&[("remote-user", "alice"), ("x-forwarded-for", "203.0.113.9")])).unwrap();
        assert_eq!((w.user.as_deref(), w.admin), (Some("alice"), true));
        assert!(identify(&web, &guests, proxy, &headers(&[("x-forwarded-for", "203.0.113.9")])).is_err());
        // Proxied from home without signing in: a guest. On the proxy's own machine: local.
        assert!(identify(&web, &guests, proxy, &headers(&[("x-forwarded-for", "8.8.8.8, 192.168.7.7")])).is_ok());
        assert!(identify(&web, &guests, proxy, &headers(&[])).is_ok());
        // IPv4 seen as IPv6 (a dual-stack listener) is still the home network.
        assert!(identify(&web, &guests, "[::ffff:192.168.1.20]:5000".parse().unwrap(), &headers(&[])).is_ok());
        // A device id that is not a plain token is dropped.
        let w = identify(&web, &guests, lan, &headers(&[("x-inkwell-device", "a;b")])).unwrap();
        assert_eq!(w.device, None);
    }

    #[test]
    fn who_may_change_a_job() {
        let mut job = Job {
            id: 1,
            user: "x".into(),
            title: "t".into(),
            options: vec![],
            copies: 1,
            state: inkwell_spool::State::Pending,
            cancel_requested: false,
            created: 0,
            started: None,
            finished: None,
            pages: None,
            bytes: None,
            message: None,
            incoming: false,
            attrs: Default::default(),
            progress: None,
            reason: None,
            held: None,
        };
        let guest = Who { device: Some("d1".into()), ..Default::default() };
        let other = Who { device: Some("d2".into()), ..Default::default() };
        assert!(guest.may_change(&job), "a job sent over IPP: anyone at home, as IPP allows");
        job.attrs.insert("web-device".into(), "d1".into());
        assert!(guest.may_change(&job));
        assert!(!other.may_change(&job));
        assert!(Who { admin: true, ..Default::default() }.may_change(&job));
        job.attrs.insert("web-user".into(), "ana".into());
        assert!(Who { user: Some("ana".into()), ..Default::default() }.may_change(&job));
        assert!(!Who { user: Some("bob".into()), ..Default::default() }.may_change(&job));
    }

    #[test]
    fn png_becomes_jpeg() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("shot");
        {
            let f = std::io::BufWriter::new(std::fs::File::create(&p).unwrap());
            let mut e = png::Encoder::new(f, 4, 2);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            let mut w = e.write_header().unwrap();
            // Opaque red, then fully transparent (→ white).
            let px: Vec<u8> = (0..8).flat_map(|i| if i < 4 { [255, 0, 0, 255] } else { [0, 0, 0, 0] }).collect();
            w.write_image_data(&px).unwrap();
        }
        assert!(is_png(&p));
        png_to_jpeg(&p).unwrap();
        assert_eq!(crate::job::DocFormat::sniff(&p).unwrap(), crate::job::DocFormat::Jpeg);
        let (f, px) = inkwell_scan::decode_jpeg(&std::fs::read(&p).unwrap(), 3).unwrap();
        assert_eq!((f.width, f.height), (4, 2));
        assert!(px[0] > 200 && px[1] < 60, "red stays red: {:?}", &px[..3]);
        assert!(px[12..15].iter().all(|&v| v > 230), "transparent becomes white: {:?}", &px[12..15]);
    }

    #[test]
    fn choices_from_a_query() {
        let q: std::collections::HashMap<String, String> = [("copies", "2"), ("quality", "5"), ("page-ranges", "1-3"), ("title", "a.pdf"), ("sides", "")]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let (c, title) = choices_from_query(&q).unwrap();
        assert_eq!((c.copies, c.quality, c.page_ranges.as_deref(), c.sides, title.as_deref()), (Some(2), Some(5), Some("1-3"), None, Some("a.pdf")));
        let bad: std::collections::HashMap<String, String> = [("copies".to_string(), "two".to_string())].into();
        assert!(choices_from_query(&bad).unwrap_err().contains("copies"));
        let unknown: std::collections::HashMap<String, String> = [("staple".to_string(), "yes".to_string())].into();
        assert!(choices_from_query(&unknown).is_err());
    }
}

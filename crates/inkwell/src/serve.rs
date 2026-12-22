//! `inkwell serve`: the IPP printer, the queue worker and the status poller in one process.
//!
//! HTTP is axum on tokio; each IPP request body is streamed to a file under the spool (bounded
//! by the configured document size) and then handled on a blocking thread, since the spool is
//! SQLite and the codec is synchronous. The worker runs the queue on its own thread; the poller
//! reads LEDM status and supplies every [`POLL_EVERY`] ([`POLL_BUSY`] while busy) and keeps the IPP printer state current.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State as AxState;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use inkwell_device::{DeviceStatus, Printer};
use inkwell_ipp::{Live, Origin, PrinterState, Supply};
use inkwell_ledm::{ConsumableState, StatusCategory};

use crate::config::Config;

pub const POLL_EVERY: Duration = Duration::from_secs(20);
/// How often while a job is queued or printing, or the printer is not idle (a fault shows, and clears, within seconds).
pub const POLL_BUSY: Duration = Duration::from_secs(3);

struct App {
    printer: Arc<inkwell_ipp::Printer>,
    max_body: u64,
    /// None when the device's scan capabilities could not be read at startup.
    scanner: Option<Arc<inkwell_escl::Scanner>>,
}

/// IPP printer state from LEDM status, and whether a job is printing.
pub fn live_from(status: Option<&DeviceStatus>, printing: bool, queued: i32) -> Live {
    let mut reasons: Vec<String> = Vec::new();
    let mut message = Vec::new();
    let mut supplies = Vec::new();
    let mut state = if printing { PrinterState::Processing } else { PrinterState::Idle };
    match status {
        None => {
            reasons.push("offline-report".into());
            message.push("printer status unreadable".to_string());
        }
        Some(s) => {
            for c in &s.status.categories {
                let r = match c {
                    StatusCategory::OutOfPaper => Some("media-empty-error"),
                    StatusCategory::Jam => Some("media-jam-error"),
                    StatusCategory::DoorOpen => Some("door-open-error"),
                    StatusCategory::CartridgeMissing => Some("marker-supply-missing-error"),
                    StatusCategory::SingleCartridgeMode => Some("marker-supply-missing-warning"),
                    _ => None,
                };
                if let Some(r) = r {
                    reasons.push(r.into());
                }
                // Errors in words, first; the single-cartridge warning is said by the supply below.
                if c.blocks_printing() {
                    message.insert(0, c.describe());
                } else if let StatusCategory::Other(_) = c {
                    message.push(c.describe());
                }
                if c.blocks_printing() {
                    state = PrinterState::Stopped;
                }
                if matches!(c, StatusCategory::Processing | StatusCategory::Busy | StatusCategory::Scanning) && state == PrinterState::Idle {
                    state = PrinterState::Processing;
                }
            }
            for c in &s.consumables {
                let (name, color) = match c.label.as_str() {
                    "K" => ("Black ink".to_string(), "#000000"),
                    "CMY" => ("Tri-color ink".to_string(), "#00FFFF#FF00FF#FFFF00"),
                    other => (format!("{other} ink"), "none"),
                };
                let level = match c.state {
                    ConsumableState::Missing => -1,
                    _ => c.percent_remaining.map(i32::from).unwrap_or(-2),
                };
                match c.state {
                    ConsumableState::Missing => message.push(format!("{name} cartridge missing")),
                    ConsumableState::Low | ConsumableState::VeryLow => {
                        if !reasons.iter().any(|r| r == "marker-supply-low-warning") {
                            reasons.push("marker-supply-low-warning".into());
                        }
                        message.push(format!("{name} low"));
                    }
                    _ => {}
                }
                supplies.push(Supply { name, color: color.to_string(), level });
            }
        }
    }
    if reasons.is_empty() {
        reasons.push("none".into());
    }
    Live { state, reasons, message: message.join("; "), changed: inkwell_ipp::now(), supplies, queued }
}

/// A pause on top of the device's state: stopped and `paused` (IPP's keyword), or
/// `moving-to-paused` while the job printing finishes.
pub fn apply_pause(live: &mut Live, paused: Option<&inkwell_spool::Paused>) {
    live.reasons.retain(|r| r != "paused" && r != "moving-to-paused");
    let Some(p) = paused else {
        if live.message.starts_with("Paused") {
            live.message = live.message.split_once("; ").map(|(_, rest)| rest.to_string()).unwrap_or_default();
        }
        // Stopped only by the pause: ready again at once (the next poll says what the device says).
        if live.state == PrinterState::Stopped && !live.reasons.iter().any(|r| r.ends_with("-error")) {
            live.state = PrinterState::Idle;
        }
        if live.reasons.is_empty() {
            live.reasons.push("none".into());
        }
        return;
    };
    live.reasons.retain(|r| r != "none");
    if live.state == PrinterState::Processing {
        live.reasons.push("moving-to-paused".into());
    } else {
        live.state = PrinterState::Stopped;
        live.reasons.push("paused".into());
    }
    let by = if p.by.is_empty() { String::new() } else { format!(" by {}", p.by) };
    if !live.message.starts_with("Paused") {
        live.message = if live.message.is_empty() { format!("Paused{by}") } else { format!("Paused{by}; {}", live.message) };
    }
}

/// What the printer log records: a change of state or reasons, or of an ink level.
#[derive(Default)]
struct Logged {
    started: bool,
    state: Option<(PrinterState, Vec<String>)>,
    inks: Vec<(String, i32)>,
}

pub fn state_word(s: PrinterState) -> &'static str {
    match s {
        PrinterState::Idle => "idle",
        PrinterState::Processing => "processing",
        PrinterState::Stopped => "stopped",
    }
}

impl Logged {
    /// The lines to log for `new` (kind, detail), and remembers it.
    fn changes(&mut self, new: &Live) -> Vec<(&'static str, serde_json::Value)> {
        let mut out = Vec::new();
        // Working/idle flips with every job; the log keeps what a person would want to know.
        let quiet = |s: PrinterState| if s == PrinterState::Processing { PrinterState::Idle } else { s };
        // Pauses are logged by whoever pauses (with their name), not seen here.
        let paused = new.reasons.iter().any(|r| r == "paused" || r == "moving-to-paused");
        let reasons: Vec<String> = new.reasons.iter().filter(|r| *r != "paused" && *r != "moving-to-paused").cloned().collect();
        let state = if paused && new.state == PrinterState::Stopped && !reasons.iter().any(|r| r.ends_with("-error")) { PrinterState::Idle } else { new.state };
        let key = (quiet(state), if reasons.is_empty() { vec!["none".to_string()] } else { reasons });
        if !self.started {
            out.push(("start", serde_json::json!({ "version": env!("CARGO_PKG_VERSION") })));
            self.started = true;
        } else if self.state.as_ref() != Some(&key) {
            out.push(("state", serde_json::json!({})));
        }
        self.state = Some(key);
        let inks: Vec<(String, i32)> = new.supplies.iter().map(|s| (s.name.clone(), s.level)).collect();
        if !self.inks.is_empty() && inks != self.inks && !inks.is_empty() {
            let detail: serde_json::Map<String, serde_json::Value> = inks.iter().map(|(n, l)| (n.clone(), (*l).into())).collect();
            out.push(("ink", serde_json::Value::Object(detail)));
        }
        if !inks.is_empty() {
            self.inks = inks;
        }
        out
    }
}

fn poll(cfg: &Config, device: &dyn Printer, live: &RwLock<Live>) {
    let mut logged = Logged::default();
    loop {
        let status = inkwell_device::read_status(device).inspect_err(|e| tracing::warn!("status: {e}")).ok();
        let (printing, queued) = inkwell_spool::Spool::open(&cfg.spool_dir)
            .and_then(|s| s.list(1000))
            .map(|jobs| (jobs.iter().any(|j| j.state == inkwell_spool::State::Processing), jobs.iter().filter(|j| !j.state.is_terminal()).count() as i32))
            .unwrap_or((false, 0));
        let mut new = live_from(status.as_ref(), printing, queued);
        apply_pause(&mut new, inkwell_spool::paused(&cfg.spool_dir).as_ref());
        {
            let mut cur = live.write().unwrap();
            let changed = cur.state != new.state || cur.reasons != new.reasons;
            let when = if changed { new.changed } else { cur.changed };
            if changed {
                tracing::info!(state = ?new.state, reasons = ?new.reasons, "printer state");
            }
            *cur = Live { changed: when, ..new };
        }
        {
            let cur = live.read().unwrap().clone();
            let lines = logged.changes(&cur);
            if !lines.is_empty()
                && let Err(e) = inkwell_spool::Spool::open(&cfg.spool_dir).and_then(|s| {
                    lines.iter().try_for_each(|(kind, detail)| s.log_event(kind, state_word(cur.state), &cur.reasons, &cur.message, detail).map(|_| ()))
                })
            {
                tracing::warn!("printer log: {e}");
            }
        }
        // Often while something happens (a job, a fault being fixed), rarely when all is quiet.
        let busy = printing || queued > 0 || live.read().unwrap().state != PrinterState::Idle;
        // A pause or resume is seen within a second (and logged), whatever the device's pace.
        let was_paused = inkwell_spool::paused(&cfg.spool_dir).is_some();
        let until = std::time::Instant::now() + if busy { POLL_BUSY } else { POLL_EVERY };
        while std::time::Instant::now() < until && inkwell_spool::paused(&cfg.spool_dir).is_some() == was_paused {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

async fn ipp(AxState(app): AxState<Arc<App>>, headers: HeaderMap, body: Body) -> Response {
    if headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|v| v.split(';').next().unwrap_or("").trim()) != Some("application/ipp") {
        return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected application/ipp").into_response();
    }
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost").to_string();
    let dir = app.printer.spool_dir.join("incoming");
    let path = dir.join(format!("req-{}-{}", std::process::id(), REQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    // Stream the body to disk, bounded.
    let written: Result<(), String> = async {
        tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
        let mut f = tokio::fs::File::create(&path).await.map_err(|e| e.to_string())?;
        let mut stream = body.into_data_stream();
        let mut n = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            n += chunk.len() as u64;
            if n > app.max_body {
                return Err("request too large".into());
            }
            tokio::io::AsyncWriteExt::write_all(&mut f, &chunk).await.map_err(|e| e.to_string())?;
        }
        tokio::io::AsyncWriteExt::flush(&mut f).await.map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = written {
        let _ = tokio::fs::remove_file(&path).await;
        tracing::info!("IPP request refused: {e}");
        return (StatusCode::PAYLOAD_TOO_LARGE, e).into_response();
    }
    let app2 = app.clone();
    let p2 = path.clone();
    let reply = tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&p2).map_err(|e| e.to_string())?;
        let origin = Origin { host, tls: false };
        Ok::<_, String>(inkwell_ipp::handle_stream(&app2.printer, std::io::BufReader::new(f), &origin))
    })
    .await;
    let _ = tokio::fs::remove_file(&path).await;
    match reply {
        Ok(Ok(bytes)) => ([(header::CONTENT_TYPE, "application/ipp")], bytes).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn icon(axum::extract::Path(file): axum::extract::Path<String>) -> Response {
    match inkwell_ipp::icon::SIZES.iter().find(|s| file == format!("icon-{s}.png")) {
        Some(&s) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=86400")], inkwell_ipp::icon::png(s)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn escl_error(e: inkwell_escl::Error) -> Response {
    use inkwell_escl::Error as E;
    let code = match &e {
        E::Invalid(_) => StatusCode::CONFLICT,
        E::Busy => StatusCode::SERVICE_UNAVAILABLE,
        E::NotFound => StatusCode::NOT_FOUND,
        E::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    if !matches!(e, E::NotFound) {
        tracing::info!("eSCL: {e}");
    }
    (code, e.to_string()).into_response()
}

fn xml(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], body).into_response()
}

fn scanner(app: &App) -> Result<Arc<inkwell_escl::Scanner>, Response> {
    app.scanner.clone().ok_or_else(|| (StatusCode::SERVICE_UNAVAILABLE, "scanner unavailable").into_response())
}

async fn escl_caps(AxState(app): AxState<Arc<App>>) -> Response {
    match scanner(&app) {
        Ok(s) => xml(s.capabilities()),
        Err(r) => r,
    }
}

async fn escl_status(AxState(app): AxState<Arc<App>>) -> Response {
    match scanner(&app) {
        Ok(s) => xml(s.status()),
        Err(r) => r,
    }
}

async fn escl_create(AxState(app): AxState<Arc<App>>, headers: HeaderMap, body: String) -> Response {
    let s = match scanner(&app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost").to_string();
    match tokio::task::spawn_blocking(move || s.create(&body)).await {
        Ok(Ok(id)) => (StatusCode::CREATED, [(header::LOCATION, format!("http://{host}/eSCL/ScanJobs/{id}"))]).into_response(),
        Ok(Err(e)) => escl_error(e),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn escl_job(AxState(app): AxState<Arc<App>>, axum::extract::Path((id, what)): axum::extract::Path<(String, String)>) -> Response {
    let s = match scanner(&app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match what.as_str() {
        "NextDocument" => match tokio::task::spawn_blocking(move || s.next_document(&id)).await {
            Ok(Ok(doc)) => ([(header::CONTENT_TYPE, doc.mime)], doc.data).into_response(),
            Ok(Err(e)) => escl_error(e),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        },
        "ScanImageInfo" => match s.image_info(&id) {
            Ok(x) => xml(x),
            Err(e) => escl_error(e),
        },
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn escl_delete(AxState(app): AxState<Arc<App>>, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    match scanner(&app) {
        Ok(s) => match s.delete(&id) {
            Ok(()) => StatusCode::OK.into_response(),
            Err(e) => escl_error(e),
        },
        Err(r) => r,
    }
}

/// The scanner (shared by eSCL and SANE), from the device's scan capabilities.
fn make_scanner(device: &Arc<dyn Printer>) -> Option<Arc<inkwell_scan::Scanner>> {
    let caps = device
        .ledm_get(inkwell_ledm::PATH_SCAN_CAPS)
        .map_err(|e| e.to_string())
        .and_then(|r| inkwell_ledm::ScanCaps::parse(&r.text()).map_err(|e| e.to_string()));
    match caps {
        Ok(c) => Some(Arc::new(inkwell_scan::Scanner::new(device.clone(), c))),
        Err(e) => {
            tracing::warn!("scan capabilities unreadable ({e}); scanning is off until restart");
            None
        }
    }
}

/// The eSCL front of the scanner.
fn make_escl(scan: &Arc<inkwell_scan::Scanner>, st: &inkwell_ipp::Static, ipp: &inkwell_ipp::IppConfig, device_id: &str) -> Arc<inkwell_escl::Scanner> {
    let id = inkwell_ledm::parse_device_id(device_id);
    let info = inkwell_escl::Info {
        make_and_model: st.make_and_model.clone(),
        serial: id.iter().find(|(k, _)| k == "SN").map(|(_, v)| v.clone()).unwrap_or_default(),
        // The scanner is the same device, so it shares the printer's UUID (as AirPrint devices do).
        uuid: st.uuid.clone(),
        admin_uri: String::new(),
        icon_uri: format!("{}/icon-128.png", ipp.path),
    };
    Arc::new(inkwell_escl::Scanner::new(scan.clone(), info))
}

/// The SANE network scanner, on its own threads.
fn start_sane(sane: &crate::config::SaneConfig, scan: &Arc<inkwell_scan::Scanner>, st: &inkwell_ipp::Static) -> Result<(), String> {
    let listener = std::net::TcpListener::bind(sane.listen).map_err(|e| format!("SANE: listen {}: {e}", sane.listen))?;
    let (vendor, model) = st.make_and_model.trim_end_matches(" series").split_once(' ').unwrap_or(("", st.make_and_model.as_str()));
    let info = inkwell_sane::DeviceInfo { name: "inkwell".into(), vendor: vendor.into(), model: format!("{model} (inkwell)"), kind: "flatbed scanner".into() };
    let srv = Arc::new(inkwell_sane::Server::new(scan.clone(), info, sane.server_config()?));
    tracing::info!(listen = %sane.listen, "SANE scanner listening");
    std::thread::Builder::new().name("sane-accept".into()).spawn(move || srv.serve(listener)).map_err(|e| e.to_string())?;
    Ok(())
}

static REQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Plain-text status, for scripts and when the web app is not built in.
async fn status_page(AxState(app): AxState<Arc<App>>) -> Response {
    let live = app.printer.live();
    let mut s = format!("{}\n{}\nstate: {:?}; {}\n", app.printer.cfg.name, app.printer.st.make_and_model, live.state, live.reasons.join(", "));
    for sup in &live.supplies {
        s.push_str(&format!("{}: {}\n", sup.name, if sup.level >= 0 { format!("{} %", sup.level) } else { "unknown".into() }));
    }
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], s).into_response()
}

/// `avahi`: where to write the Avahi service file, and the admin URL it advertises.
pub fn run(cfg: Config, device: Arc<dyn Printer>, avahi: Option<(PathBuf, String)>) -> Result<(), String> {
    let ipp_cfg = cfg.ipp.clone().ok_or("the config has no ipp section")?;
    let ppd = inkwell_ppd::Ppd::open(&cfg.ppd).map_err(|e| e.to_string())?;
    let device_id = device.device_id().inspect_err(|e| tracing::warn!("device ID unreadable ({e}); using the PPD's")).unwrap_or_default();
    let mut st = inkwell_ipp::Static::new(&ppd, &device_id, ipp_cfg.uuid.as_deref(), cfg.defaults.clone())?;
    st.two_sided = cfg.manual_duplex.is_some();
    tracing::info!(name = %ipp_cfg.name, uuid = %st.uuid, model = %st.make_and_model, media = st.media.len(), "printer");
    if let Some((path, admin_url)) = &avahi {
        // Whole or not at all: avahi-daemon may read it at any moment.
        let text = inkwell_ipp::dnssd::avahi_service(&ipp_cfg, &st, admin_url, true);
        let tmp = path.with_extension("partial");
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| format!("writing {}: {e}", path.display()))?;
        tracing::info!(path = %path.display(), "Avahi service file written");
    }
    let live = Arc::new(RwLock::new(Live::default()));
    let cfg = Arc::new(cfg);

    {
        let (cfg, device, live) = (cfg.clone(), device.clone(), live.clone());
        std::thread::Builder::new().name("status".into()).spawn(move || poll(&cfg, device.as_ref(), &live)).map_err(|e| e.to_string())?;
    }
    {
        let (cfg, device) = (cfg.clone(), device.clone());
        std::thread::Builder::new()
            .name("worker".into())
            .spawn(move || {
                loop {
                    if let Err(e) = crate::worker::run_queue(&cfg, device.as_ref(), None, false) {
                        tracing::error!("worker: {e}; restarting in 5 s");
                        std::thread::sleep(Duration::from_secs(5));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
    }

    let max_body = ipp_cfg.max_document_bytes + (1 << 20);
    let listen = ipp_cfg.listen;
    let path = ipp_cfg.path.clone();
    let scan = make_scanner(&device);
    if let (Some(sane), Some(scan)) = (&cfg.sane, &scan) {
        start_sane(sane, scan, &st)?;
    }
    let scanner = scan.as_ref().map(|s| make_escl(s, &st, &ipp_cfg, &device_id));
    let printer = Arc::new(inkwell_ipp::Printer { cfg: ipp_cfg, st, live, spool_dir: cfg.spool_dir.clone() });
    let web = crate::web::Web::new(cfg.clone(), printer.clone(), scan.clone(), device.clone())?;
    let app = Arc::new(App { printer, max_body, scanner });
    let router = axum::Router::new()
        .route(&path, axum::routing::post(ipp))
        .route(&format!("{path}/{{file}}"), axum::routing::get(icon))
        .route("/", axum::routing::get(crate::spa::serve).post(ipp))
        .route("/status.txt", axum::routing::get(status_page))
        .route("/eSCL/ScannerCapabilities", axum::routing::get(escl_caps))
        .route("/eSCL/ScannerStatus", axum::routing::get(escl_status))
        .route("/eSCL/ScanJobs", axum::routing::post(escl_create))
        .route("/eSCL/ScanJobs/{id}", axum::routing::delete(escl_delete))
        .route("/eSCL/ScanJobs/{id}/{what}", axum::routing::get(escl_job))
        .with_state(app)
        .merge(crate::web::router(web));
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(listen).await.map_err(|e| format!("listen {listen}: {e}"))?;
        tracing::info!(%listen, %path, "IPP printer listening");
        // Not a graceful shutdown: it would wait for every connection, and the web app's event
        // streams never end.
        tokio::select! {
            r = axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()) => r.map_err(|e| e.to_string()),
            () = stop_signal() => Ok(()),
        }
    })
}

/// SIGTERM (podman stop, systemd) or SIGINT. As a container's PID 1 the process has no default
/// action for them, so without this a stop waits for the SIGKILL. Returning ends the process,
/// worker and all; a job cut off mid-print is aborted at the next start (its heartbeat is stale).
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    tracing::info!("stopping");
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkwell_ledm::{Consumable, ProductStatus};

    #[test]
    fn the_log_keeps_what_matters() {
        let mut l = Logged::default();
        let mut live = live_from(None, false, 0);
        live.reasons = vec!["none".into()];
        live.supplies = vec![Supply { name: "Black ink".into(), color: "#000000".into(), level: 80 }];
        let kinds = |v: Vec<(&str, serde_json::Value)>| v.into_iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>();
        assert_eq!(kinds(l.changes(&live)), ["start"]);
        assert!(l.changes(&live).is_empty(), "nothing new");
        live.state = PrinterState::Processing;
        assert!(l.changes(&live).is_empty(), "a job printing is not news");
        live.supplies[0].level = 78;
        let c = l.changes(&live);
        assert_eq!((c[0].0, c[0].1["Black ink"].as_i64()), ("ink", Some(78)));
        apply_pause(&mut live, Some(&inkwell_spool::Paused { by: "ana".into(), since: 0 }));
        assert!(l.changes(&live).is_empty(), "a pause is logged by the one who pauses");
        apply_pause(&mut live, None);
        live.state = PrinterState::Stopped;
        live.reasons = vec!["media-empty-error".into()];
        assert_eq!(kinds(l.changes(&live)), ["state"]);
    }

    #[test]
    fn a_pause_stops_the_printer() {
        let p = inkwell_spool::Paused { by: "ana".into(), since: 0 };
        let mut l = live_from(None, false, 0);
        l.reasons = vec!["none".into()];
        l.message.clear();
        apply_pause(&mut l, Some(&p));
        assert_eq!((l.state, l.reasons.as_slice(), l.message.as_str()), (PrinterState::Stopped, &["paused".to_string()][..], "Paused by ana"));
        apply_pause(&mut l, Some(&p));
        assert_eq!(l.message, "Paused by ana", "said once");
        let mut busy = live_from(None, true, 1);
        apply_pause(&mut busy, Some(&p));
        assert_eq!(busy.state, PrinterState::Processing);
        assert!(busy.reasons.contains(&"moving-to-paused".to_string()));
        apply_pause(&mut busy, None);
        assert!(!busy.reasons.iter().any(|r| r.contains("paused")));
        apply_pause(&mut l, None);
        assert_eq!((l.state, l.reasons.as_slice(), l.message.as_str()), (PrinterState::Idle, &["none".to_string()][..], ""), "resumed: ready again");
        let mut jam = live_from(None, false, 0);
        jam.state = PrinterState::Stopped;
        jam.reasons = vec!["media-jam-error".into()];
        apply_pause(&mut jam, Some(&p));
        apply_pause(&mut jam, None);
        assert_eq!(jam.state, PrinterState::Stopped, "a jam still stops it");
    }

    #[test]
    fn our_printer_today() {
        // What the probe saw: single-cartridge mode, CMY missing, K used at 79 %.
        let s = DeviceStatus {
            status: ProductStatus {
                categories: vec![StatusCategory::SingleCartridgeMode, StatusCategory::UsedConsumable, StatusCategory::Ready],
                alerts: vec![],
            },
            consumables: vec![
                Consumable { label: "CMY".into(), state: ConsumableState::Missing, brand: None, percent_remaining: None },
                Consumable { label: "K".into(), state: ConsumableState::Used, brand: Some("HP".into()), percent_remaining: Some(79) },
            ],
        };
        let l = live_from(Some(&s), false, 0);
        assert_eq!(l.state, PrinterState::Idle);
        assert_eq!(l.reasons, vec!["marker-supply-missing-warning"]);
        assert_eq!(l.supplies.iter().map(|s| (s.name.as_str(), s.level)).collect::<Vec<_>>(), vec![("Tri-color ink", -1), ("Black ink", 79)]);
        assert_eq!(l.message, "Tri-color ink cartridge missing");

        let jam = DeviceStatus { status: ProductStatus { categories: vec![StatusCategory::Jam], alerts: vec![] }, consumables: vec![] };
        let l = live_from(Some(&jam), true, 1);
        assert_eq!((l.state, l.reasons.as_slice()), (PrinterState::Stopped, &["media-jam-error".to_string()][..]));
        assert_eq!(l.message, "paper jam: clear the jammed paper");
        let odd = DeviceStatus {
            status: ProductStatus { categories: vec![StatusCategory::OutOfPaper, StatusCategory::Other("inkSystemPriming".into())], alerts: vec![] },
            consumables: vec![],
        };
        let l = live_from(Some(&odd), false, 0);
        assert_eq!(l.message, "out of paper: load paper in the tray; printer reports \"inkSystemPriming\"");
        let l = live_from(None, false, 0);
        assert_eq!(l.reasons, vec!["offline-report"]);
    }
}

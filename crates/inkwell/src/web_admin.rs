//! The admin page's API (admins only: signed-in users named in `web.admins`).
//!
//! - `GET /api/admin`: the server (version, since when), printing paused or not, usage per
//!   person (30 days and all time), the spool's storage, and the settings in effect, read only.
//!   The settings come from the config file and are changed there, not here.
//! - `POST /api/admin/pause`, `POST /api/admin/resume`: printing (see [`inkwell_spool::PAUSED_FILE`]).
//! - `POST /api/admin/cancel-all`: cancels every job that has not ended: `{canceled: n}`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use inkwell_spool::{CancelResult, Spool};
use serde_json::{Value, json};

use crate::config::Config;
use crate::web::{Web, Who, err};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<SocketAddr>;

static STARTED: OnceLock<i64> = OnceLock::new();

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn admin(w: &Web, peer: SocketAddr, h: &HeaderMap) -> Result<Who, Response> {
    let who = w.who(peer, h)?;
    if !who.admin {
        return Err(err(StatusCode::FORBIDDEN, "for admins only"));
    }
    Ok(who)
}

/// Bytes and files under `dir`, not following links.
fn du(dir: &Path) -> (u64, u64) {
    let mut out = (0, 0);
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            let (b, n) = du(&e.path());
            out = (out.0 + b, out.1 + n);
        } else if m.is_file() {
            out = (out.0 + m.len(), out.1 + 1);
        }
    }
    out
}

/// The spool directory's top-level entries (jobs' documents, scans, drafts, the database), largest first.
fn storage(dir: &Path) -> Value {
    let mut parts: Vec<(String, u64, u64)> = Vec::new();
    let mut db = (0, 0);
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                let (b, n) = du(&e.path());
                parts.push((name, b, n));
            } else if m.is_file() {
                db = (db.0 + m.len(), db.1 + 1);
            }
        }
    }
    parts.push(("files".into(), db.0, db.1));
    parts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let total: u64 = parts.iter().map(|p| p.1).sum();
    json!({
        "path": dir.display().to_string(),
        "total": total,
        "parts": parts.iter().map(|(name, bytes, files)| json!({ "name": name, "bytes": bytes, "files": files })).collect::<Vec<_>>(),
    })
}

/// The settings in effect, as an admin wants to read them: no secrets (token files are named,
/// never read), no driver internals.
fn settings(cfg: &Config) -> Value {
    let ipp = cfg.ipp.as_ref();
    let send = &cfg.send;
    json!({
        "printer": {
            "name": ipp.map(|i| i.name.clone()),
            "location": ipp.map(|i| i.location.clone()),
            "usb_serial": cfg.usb_serial,
            "defaults": cfg.defaults,
            "filters": cfg.filters.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
            "manual_duplex": cfg.manual_duplex.is_some(),
        },
        "protocols": {
            "ipp": ipp.map(|i| i.listen.to_string()),
            "sane": cfg.sane.as_ref().map(|s| json!({ "listen": s.listen.to_string(), "data_ports": s.data_ports })),
        },
        "web": {
            "admins": cfg.web.admins,
            "trusted_proxies": cfg.web.trusted_proxies,
            "guest_networks": cfg.web.guest_networks.clone().unwrap_or_else(|| vec!["home networks (private and link-local addresses)".into()]),
        },
        "ocr": cfg.ocr.as_ref().map(|o| o.languages.clone()),
        "send": {
            "paperless": send.paperless.as_ref().map(|p| match (&p.inbox, &p.url) {
                (Some(dir), _) => json!({ "inbox": dir.display().to_string(), "guests": p.guests }),
                (None, url) => json!({ "url": url, "tags": p.tags, "guests": p.guests }),
            }),
            "folders": send.folders.iter().map(|f| json!({
                "name": f.name,
                "to": f.url.clone().or_else(|| f.dir.as_ref().map(|d| d.display().to_string())),
                "guests": f.guests,
            })).collect::<Vec<_>>(),
        },
    })
}

async fn overview(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    if let Err(r) = admin(&w, peer, &h) {
        return r;
    }
    let w2 = w.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let dir = &w2.cfg.spool_dir;
        let spool = Spool::open(dir).map_err(|e| e.to_string())?;
        let month = spool.usage(now() - 30 * 86400).map_err(|e| e.to_string())?;
        let ever = spool.usage(0).map_err(|e| e.to_string())?;
        Ok(json!({
            "server": { "version": env!("CARGO_PKG_VERSION"), "started": STARTED.get() },
            "paused": inkwell_spool::paused(dir),
            "usage": { "month": month, "ever": ever },
            "storage": storage(dir),
            "settings": settings(&w2.cfg),
        }))
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Writes or removes the pause, and shows it in the printer's state at once (not at the next poll).
fn pause(w: &Web, who: &Who, pause: bool) -> Response {
    let dir = &w.cfg.spool_dir;
    let name = who.job_user();
    let by = pause.then_some(name.as_str());
    if let Err(e) = inkwell_spool::set_paused(dir, by) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let p = inkwell_spool::paused(dir);
    let live = {
        let mut live = w.printer.live.write().unwrap();
        crate::serve::apply_pause(&mut live, p.as_ref());
        live.clone()
    };
    let (kind, said) = if pause { ("pause", format!("Paused by {name}")) } else { ("resume", format!("Resumed by {name}")) };
    if let Err(e) = Spool::open(dir).and_then(|s| s.log_event(kind, crate::serve::state_word(live.state), &live.reasons, &said, &json!({ "by": name }))) {
        tracing::warn!("printer log: {e}");
    }
    tracing::info!(by = %name, "printing {}", if pause { "paused" } else { "resumed" });
    Json(json!({ "paused": p })).into_response()
}

async fn pause_printing(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    match admin(&w, peer, &h) {
        Ok(who) => pause(&w, &who, true),
        Err(r) => r,
    }
}

async fn resume_printing(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    match admin(&w, peer, &h) {
        Ok(who) => pause(&w, &who, false),
        Err(r) => r,
    }
}

async fn cancel_all(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match admin(&w, peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let w2 = w.clone();
    let r = tokio::task::spawn_blocking(move || -> Result<usize, inkwell_spool::Error> {
        let mut spool = Spool::open(&w2.cfg.spool_dir)?;
        let open: Vec<i64> = spool.list(10_000)?.into_iter().filter(|j| !j.state.is_terminal()).map(|j| j.id).collect();
        let mut n = 0;
        for id in open {
            if !matches!(spool.cancel(id, &format!("canceled by {} (all jobs, web)", who.job_user()))?, CancelResult::AlreadyEnded(_)) {
                n += 1;
            }
        }
        Ok(n)
    })
    .await;
    match r {
        Ok(Ok(n)) => {
            tracing::info!(canceled = n, "all jobs canceled");
            Json(json!({ "canceled": n })).into_response()
        }
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub fn routes() -> axum::Router<Arc<Web>> {
    use axum::routing::{get, post};
    STARTED.get_or_init(now);
    axum::Router::new()
        .route("/api/admin", get(overview))
        .route("/api/admin/pause", post(pause_printing))
        .route("/api/admin/resume", post(resume_printing))
        .route("/api/admin/cancel-all", post(cancel_all))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_adds_up() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("scans/a")).unwrap();
        std::fs::write(d.path().join("scans/a/p1.jpg"), [0u8; 300]).unwrap();
        std::fs::write(d.path().join("scans/a/doc.json"), [0u8; 20]).unwrap();
        std::fs::write(d.path().join("spool.db"), [0u8; 100]).unwrap();
        let s = storage(d.path());
        assert_eq!(s["total"], 420);
        assert_eq!(s["parts"][0], json!({ "name": "scans", "bytes": 320, "files": 2 }));
        assert_eq!(s["parts"][1], json!({ "name": "files", "bytes": 100, "files": 1 }));
    }

    #[test]
    fn settings_never_carry_secrets() {
        let cfg: Config = serde_json::from_value(json!({
            "ppd": "/x.ppd", "hpcups": "/hpcups", "spool_dir": "/s", "defaults": {}, "filters": [],
            "send": { "paperless": { "url": "http://p", "token_file": "/run/secret/tok" },
                      "folders": [{ "name": "Files", "url": "http://f/", "token_file": "/run/secret/f" }] }
        }))
        .unwrap();
        let s = settings(&cfg).to_string();
        assert!(!s.contains("/run/secret"), "{s}");
        assert!(s.contains("http://p") && s.contains("Files"));
    }
}

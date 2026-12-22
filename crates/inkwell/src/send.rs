//! Sending a scanned document on: to Paperless-ngx (dropped in its consume folder, or posted to
//! its API with the tags chosen) or to
//! a folder (an HTTP folder that takes `PUT`, such as fileparty or WebDAV, or a directory on
//! this machine). The config's `send` section says where ([`crate::config::SendConfig`]).
//!
//! - `GET /api/send/paperless/tags`: `[{id, name, color}]`, to choose from.
//! - `POST /api/docs/{doc}/send` `{to, name?, tags?, ocr?}`: `to` is `paperless` or a folder's
//!   name. Paperless's API answers `202 {task}` (it files the document in the background); its
//!   inbox and a folder answer `{name, url?}` once the file is stored.
//! - `GET /api/send/paperless/tasks/{task}`: `{state: pending|done|failed, id?, url?, message?}`.
//!
//! Paperless gets the plain PDF (it reads the text itself); a folder gets the searchable one
//! when asked and the config has OCR.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{ConnectInfo, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use crate::config::{FolderAuth, FolderConfig, PaperlessConfig};
use crate::web::{Web, Who, err};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<std::net::SocketAddr>;

/// What `{user}` becomes for someone not signed in.
const GUEST_FOLDER: &str = "guests";

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        // ring, not aws-lc (a C build): it lacks only the post-quantum key exchange, hence
        // the deprecation; these are the server's own neighbours (Paperless, fileparty).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .user_agent(concat!("inkwell/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("an HTTP client")
    })
}

fn secret(path: &Path) -> Result<String, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("reading the secret {}: {e}", path.display()))?;
    let s = s.trim().to_string();
    if s.is_empty() { Err(format!("the secret file {} is empty", path.display())) } else { Ok(s) }
}

fn is_guest(who: &Who) -> bool {
    who.user.is_none() && !who.admin
}

/// The places this person may send to, for the app: `{paperless, folders: [name]}`.
pub fn targets(w: &Web, who: &Who) -> serde_json::Value {
    let s = &w.cfg.send;
    let ok = |guests: bool| guests || !is_guest(who);
    json!({
        "paperless": s.paperless.as_ref().is_some_and(|p| ok(p.guests)),
        "paperless-tags": s.paperless.as_ref().is_some_and(|p| ok(p.guests) && p.api().is_some()),
        "folders": s.folders.iter().filter(|f| ok(f.guests)).map(|f| &f.name).collect::<Vec<_>>(),
    })
}

/// `{user}`'s value: the signed-in name made safe as one path segment.
fn user_segment(who: &Who) -> String {
    let Some(u) = &who.user else { return GUEST_FOLDER.into() };
    let s: String = u.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.@".contains(c) { c } else { '_' }).collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() { GUEST_FOLDER.into() } else { s }
}

/// A file name from what the person typed (or the time), ending in `ext`.
pub fn file_name(asked: Option<&str>, ext: &str) -> String {
    let s: String = asked.unwrap_or("").chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let s = s.trim().trim_start_matches('.').trim();
    let s = s.strip_suffix(&format!(".{ext}")).unwrap_or(s).trim();
    let stem: String = if s.is_empty() { format!("scan-{}", stamp()) } else { s.chars().take(120).collect() };
    format!("{stem}.{ext}")
}

/// Local time as `YYYYMMDD-HHMMSS`.
fn stamp() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    // SAFETY: localtime_r writes only the struct we hand it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// One URL path segment.
fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn with_slash(u: &str) -> String {
    if u.ends_with('/') { u.to_string() } else { format!("{u}/") }
}

// ---------------------------------------------------------------------------------------------
// Paperless

#[derive(Deserialize)]
struct TagPage {
    results: Vec<Tag>,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

/// The API's base and token; an error when Paperless is used through its inbox.
fn api(p: &PaperlessConfig) -> Result<(&str, String), String> {
    let (url, tok) = p.api().ok_or("Paperless is set up through its inbox folder: no tags or task to follow")?;
    Ok((url, secret(tok)?))
}

fn paperless_get(p: &PaperlessConfig, url: &str) -> Result<reqwest::RequestBuilder, String> {
    Ok(client().get(url).header("Authorization", format!("Token {}", api(p)?.1)).header("Accept", "application/json"))
}

async fn checked(r: reqwest::RequestBuilder, what: &str) -> Result<reqwest::Response, String> {
    let r = r.send().await.map_err(|e| format!("{what}: {e}"))?;
    if r.status().is_success() {
        return Ok(r);
    }
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    let body: String = body.chars().take(300).collect();
    Err(match status {
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => format!("{what}: the token was refused ({status})"),
        _ => format!("{what}: {status} {body}"),
    })
}

/// Every tag, by name.
pub async fn paperless_tags(p: &PaperlessConfig) -> Result<Vec<Tag>, String> {
    let mut url = format!("{}/api/tags/?page_size=1000&ordering=name", api(p)?.0);
    let mut all = vec![];
    for _ in 0..100 {
        let page: TagPage = checked(paperless_get(p, &url)?, "Paperless tags").await?.json().await.map_err(|e| format!("Paperless tags: {e}"))?;
        all.extend(page.results);
        match page.next {
            Some(n) => url = n,
            None => break,
        }
    }
    Ok(all)
}

/// The ids of the config's own tags, created when missing.
async fn config_tags(p: &PaperlessConfig, known: &[Tag]) -> Result<Vec<i64>, String> {
    let mut ids = vec![];
    for name in &p.tags {
        if let Some(t) = known.iter().find(|t| t.name.eq_ignore_ascii_case(name)) {
            ids.push(t.id);
            continue;
        }
        let (base, tok) = api(p)?;
        let r = client().post(format!("{base}/api/tags/")).header("Authorization", format!("Token {tok}")).json(&json!({ "name": name }));
        let t: Tag = checked(r, "creating a Paperless tag").await?.json().await.map_err(|e| e.to_string())?;
        ids.push(t.id);
    }
    Ok(ids)
}

/// Hands the PDF to Paperless; its answer is the id of the task that files it.
pub async fn paperless_send(p: &PaperlessConfig, pdf: Vec<u8>, name: &str, tags: &[i64]) -> Result<String, String> {
    let mut tags = tags.to_vec();
    if !p.tags.is_empty() {
        let known = paperless_tags(p).await?;
        tags.extend(config_tags(p, &known).await?);
    }
    tags.sort_unstable();
    tags.dedup();
    let title = name.strip_suffix(".pdf").unwrap_or(name).to_string();
    let part = reqwest::multipart::Part::bytes(pdf).file_name(name.to_string()).mime_str("application/pdf").map_err(|e| e.to_string())?;
    let mut form = reqwest::multipart::Form::new().part("document", part).text("title", title);
    for t in tags {
        form = form.text("tags", t.to_string());
    }
    let (base, tok) = api(p)?;
    let r = client().post(format!("{base}/api/documents/post_document/")).header("Authorization", format!("Token {tok}")).multipart(form);
    let body = checked(r, "Paperless").await?.text().await.map_err(|e| e.to_string())?;
    // A JSON string (newer versions may wrap it in an object).
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| format!("Paperless answered {body:?}"))?;
    let task = v.as_str().or_else(|| v.get("task_id").and_then(|t| t.as_str())).ok_or_else(|| format!("Paperless answered {body:?}"))?;
    if !valid_task(task) {
        return Err(format!("Paperless answered {body:?}"));
    }
    Ok(task.to_string())
}

fn valid_task(t: &str) -> bool {
    t.len() == 36 && t.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

#[derive(Deserialize)]
struct TaskInfo {
    status: String,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    related_document: Option<serde_json::Value>,
}

/// Where a Paperless task stands: `{state, id?, url?, message?}`.
pub async fn paperless_task(p: &PaperlessConfig, task: &str) -> Result<serde_json::Value, String> {
    let url = format!("{}/api/tasks/?task_id={task}", api(p)?.0);
    let list: Vec<TaskInfo> = checked(paperless_get(p, &url)?, "Paperless").await?.json().await.map_err(|e| format!("Paperless: {e}"))?;
    let Some(t) = list.into_iter().next() else { return Ok(json!({ "state": "pending" })) };
    Ok(match t.status.as_str() {
        "SUCCESS" => {
            let id = t.related_document.and_then(|d| d.as_i64().or_else(|| d.as_str().and_then(|s| s.parse().ok())));
            let base = p.public_url.as_deref().or(p.url.as_deref()).unwrap_or_default().trim_end_matches('/');
            json!({ "state": "done", "id": id, "url": id.map(|id| format!("{base}/documents/{id}/details")) })
        }
        "FAILURE" | "REVOKED" => json!({ "state": "failed", "message": t.result.unwrap_or_else(|| "Paperless could not file it".into()) }),
        _ => json!({ "state": "pending" }),
    })
}

// ---------------------------------------------------------------------------------------------
// Folders

/// Standard base64, padded.
fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for (k, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if k <= c.len() { A[(n >> shift & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Stores `data` as `name` in the folder; answers the name it got (a folder that already has
/// one by that name keeps both).
pub async fn folder_send(f: &FolderConfig, user: &str, data: Vec<u8>, name: &str) -> Result<String, String> {
    if let Some(dir) = &f.dir {
        let dir = PathBuf::from(dir.to_string_lossy().replace("{user}", user));
        let name = name.to_string();
        return tokio::task::spawn_blocking(move || store_in_dir(&dir, &name, &data)).await.map_err(|e| e.to_string())?;
    }
    let base = with_slash(&f.url.as_deref().unwrap_or_default().replace("{user}", &encode_segment(user)));
    let url = format!("{base}{}", encode_segment(name));
    let auth = match &f.token_file {
        None => None,
        Some(p) => Some(match f.auth {
            FolderAuth::Bearer => format!("Bearer {}", secret(p)?),
            FolderAuth::Basic => format!("Basic {}", base64(secret(p)?.as_bytes())),
        }),
    };
    let put = |u: &str| {
        let mut r = client().put(u).header("Content-Type", "application/pdf").body(data.clone());
        if let Some(a) = &auth {
            r = r.header("Authorization", a);
        }
        r
    };
    let what = format!("Storing in {}", f.name);
    let mut r = put(&url).send().await.map_err(|e| format!("{what}: {e}"))?;
    if r.status() == reqwest::StatusCode::CONFLICT {
        // WebDAV: the folder is missing. Make it (one level, the user's) and try again.
        let mut mk = client().request(reqwest::Method::from_bytes(b"MKCOL").expect("a method"), &base);
        if let Some(a) = &auth {
            mk = mk.header("Authorization", a);
        }
        let _ = mk.send().await;
        r = put(&url).send().await.map_err(|e| format!("{what}: {e}"))?;
    }
    if !r.status().is_success() {
        let status = r.status();
        return Err(match status {
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => format!("{what}: the token was refused ({status})"),
            _ => format!("{what}: {status}"),
        });
    }
    // fileparty (like copyparty) renames instead of overwriting and says where the file went:
    // a Location header, or the URL on the body's fourth line.
    let location = r.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let body = r.text().await.unwrap_or_default();
    let stored = location.or_else(|| body.lines().nth(3).filter(|l| l.starts_with("http") || l.starts_with('/')).map(str::to_string));
    let final_name = stored
        .as_deref()
        .and_then(|u| u.split('?').next())
        .and_then(|u| u.rsplit('/').next())
        .map(percent_decode)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| name.to_string());
    Ok(final_name)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Writes the file whole, next to any of the same name: first in a hidden subfolder (a watcher of
/// the folder, such as Paperless's consumer, never sees half a file), then linked in.
fn store_in_dir(dir: &Path, name: &str, data: &[u8]) -> Result<String, String> {
    let stage = dir.join(".inkwell-partial");
    std::fs::create_dir_all(&stage).map_err(|e| format!("making {}: {e}", stage.display()))?;
    let r = store_staged(dir, &stage, name, data);
    let _ = std::fs::remove_dir(&stage);
    r
}

fn store_staged(dir: &Path, stage: &Path, name: &str, data: &[u8]) -> Result<String, String> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    for n in 1..1000 {
        let candidate = if n == 1 { name.to_string() } else { format!("{stem} ({n}).{ext}") };
        let path = dir.join(&candidate);
        if path.exists() {
            continue;
        }
        let part = stage.join(format!("{}-{candidate}", std::process::id()));
        std::fs::write(&part, data).map_err(|e| format!("writing {}: {e}", part.display()))?;
        // hard_link fails if the name was taken meanwhile; rename would overwrite.
        match std::fs::hard_link(&part, &path) {
            Ok(()) => {
                let _ = std::fs::remove_file(&part);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&part);
                continue;
            }
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(format!("storing {}: {e}", path.display()));
            }
        }
    }
    Err("too many files of that name".into())
}

// ---------------------------------------------------------------------------------------------
// Routes

async fn tags(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let Some(p) = w.cfg.send.paperless.as_ref().filter(|p| p.guests || !is_guest(&who)) else {
        return err(StatusCode::NOT_FOUND, "Paperless is not set up here");
    };
    match paperless_tags(p).await {
        Ok(t) => Json(t).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn task(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let Some(p) = w.cfg.send.paperless.as_ref().filter(|p| p.guests || !is_guest(&who)) else {
        return err(StatusCode::NOT_FOUND, "Paperless is not set up here");
    };
    if !valid_task(&id) {
        return err(StatusCode::BAD_REQUEST, "bad task id");
    }
    match paperless_task(p, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendRequest {
    to: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    tags: Vec<i64>,
    #[serde(default)]
    ocr: bool,
}

async fn send(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Json(r): Json<SendRequest>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let (dir, meta) = match crate::web_scan::doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if meta.pages.is_empty() {
        return err(StatusCode::CONFLICT, "the document has no pages yet");
    }
    let name = file_name(r.name.as_deref(), "pdf");
    let s = &w.cfg.send;
    if r.to == "paperless" {
        let Some(p) = s.paperless.as_ref().filter(|p| p.guests || !is_guest(&who)) else {
            return err(StatusCode::NOT_FOUND, "Paperless is not set up here");
        };
        let pdf = match tokio::task::spawn_blocking(move || crate::web_scan::pdf_of(&dir, &meta)).await {
            Ok(Ok(pdf)) => pdf,
            Ok(Err(e)) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if let Some(inbox) = p.inbox.clone() {
            tracing::info!(doc, user = who.job_user(), "placing a scan in Paperless's inbox");
            return match tokio::task::spawn_blocking(move || store_in_dir(&inbox, &name, &pdf)).await {
                Ok(Ok(stored)) => Json(json!({ "name": stored, "inbox": true })).into_response(),
                Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            };
        }
        tracing::info!(doc, user = who.job_user(), "sending a scan to Paperless");
        return match paperless_send(p, pdf, &name, &r.tags).await {
            Ok(task) => (StatusCode::ACCEPTED, Json(json!({ "task": task, "name": name }))).into_response(),
            Err(e) => err(StatusCode::BAD_GATEWAY, e),
        };
    }
    let Some(f) = s.folders.iter().find(|f| f.name == r.to && (f.guests || !is_guest(&who))) else {
        return err(StatusCode::NOT_FOUND, format!("no place called {:?}", r.to));
    };
    let ocr = if r.ocr { w.cfg.ocr.clone() } else { None };
    let pdf = match tokio::task::spawn_blocking(move || match ocr {
        Some(o) => crate::web_scan::ocr_pdf(&o, &dir, &meta.pages.iter().collect::<Vec<_>>(), None),
        None => crate::web_scan::pdf_of(&dir, &meta),
    })
    .await
    {
        Ok(Ok(pdf)) => pdf,
        Ok(Err(e)) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let user = user_segment(&who);
    tracing::info!(doc, folder = f.name, user, "storing a scan");
    match folder_send(f, &user, pdf, &name).await {
        Ok(stored) => {
            let url = f.public_url.as_ref().map(|u| u.replace("{user}", &encode_segment(&user)));
            Json(json!({ "name": stored, "url": url })).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub fn routes() -> axum::Router<Arc<Web>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/send/paperless/tags", get(tags))
        .route("/api/send/paperless/tasks/{task}", get(task))
        .route("/api/docs/{doc}/send", post(send))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Multipart;
    use axum::routing::{any, get, post};
    use std::sync::Mutex;

    async fn serve(app: axum::Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{a}")
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(file_name(Some("  Tax 2026 / March.pdf "), "pdf"), "Tax 2026 _ March.pdf");
        assert_eq!(file_name(Some("..hidden"), "pdf"), "hidden.pdf");
        assert!(file_name(None, "pdf").starts_with("scan-") && file_name(Some(" "), "pdf").ends_with(".pdf"));
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(encode_segment("Ana María"), "Ana%20Mar%C3%ADa");
        assert_eq!(percent_decode("Ana%20Mar%C3%ADa%2"), "Ana María%2");
        let who = Who { user: Some("../ana".into()), ..Default::default() };
        assert_eq!(user_segment(&who), "_ana");
        assert_eq!(user_segment(&Who::default()), GUEST_FOLDER);
    }

    #[test]
    fn a_directory_keeps_both() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("Scans/ana");
        assert_eq!(store_in_dir(&d, "a.pdf", b"1").unwrap(), "a.pdf");
        assert_eq!(store_in_dir(&d, "a.pdf", b"2").unwrap(), "a (2).pdf");
        assert_eq!(std::fs::read(d.join("a.pdf")).unwrap(), b"1");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "no partial files or staging folder left");
    }

    #[tokio::test]
    async fn paperless_files_it_with_tags() {
        #[derive(Default)]
        struct Seen {
            created: Vec<String>,
            fields: Vec<(String, String)>,
            doc_len: usize,
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let auth = |h: &HeaderMap| h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Token s3cret");
        let s1 = seen.clone();
        let s2 = seen.clone();
        let app = axum::Router::new()
            .route(
                "/api/tags/",
                get(move |h: HeaderMap| async move {
                    if !auth(&h) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    Json(json!({ "count": 2, "next": null, "results": [
                        { "id": 1, "name": "Bills", "color": "#a6cee3", "text_color": "#000" },
                        { "id": 2, "name": "Health", "color": "#ff0000" } ] }))
                    .into_response()
                })
                .post(move |Json(v): Json<serde_json::Value>| async move {
                    s1.lock().unwrap().created.push(v["name"].as_str().unwrap().into());
                    (StatusCode::CREATED, Json(json!({ "id": 9, "name": v["name"] })))
                }),
            )
            .route(
                "/api/documents/post_document/",
                post(move |h: HeaderMap, mut m: Multipart| async move {
                    assert!(auth(&h));
                    while let Some(f) = m.next_field().await.unwrap() {
                        let name = f.name().unwrap().to_string();
                        if name == "document" {
                            assert_eq!(f.file_name(), Some("Tax.pdf"));
                            s2.lock().unwrap().doc_len = f.bytes().await.unwrap().len();
                        } else {
                            let v = f.text().await.unwrap();
                            s2.lock().unwrap().fields.push((name, v));
                        }
                    }
                    Json("0b7d5c2e-6a51-4c8e-9a3f-1f2e3d4c5b6a")
                }),
            )
            .route(
                "/api/tasks/",
                get(|q: axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(q.get("task_id").map(String::as_str), Some("0b7d5c2e-6a51-4c8e-9a3f-1f2e3d4c5b6a"));
                    Json(json!([{ "status": "SUCCESS", "result": "Success. New document id 42 created", "related_document": "42" }]))
                }),
            );
        let url = serve(app).await;
        let t = tempfile::tempdir().unwrap();
        let tok = t.path().join("token");
        std::fs::write(&tok, "s3cret\n").unwrap();
        let p = PaperlessConfig {
            inbox: None,
            url: Some(url.clone()),
            public_url: Some("https://docs.example".into()),
            token_file: Some(tok.clone()),
            tags: vec!["bills".into(), "Scanned".into()],
            guests: true,
        };
        let tags = paperless_tags(&p).await.unwrap();
        assert_eq!(tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Bills", "Health"]);
        let task = paperless_send(&p, b"%PDF-1.4 fake".to_vec(), "Tax.pdf", &[2]).await.unwrap();
        {
            let s = seen.lock().unwrap();
            assert_eq!(s.created, ["Scanned"], "a missing config tag is created, a known one found case-blind");
            assert_eq!(s.doc_len, 13);
            assert_eq!(s.fields, [("title".into(), "Tax".into()), ("tags".into(), "1".into()), ("tags".into(), "2".into()), ("tags".into(), "9".into())]);
        }
        let st = paperless_task(&p, &task).await.unwrap();
        assert_eq!(st, json!({ "state": "done", "id": 42, "url": "https://docs.example/documents/42/details" }));
        // A wrong token says so.
        std::fs::write(&tok, "nope").unwrap();
        let e = paperless_tags(&p).await.unwrap_err();
        assert!(e.contains("token was refused"), "{e}");
    }

    #[tokio::test]
    async fn a_folder_takes_a_put() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let l2 = log.clone();
        let made = Arc::new(Mutex::new(false));
        let app = axum::Router::new().route(
            "/{*path}",
            any(move |m: axum::http::Method, u: axum::http::Uri, h: HeaderMap, body: axum::body::Bytes| {
                let log = l2.clone();
                let made = made.clone();
                async move {
                    assert_eq!(h.get("authorization").unwrap(), "Bearer fpt_abc");
                    log.lock().unwrap().push(format!("{m} {u} {}", body.len()));
                    match m.as_str() {
                        "MKCOL" => {
                            *made.lock().unwrap() = true;
                            StatusCode::CREATED.into_response()
                        }
                        "PUT" if !*made.lock().unwrap() => StatusCode::CONFLICT.into_response(),
                        // fileparty keeps the old file and names the new one.
                        "PUT" => {
                            (StatusCode::CREATED, [("location", "/Scans/ana%20m/Tax-1766300000.pdf")], "13\nx\ny\nhttp://h/Scans/ana%20m/Tax-1766300000.pdf\n")
                                .into_response()
                        }
                        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
                    }
                }
            }),
        );
        let url = serve(app).await;
        let t = tempfile::tempdir().unwrap();
        let tok = t.path().join("token");
        std::fs::write(&tok, "fpt_abc").unwrap();
        let f = FolderConfig {
            name: "Files".into(),
            url: Some(format!("{url}/Scans/{{user}}")),
            dir: None,
            token_file: Some(tok),
            auth: FolderAuth::Bearer,
            public_url: None,
            guests: true,
        };
        let got = folder_send(&f, "ana m", b"%PDF-1.4 fake".to_vec(), "Tax.pdf").await.unwrap();
        assert_eq!(got, "Tax-1766300000.pdf");
        assert_eq!(*log.lock().unwrap(), ["PUT /Scans/ana%20m/Tax.pdf 13", "MKCOL /Scans/ana%20m/ 0", "PUT /Scans/ana%20m/Tax.pdf 13"]);
    }
}

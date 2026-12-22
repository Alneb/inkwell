//! Several scan documents at once: the list of this person's documents, a new empty one, a
//! name, and pages moved between documents (split, merge). The routes are in
//! [`crate::web_scan::routes`]; documents and pages are described there.

use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use crate::web::{Web, err};
use crate::web_scan::{Doc, doc_json, doc_of, new_id};

type St = State<Arc<Web>>;
type Peer = ConnectInfo<std::net::SocketAddr>;

/// The longest document name kept.
const NAME_MAX: usize = 120;

fn clean_name(n: &str) -> Option<String> {
    let n: String = n.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    (!n.is_empty()).then_some(n)
}

/// `GET /api/docs`: this person's documents, newest first, each with its page count and
/// first page.
pub async fn list(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let scans = &w.scans;
    scans.sweep();
    let mut docs: Vec<(String, Doc)> = std::fs::read_dir(&scans.dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            let meta = scans.load(&id)?;
            meta.owned_by(&who).then_some((id, meta))
        })
        .collect();
    docs.sort_by(|a, b| b.1.created.cmp(&a.1.created).then_with(|| a.0.cmp(&b.0)));
    let v: Vec<_> = docs
        .iter()
        .map(|(id, m)| json!({ "doc": id, "name": m.name, "created": m.created, "pages": m.pages.len(), "first": m.pages.first().map(|p| &p.file) }))
        .collect();
    Json(json!({ "docs": v })).into_response()
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct NameBody {
    #[serde(default)]
    name: Option<String>,
}

/// `POST /api/docs` `{name?}`: a new empty document.
pub async fn create(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, body: Option<Json<NameBody>>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let name = body.and_then(|b| b.0.name).as_deref().and_then(clean_name);
    w.scans.sweep();
    let id = new_id();
    let meta = Doc { device: who.device.clone(), user: who.user.clone(), created: inkwell_ipp::now(), name, pages: vec![] };
    match w.scans.save(&id, &meta) {
        Ok(()) => (StatusCode::CREATED, Json(doc_json(&id, &meta))).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `PATCH /api/docs/{doc}` `{name}`: names the document (an empty name removes it).
pub async fn rename(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Json(b): Json<NameBody>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let _g = w.scans.lock();
    let (_, mut meta) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    meta.name = b.name.as_deref().and_then(clean_name);
    match w.scans.save(&doc, &meta) {
        Ok(()) => Json(doc_json(&doc, &meta)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBody {
    /// The pages to move (indices in this document), in the order they go in.
    pages: Vec<usize>,
    /// The document they go to; a new one when left out.
    #[serde(default)]
    to: Option<String>,
    /// Where they go in it (before page `at`); at the end when left out.
    #[serde(default)]
    at: Option<usize>,
    /// The new document's name.
    #[serde(default)]
    name: Option<String>,
}

/// `POST /api/docs/{doc}/move`: pages to another document (or a new one). Answers
/// `{from: doc|null, to: doc}`; a document left empty is removed (`from: null`).
pub async fn move_pages(State(w): St, ConnectInfo(peer): Peer, h: HeaderMap, UrlPath(doc): UrlPath<String>, Json(b): Json<MoveBody>) -> Response {
    let who = match w.who(peer, &h) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let scans = &w.scans;
    let _g = scans.lock();
    let (src_dir, mut src) = match doc_of(&w, &doc, &who) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let mut seen = b.pages.clone();
    seen.sort_unstable();
    seen.dedup();
    if seen.is_empty() || seen.len() != b.pages.len() || seen.iter().any(|&i| i >= src.pages.len()) {
        return err(StatusCode::BAD_REQUEST, "pages: each page of the document at most once");
    }
    let (to, dst_dir, mut dst) = match &b.to {
        Some(t) if *t == doc => return err(StatusCode::BAD_REQUEST, "the pages are in that document already"),
        Some(t) => match doc_of(&w, t, &who) {
            Ok((d, m)) => (t.clone(), d, m),
            Err(r) => return r,
        },
        None => {
            let id = new_id();
            let name = b.name.as_deref().and_then(clean_name);
            let meta = Doc { device: who.device.clone(), user: who.user.clone(), created: inkwell_ipp::now(), name, pages: vec![] };
            let Some(d) = scans.doc_dir(&id) else { return err(StatusCode::INTERNAL_SERVER_ERROR, "bad document id") };
            (id, d, meta)
        }
    };
    let new_dir = !dst_dir.exists();
    if let Err(e) = std::fs::create_dir_all(&dst_dir) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    // Files move under new names: names are only unique within a document. Each rename is
    // noted, to be undone if one fails (no page is then half in each document).
    let mut done: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    let mut moved = Vec::with_capacity(b.pages.len());
    let mut failed = None;
    for &i in &b.pages {
        let mut p = src.pages[i].clone();
        let stem = format!("p{}", &new_id()[..12]);
        let mut rename = |f: &String, tail: &str| -> std::io::Result<String> {
            let n = format!("{stem}{tail}");
            let (from, to) = (src_dir.join(f), dst_dir.join(&n));
            std::fs::rename(&from, &to)?;
            done.push((from, to));
            Ok(n)
        };
        let r = (|| -> std::io::Result<()> {
            // A page from before raw scans were kept has its file as its raw scan.
            let raw_is_file = p.raw.as_ref() == Some(&p.file);
            p.file = rename(&p.file, ".jpg")?;
            if raw_is_file {
                p.raw = Some(p.file.clone());
            } else if let Some(r) = &p.raw {
                p.raw = Some(rename(r, ".raw.jpg")?);
            }
            if let Some(bf) = &p.base {
                p.base = Some(rename(bf, ".base.jpg")?);
            }
            if let Some(b) = &p.bare {
                p.bare = Some(rename(b, ".bare.jpg")?);
            }
            // A page from a PDF: the PDF goes along (copied; the pages left keep theirs).
            if let Some(s) = &p.pdf
                && !dst_dir.join(&s.file).exists()
            {
                std::fs::copy(src_dir.join(&s.file), dst_dir.join(&s.file))?;
            }
            // So do the pictures of its notes, and of those an undo brings back.
            for f in std::iter::once(&p.edit).chain(&p.past).chain(&p.next).flat_map(|e| crate::web_notes::images(&e.notes)) {
                if !dst_dir.join(f).exists() {
                    std::fs::copy(src_dir.join(f), dst_dir.join(f))?;
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            failed = Some(format!("moving page {}: {e}", i + 1));
            break;
        }
        moved.push(p);
    }
    let saved = match failed {
        Some(e) => Err(e),
        None => {
            let at = b.at.unwrap_or(dst.pages.len()).min(dst.pages.len());
            dst.pages.splice(at..at, moved);
            scans.save(&to, &dst).map_err(|e| e.to_string())
        }
    };
    if let Err(e) = saved {
        for (from, to) in done.iter().rev() {
            let _ = std::fs::rename(to, from);
        }
        if new_dir {
            let _ = std::fs::remove_dir_all(&dst_dir);
        }
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    for &i in &b.pages {
        for f in src.pages[i].pictures() {
            crate::web_scan::remove_page_files(&src_dir, f);
        }
    }
    let mut keep = vec![true; src.pages.len()];
    for &i in &b.pages {
        keep[i] = false;
    }
    let mut k = keep.iter();
    src.pages.retain(|_| *k.next().unwrap());
    crate::web_pdf::prune_sources(&src_dir, &src);
    let from = if src.pages.is_empty() {
        let _ = std::fs::remove_dir_all(&src_dir);
        serde_json::Value::Null
    } else {
        if let Err(e) = scans.save(&doc, &src) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        doc_json(&doc, &src)
    };
    tracing::info!(from = %doc, %to, pages = b.pages.len(), "scan pages moved");
    Json(json!({ "from": from, "to": doc_json(&to, &dst) })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Taxes 2026 \n"), Some("Taxes 2026".into()));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name("a\u{7}b"), Some("ab".into()));
        assert_eq!(clean_name(&"x".repeat(500)).unwrap().len(), NAME_MAX);
    }
}

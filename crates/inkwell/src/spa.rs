//! The web app (`web/`, Svelte), built into the binary: `web/dist` is embedded at compile time
//! (`npm run build` in `web/` first). A build without it still works: browsers get a short page
//! saying the app was not built in.
//!
//! Hashed assets (`/assets/…`) are cached for good; every other path answers with the app's
//! page, revalidated by ETag, so the app's own routes (`/scan`, `/queue`) are plain URLs.

use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
#[allow_missing = true]
struct Dist;

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webmanifest" => "application/manifest+json",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "no such API").into_response();
    }
    // The app's icons for phones' home screens (the manifest names them), drawn like the printer's.
    if let Some(size) =
        path.strip_prefix("app-icon-").and_then(|s| s.strip_suffix(".png")).and_then(|s| s.parse::<u32>().ok()).filter(|s| [192, 512].contains(s))
    {
        return ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")], inkwell_ipp::icon::png(size)).into_response();
    }
    let (name, file, immutable) = match Dist::get(path) {
        Some(f) if !path.is_empty() => (path, f, path.starts_with("assets/")),
        _ => match Dist::get("index.html") {
            Some(f) => ("index.html", f, false),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "inkwell: the web app is not built into this binary (run `npm run build` in web/, then rebuild)\n",
                )
                    .into_response();
            }
        },
    };
    let etag = format!("\"{}\"", hex(&file.metadata.sha256_hash()[..12]));
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let mut r = (StatusCode::OK, file.data.into_owned()).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime(name)));
    h.insert(header::ETAG, HeaderValue::from_str(&etag).unwrap());
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(if immutable { "public, max-age=31536000, immutable" } else { "no-cache" }));
    if name == "index.html" {
        h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    }
    r
}

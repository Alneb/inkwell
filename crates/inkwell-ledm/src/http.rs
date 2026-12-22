//! HTTP/1.1 framing for LEDM: the printer speaks plain HTTP over the USB bulk pipes of
//! interface ff/cc/00, one request at a time. Requests are built here; responses are parsed
//! incrementally from whatever chunks the bulk reads return.

use std::fmt::Write as _;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum HttpError {
    #[error("bad status line: {0:?}")]
    StatusLine(String),
    #[error("bad header line: {0:?}")]
    Header(String),
    #[error("bad chunk size: {0:?}")]
    Chunk(String),
    #[error("response head larger than {0} bytes")]
    HeadTooLarge(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }
}

/// One request; `Host` is fixed (the device ignores it but HTTP/1.1 requires it).
pub fn request(method: Method, path: &str, content_type: Option<&str>, body: &[u8]) -> Vec<u8> {
    let mut head = String::new();
    let _ = write!(head, "{} {} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: inkwell\r\n", method.as_str(), path);
    if let Some(ct) = content_type {
        let _ = write!(head, "Content-Type: {ct}\r\n");
    }
    if !body.is_empty() || matches!(method, Method::Post | Method::Put) {
        let _ = write!(head, "Content-Length: {}\r\n", body.len());
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    /// Names lower-cased, in order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

const MAX_HEAD: usize = 64 * 1024;
/// A chunk-size line longer than this is garbage, not a size.
const MAX_CHUNK_LINE: usize = 1024;

#[derive(Clone, Copy, Debug)]
enum Body {
    /// Bytes still to come.
    Length(usize),
    /// Waiting for a chunk-size line.
    ChunkSize,
    /// Bytes still to come in this chunk, then its CRLF.
    ChunkData(usize),
    ChunkEnd,
    /// After the last chunk: trailer lines until an empty one.
    Trailer,
    /// Neither header: the body ends when the pipe goes quiet (`finish`).
    UntilQuiet,
}

/// The status line and headers of a response, available as soon as they have arrived.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub status: u16,
    pub reason: String,
    /// Names lower-cased, in order.
    pub headers: Vec<(String, String)>,
}

/// Incremental response parser: `feed` bytes as they arrive until it returns a response.
/// The body is collected, or with [`Self::feed_to`] handed to a sink as it is decoded, so a
/// scan page of a hundred megabytes passes through without being held or parsed twice.
#[derive(Debug, Default)]
pub struct ResponseParser {
    buf: Vec<u8>,
    skipped: usize,
    head: Option<Head>,
    state: Option<Body>,
    body: Vec<u8>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

impl ResponseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds bytes; returns the response once it is complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Option<Response>, HttpError> {
        let mut got = Vec::new();
        let r = self.feed_to(bytes, &mut |b: &[u8]| got.extend_from_slice(b))?;
        self.body.extend_from_slice(&got);
        Ok(r.map(|mut resp| {
            if resp.body.is_empty() {
                resp.body = std::mem::take(&mut self.body);
            }
            resp
        }))
    }

    /// Adds bytes, handing the body to `sink` as it is decoded; returns the response once it is
    /// complete, with an empty body. Only a 2xx body is streamed: any other is an error message,
    /// collected and returned in the response. [`Self::head`] is there as soon as it arrived.
    pub fn feed_to(&mut self, bytes: &[u8], sink: &mut dyn FnMut(&[u8])) -> Result<Option<Response>, HttpError> {
        if self.head.as_ref().is_some_and(|h| !(200..300).contains(&h.status)) {
            let mut body = std::mem::take(&mut self.body);
            let r = self.feed_inner(bytes, &mut |b: &[u8]| body.extend_from_slice(b));
            self.body = body;
            return Ok(r?.map(|mut resp| {
                resp.body = std::mem::take(&mut self.body);
                resp
            }));
        }
        self.feed_inner(bytes, sink)
    }

    fn feed_inner(&mut self, bytes: &[u8], sink: &mut dyn FnMut(&[u8])) -> Result<Option<Response>, HttpError> {
        if self.head.is_none() {
            self.buf.extend_from_slice(bytes);
            self.skip_to_status_line();
            if !self.parse_head()? {
                return Ok(None);
            }
            let rest = std::mem::take(&mut self.buf);
            // The head decides where the body goes (see `feed_to`).
            return self.feed_to(&rest, sink);
        }
        if self.buf.is_empty() {
            return self.body_bytes(bytes, sink);
        }
        // A partial chunk-size or trailer line is waiting: join it with the new bytes.
        let mut joined = std::mem::take(&mut self.buf);
        joined.extend_from_slice(bytes);
        self.body_bytes(&joined, sink)
    }

    /// The status line and headers, once they have arrived.
    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// The LEDM pipe is one long stream shared by every exchange: the tail of a reply that was
    /// abandoned (a scan page cut off by a cancel) can still be arriving when the next reply
    /// starts. Everything before the first `HTTP/1.` is dropped.
    fn skip_to_status_line(&mut self) {
        const START: &[u8] = b"HTTP/1.";
        if self.buf.starts_with(START) || (self.buf.len() < START.len() && START.starts_with(&self.buf)) {
            return;
        }
        let cut = find(&self.buf, START).unwrap_or_else(|| {
            // Keep a tail that may be the start of a status line split across reads.
            let keep = (1..START.len()).rev().find(|&k| self.buf.len() >= k && self.buf.ends_with(&START[..k])).unwrap_or(0);
            self.buf.len() - keep
        });
        self.skipped += cut;
        self.buf.drain(..cut);
    }

    /// Bytes dropped before the status line (see [`Self::feed`]).
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// The pipe went quiet: complete a response that has no length framing.
    pub fn finish(&mut self) -> Result<Option<Response>, HttpError> {
        match self.state {
            Some(Body::UntilQuiet) => {
                let mut r = self.complete();
                r.body = std::mem::take(&mut self.body);
                Ok(Some(r))
            }
            _ => Ok(None),
        }
    }

    /// Bytes received for the response in progress (head and body so far, or the partial head).
    pub fn buffered(&self) -> usize {
        if self.head.is_some() { 1 + self.buf.len() } else { self.buf.len() }
    }

    /// Parses the head out of `buf` if it is complete; the body bytes after it stay in `buf`.
    fn parse_head(&mut self) -> Result<bool, HttpError> {
        let Some(head_end) = find(&self.buf, b"\r\n\r\n") else {
            if self.buf.len() > MAX_HEAD {
                return Err(HttpError::HeadTooLarge(MAX_HEAD));
            }
            return Ok(false);
        };
        let head = String::from_utf8_lossy(&self.buf[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let mut parts = status_line.splitn(3, ' ');
        let (Some(proto), Some(code)) = (parts.next(), parts.next()) else {
            return Err(HttpError::StatusLine(status_line.into()));
        };
        let status: u16 = code.parse().map_err(|_| HttpError::StatusLine(status_line.into()))?;
        if !proto.starts_with("HTTP/") {
            return Err(HttpError::StatusLine(status_line.into()));
        }
        let reason = parts.next().unwrap_or_default().to_string();
        let mut headers = Vec::new();
        for l in lines {
            let (n, v) = l.split_once(':').ok_or_else(|| HttpError::Header(l.into()))?;
            headers.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
        let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
        let state = if get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
            Body::ChunkSize
        } else if let Some(len) = get("content-length") {
            Body::Length(len.parse().map_err(|_| HttpError::Header(format!("content-length: {len}")))?)
        } else {
            Body::UntilQuiet
        };
        self.buf.drain(..head_end + 4);
        self.head = Some(Head { status, reason, headers });
        self.state = Some(state);
        Ok(true)
    }

    fn complete(&mut self) -> Response {
        let Head { status, reason, headers } = self.head.take().expect("head parsed");
        self.state = None;
        self.buf.clear();
        Response { status, reason, headers, body: Vec::new() }
    }

    /// Runs the body state machine over `bytes`; a partial line is kept in `buf`.
    fn body_bytes(&mut self, mut bytes: &[u8], sink: &mut dyn FnMut(&[u8])) -> Result<Option<Response>, HttpError> {
        loop {
            let state = self.state.expect("head parsed");
            match state {
                Body::Length(0) => return Ok(Some(self.complete())),
                Body::Length(n) => {
                    let k = n.min(bytes.len());
                    if k > 0 {
                        sink(&bytes[..k]);
                    }
                    bytes = &bytes[k..];
                    self.state = Some(Body::Length(n - k));
                    if n - k > 0 {
                        return Ok(None);
                    }
                }
                Body::UntilQuiet => {
                    if !bytes.is_empty() {
                        sink(bytes);
                    }
                    return Ok(None);
                }
                Body::ChunkData(n) => {
                    let k = n.min(bytes.len());
                    if k > 0 {
                        sink(&bytes[..k]);
                    }
                    bytes = &bytes[k..];
                    if n - k > 0 {
                        self.state = Some(Body::ChunkData(n - k));
                        return Ok(None);
                    }
                    self.state = Some(Body::ChunkEnd);
                }
                Body::ChunkSize | Body::ChunkEnd | Body::Trailer => {
                    let Some(eol) = find(bytes, b"\r\n") else {
                        if bytes.len() > MAX_CHUNK_LINE {
                            return Err(HttpError::Chunk(String::from_utf8_lossy(&bytes[..64]).into_owned()));
                        }
                        self.buf = bytes.to_vec();
                        return Ok(None);
                    };
                    let line = &bytes[..eol];
                    bytes = &bytes[eol + 2..];
                    match state {
                        Body::ChunkEnd if line.is_empty() => self.state = Some(Body::ChunkSize),
                        Body::ChunkEnd => return Err(HttpError::Chunk(String::from_utf8_lossy(line).into_owned())),
                        Body::Trailer if line.is_empty() => return Ok(Some(self.complete())),
                        Body::Trailer => {}
                        _ => {
                            let text = String::from_utf8_lossy(line);
                            let size_str = text.split(';').next().unwrap_or_default().trim();
                            let size = usize::from_str_radix(size_str, 16).map_err(|_| HttpError::Chunk(text.clone().into_owned()))?;
                            self.state = Some(if size == 0 { Body::Trailer } else { Body::ChunkData(size) });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn leftovers_before_the_status_line_are_skipped() {
        let mut p = super::ResponseParser::new();
        assert!(p.feed(b"\xff\xd8jpeg tail of an abandoned page HT").unwrap().is_none());
        assert!(p.feed(b"TP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n").unwrap().is_none());
        let r = p.feed(b"ok").unwrap().unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, &b"ok"[..]));
        assert_eq!(p.skipped(), 33);
    }

    use super::*;

    #[test]
    fn request_has_length_only_with_body_or_write_methods() {
        let g = String::from_utf8(request(Method::Get, "/Scan/Status", None, b"")).unwrap();
        assert!(g.starts_with("GET /Scan/Status HTTP/1.1\r\n") && !g.contains("Content-Length") && g.ends_with("\r\n\r\n"));
        let p = String::from_utf8(request(Method::Post, "/Scan/Jobs", Some("text/xml"), b"<x/>")).unwrap();
        assert!(p.contains("Content-Length: 4\r\n") && p.contains("Content-Type: text/xml") && p.ends_with("\r\n\r\n<x/>"));
    }

    #[test]
    fn content_length_split_anywhere() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: 5\r\n\r\nhello";
        for cut in 0..raw.len() {
            let mut p = ResponseParser::new();
            let first = p.feed(&raw[..cut]).unwrap();
            assert!(first.is_none(), "cut {cut}");
            let r = p.feed(&raw[cut..]).unwrap().unwrap();
            assert_eq!((r.status, r.body.as_slice(), r.header("CONTENT-TYPE")), (200, &b"hello"[..], Some("text/xml")));
        }
    }

    #[test]
    fn chunked_with_extension() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=y\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let mut p = ResponseParser::new();
        assert!(p.feed(&raw[..raw.len() - 2]).unwrap().is_none());
        assert_eq!(p.feed(b"\r\n").unwrap().unwrap().body, b"Wikipedia");
    }

    #[test]
    fn chunked_split_anywhere_streams_the_same_body() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=y\r\nWiki\r\n5\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\nX-T: 1\r\n\r\n";
        for cut in 0..raw.len() {
            for cut2 in cut..raw.len() {
                let mut p = ResponseParser::new();
                let mut got = Vec::new();
                let mut sink = |b: &[u8]| got.extend_from_slice(b);
                assert!(p.feed_to(&raw[..cut], &mut sink).unwrap().is_none(), "{cut}");
                assert!(p.feed_to(&raw[cut..cut2], &mut sink).unwrap().is_none(), "{cut} {cut2}");
                let r = p.feed_to(&raw[cut2..], &mut sink).unwrap().unwrap();
                assert!(r.body.is_empty() && r.status == 200);
                assert_eq!(got, b"Wikipedia in\r\n\r\nchunks.", "{cut} {cut2}");
            }
        }
    }

    #[test]
    fn head_is_known_before_the_body() {
        let mut p = ResponseParser::new();
        let mut n = 0;
        assert!(p.feed_to(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc", &mut |b| n += b.len()).unwrap().is_none());
        assert_eq!((p.head().unwrap().status, n), (200, 3));
        assert!(p.feed_to(b"defghij", &mut |b| n += b.len()).unwrap().is_some());
        assert_eq!(n, 10);
    }

    #[test]
    fn an_error_body_is_collected_not_streamed() {
        let raw = b"HTTP/1.1 500 Oops\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nbad\r\n4\r\n day\r\n0\r\n\r\n";
        for cut in 0..raw.len() {
            let mut p = ResponseParser::new();
            assert!(p.feed(&raw[..cut]).unwrap().is_none());
            assert_eq!(p.feed(&raw[cut..]).unwrap().unwrap().body, b"bad day", "{cut}");
        }
        let mut p = ResponseParser::new();
        let mut streamed = 0;
        let r = p.feed_to(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnope", &mut |b| streamed += b.len()).unwrap().unwrap();
        assert_eq!((r.status, r.body.as_slice(), streamed), (404, &b"nope"[..], 0));
    }

    #[test]
    fn a_large_body_passes_in_linear_time() {
        let mut p = ResponseParser::new();
        let mut n = 0usize;
        p.feed_to(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", &mut |_| ()).unwrap();
        let chunk = [b"4000\r\n".as_slice(), &[7u8; 0x4000], b"\r\n"].concat();
        for _ in 0..8000 {
            assert!(p.feed_to(&chunk, &mut |b| n += b.len()).unwrap().is_none());
        }
        assert!(p.feed_to(b"0\r\n\r\n", &mut |b| n += b.len()).unwrap().is_some());
        assert_eq!(n, 8000 * 0x4000);
    }

    #[test]
    fn unframed_completes_on_quiet() {
        let mut p = ResponseParser::new();
        assert!(p.feed(b"HTTP/1.1 201 Created\r\nLocation: /Scan/Jobs/1\r\n\r\n").unwrap().is_none());
        let r = p.finish().unwrap().unwrap();
        assert_eq!((r.status, r.header("location")), (201, Some("/Scan/Jobs/1")));
        let mut p = ResponseParser::new();
        assert!(p.feed(b"HTTP/1.1 200 OK\r\n\r\nsome").unwrap().is_none());
        assert!(p.feed(b" body").unwrap().is_none());
        assert_eq!(p.finish().unwrap().unwrap().body, b"some body");
    }

    #[test]
    fn garbage_is_an_error() {
        // Not a status line at all: skipped, never taken for a reply.
        let mut p = ResponseParser::new();
        assert!(p.feed(b"SSH-2.0\r\n\r\n").unwrap().is_none());
        assert_eq!(p.skipped(), 11);
        assert!(ResponseParser::new().feed(b"HTTP/1.0 x\r\n\r\n").is_err());
        assert!(ResponseParser::new().feed(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n").is_err());
    }
}

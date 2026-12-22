//! The printer as one device with three operations: its IEEE 1284 ID, an LEDM request, and a
//! print stream. [`UsbPrinter`] talks to an HP USB printer over usbfs (nusb); [`FakePrinter`]
//! answers from recorded replies and captures print data, for tests and development.
//!
//! USB layout: interface class 07/01/02 takes print data on a bulk OUT pipe;
//! interface ff/cc/00 carries LEDM (HTTP) on a bulk OUT/IN pair. Both are found by class in the
//! descriptors. Every operation opens the device, claims only the interface it needs and releases
//! it when done, so another program (CUPS, say) can still use the printer.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use inkwell_ledm::http::{self, Method, Response, ResponseParser};
use nusb::MaybeFuture;
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, ControlIn, ControlType, Direction, In, Out, Recipient};

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("no {0} found on USB")]
    NotFound(String),
    #[error("no USB interface of class {0}")]
    NoInterface(&'static str),
    #[error("USB: {0}")]
    Usb(String),
    #[error("LEDM HTTP: {0}")]
    Http(#[from] http::HttpError),
    #[error("LEDM: no complete reply to {path} within {secs} s")]
    NoReply { path: String, secs: u64 },
    #[error("I/O: {0}")]
    Io(#[from] io::Error),
    #[error("fake: no recorded reply for {0}")]
    NotRecorded(String),
    #[error("scan: {0}")]
    Scan(String),
    #[error("scan canceled")]
    ScanCanceled,
    #[error("print data stopped")]
    PrintStopped,
    #[error("the printer took no data for {0} s")]
    PrintStalled(u64),
}

pub type Result<T> = std::result::Result<T, DeviceError>;

/// Where a streamed reply body goes.
type BodySink<'a> = &'a mut dyn FnMut(&[u8]);

pub trait Printer: Send + Sync {
    /// The IEEE 1284 device ID (`MFG:HP;MDL:…;`).
    fn device_id(&self) -> Result<String>;
    /// One LEDM request/reply on the ff/cc/00 interface.
    fn ledm(&self, method: Method, path: &str, content_type: Option<&str>, body: &[u8]) -> Result<Response>;
    /// Streams print data (PCL) to the printer; returns the bytes written. `give_up` is asked
    /// whenever the printer has taken nothing for a second (it stalls the pipe while it prints a
    /// page, and indefinitely when it is out of paper); when it says yes, the data still in
    /// flight is dropped and the result is [`DeviceError::PrintStopped`].
    fn print(&self, data: &mut dyn Read, give_up: &dyn Fn() -> bool) -> Result<u64>;

    fn ledm_get(&self, path: &str) -> Result<Response> {
        self.ledm(Method::Get, path, None, b"")
    }

    /// A GET whose reply may stream for a long time (a scan page arrives as the head travels).
    /// When `cancel` turns true mid-reply, `abort` (method, path, body) is sent at once and the
    /// rest of the reply is discarded; the result is then [`DeviceError::ScanCanceled`].
    fn ledm_get_abortable(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8])) -> Result<Response> {
        let _ = abort;
        if cancel() {
            return Err(DeviceError::ScanCanceled);
        }
        self.ledm_get(path)
    }

    /// [`Self::ledm_get_abortable`], with a 2xx body handed to `sink` as it arrives instead of
    /// collected (a raw scan page is a hundred megabytes); the returned response's body is then
    /// empty. Any other status keeps its body in the response.
    fn ledm_get_stream(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8]), sink: &mut dyn FnMut(&[u8])) -> Result<Response> {
        let mut r = self.ledm_get_abortable(path, cancel, abort)?;
        if (200..300).contains(&r.status) {
            sink(&std::mem::take(&mut r.body));
        }
        Ok(r)
    }
}

/// Which printer to open. Nothing chosen: the first HP device that offers both printing and LEDM.
#[derive(Clone, Debug, Default)]
pub struct UsbSelector {
    /// Vendor and product id.
    pub id: Option<(u16, u16)>,
    /// One of several identical printers.
    pub serial: Option<String>,
}

const HP: u16 = 0x03f0;

impl UsbSelector {
    /// `03f0:8711`, as `lsusb` prints it.
    pub fn parse_id(s: &str) -> Option<(u16, u16)> {
        let (v, p) = s.split_once(':')?;
        let hex = |x: &str| if x.len() == 4 { u16::from_str_radix(x, 16).ok() } else { None };
        Some((hex(v)?, hex(p)?))
    }

    fn matches(&self, id: (u16, u16), serial: Option<&str>, interfaces: &[(u8, u8, u8)]) -> bool {
        let model = match self.id {
            Some(want) => id == want,
            None => id.0 == HP && [CLASS_PRINTER, CLASS_LEDM].iter().all(|c| interfaces.contains(c)),
        };
        model && self.serial.as_deref().is_none_or(|s| serial == Some(s))
    }
}

impl std::fmt::Display for UsbSelector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.id {
            Some((v, p)) => write!(f, "printer {v:04x}:{p:04x}")?,
            None => f.write_str("HP printer with a status channel (LEDM)")?,
        }
        match &self.serial {
            Some(s) => write!(f, " with serial number {s}"),
            None => Ok(()),
        }
    }
}

pub struct UsbPrinter {
    sel: UsbSelector,
    /// One operation at a time: the device is a single resource.
    lock: Mutex<()>,
    pub ledm_timeout: Duration,
    /// Per bulk transfer while printing; the printer stalls the pipe while it prints a page.
    pub print_transfer_timeout: Duration,
}

struct Endpoints {
    interface: u8,
    out: u8,
    inp: Option<u8>,
}

fn usb<E: std::fmt::Display>(e: E) -> DeviceError {
    DeviceError::Usb(e.to_string())
}

impl UsbPrinter {
    pub fn new(sel: UsbSelector) -> Self {
        Self { sel, lock: Mutex::new(()), ledm_timeout: Duration::from_secs(15), print_transfer_timeout: Duration::from_secs(300) }
    }

    /// One LEDM exchange, on a fresh "connection": the interface is claimed and reset to alt
    /// setting 0 (SET_INTERFACE), which is how HPLIP opens each LEDM channel and what makes the
    /// device drop whatever it still had queued for an earlier one. Returns `None` if `cancel`
    /// turned true before the reply was complete; the reply is then abandoned.
    fn exchange(
        &self,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
        cancel: &dyn Fn() -> bool,
        mut sink: Option<BodySink>,
    ) -> Result<Option<Response>> {
        let _g = self.lock.lock().unwrap();
        let dev = self.open()?;
        let ep = Self::find(&dev, CLASS_LEDM, "ff/cc/00 (LEDM)")?;
        let inp = ep.inp.ok_or(DeviceError::NoInterface("ff/cc/00 bulk IN"))?;
        let intf = claim(&dev, ep.interface)?;
        intf.set_alt_setting(0).wait().map_err(usb)?;
        let mut r = intf.endpoint::<Bulk, In>(inp).map_err(usb)?.reader(16 * 1024);
        let mut buf = vec![0u8; 16 * 1024];
        // The device answers in order and keeps a reply nobody read (an abandoned exchange, or
        // one another process gave up on) until somebody does: drop what is already waiting.
        r.set_read_timeout(Duration::from_millis(100));
        let drain_until = Instant::now() + Duration::from_secs(1);
        let mut stale = 0;
        while Instant::now() < drain_until {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => stale += n,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => break,
                Err(e) => return Err(e.into()),
            }
        }
        if stale > 0 {
            tracing::info!(path, stale, "LEDM: dropped stale bytes before the request");
        }
        let mut w = intf.endpoint::<Bulk, Out>(ep.out).map_err(usb)?.writer(16 * 1024);
        w.set_write_timeout(Duration::from_secs(5));
        w.write_all(&http::request(method, path, content_type, body))?;
        w.flush_end().map_err(usb)?;
        r.set_read_timeout(Duration::from_secs(1));
        let mut parser = ResponseParser::new();
        // The timeout is for a quiet pipe: a scan page streams for as long as the head travels.
        let mut deadline = Instant::now() + self.ledm_timeout;
        while Instant::now() < deadline {
            if cancel() {
                return Ok(None);
            }
            match r.read(&mut buf) {
                Ok(0) => continue,
                Ok(n) => {
                    deadline = Instant::now() + self.ledm_timeout;
                    let done = match sink.as_deref_mut() {
                        Some(sink) => parser.feed_to(&buf[..n], sink)?,
                        None => parser.feed(&buf[..n])?,
                    };
                    if let Some(resp) = done {
                        return Ok(Some(resp));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    // Quiet pipe: an unframed reply is complete now.
                    if parser.buffered() > 0
                        && let Some(resp) = parser.finish()?
                    {
                        return Ok(Some(resp));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(DeviceError::NoReply { path: path.into(), secs: self.ledm_timeout.as_secs() })
    }

    fn open(&self) -> Result<nusb::Device> {
        let info = nusb::list_devices()
            .wait()
            .map_err(usb)?
            .find(|d| {
                let classes: Vec<_> = d.interfaces().map(|i| (i.class(), i.subclass(), i.protocol())).collect();
                self.sel.matches((d.vendor_id(), d.product_id()), d.serial_number(), &classes)
            })
            .ok_or(DeviceError::NotFound(self.sel.to_string()))?;
        info.open().wait().map_err(usb)
    }

    /// First interface (alt 0) with this class triple, and its bulk endpoints.
    fn find(dev: &nusb::Device, class: (u8, u8, u8), what: &'static str) -> Result<Endpoints> {
        let cfg = dev.active_configuration().map_err(usb)?;
        for intf in cfg.interfaces() {
            let Some(alt) = intf.alt_settings().find(|a| a.alternate_setting() == 0) else { continue };
            if (alt.class(), alt.subclass(), alt.protocol()) != class {
                continue;
            }
            let bulk = |dir: Direction| alt.endpoints().find(|e| e.transfer_type() == TransferType::Bulk && e.direction() == dir).map(|e| e.address());
            let out = bulk(Direction::Out).ok_or(DeviceError::NoInterface(what))?;
            return Ok(Endpoints { interface: intf.interface_number(), out, inp: bulk(Direction::In) });
        }
        Err(DeviceError::NoInterface(what))
    }
}

impl UsbPrinter {
    fn get_abortable(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8]), sink: Option<BodySink>) -> Result<Response> {
        if let Some(resp) = self.exchange(Method::Get, path, None, b"", cancel, sink)? {
            return Ok(resp);
        }
        // As HPLIP does: drop the stream, then send the abort on a new connection. The printer
        // 2050 still reports BusyWithScanJob (and refuses new scan jobs) until the page has been
        // read out to its end, canceled or not, so it is fetched once more and thrown away.
        let started = Instant::now();
        let (m, p, b) = abort;
        let aborted = self.exchange(m, p, Some("text/xml"), b, &|| false, None).map(|r| r.map(|r| r.status));
        let mut drained = 0usize;
        let drain = self.exchange(Method::Get, path, None, b"", &|| false, Some(&mut |b: &[u8]| drained += b.len())).map(|r| r.map(|r| r.status));
        tracing::info!(path, abort = p, ?aborted, ?drain, drained, secs = started.elapsed().as_secs_f32(), "LEDM reply abandoned");
        Err(DeviceError::ScanCanceled)
    }
}

/// Claims an interface, waiting a few seconds if another program has it: during the parallel
/// run CUPS and saned use the same printer, and a debugging `inkwell` beside `serve` does too.
fn claim(dev: &nusb::Device, interface: u8) -> Result<nusb::Interface> {
    const WAIT: Duration = Duration::from_secs(10);
    let started = Instant::now();
    loop {
        match dev.claim_interface(interface).wait() {
            Ok(i) => return Ok(i),
            Err(e) if e.kind() == nusb::ErrorKind::Busy && started.elapsed() < WAIT => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(usb(e)),
        }
    }
}

const CLASS_PRINTER: (u8, u8, u8) = (0x07, 0x01, 0x02);
const CLASS_LEDM: (u8, u8, u8) = (0xff, 0xcc, 0x00);

impl Printer for UsbPrinter {
    fn device_id(&self) -> Result<String> {
        let _g = self.lock.lock().unwrap();
        let dev = self.open()?;
        let ep = Self::find(&dev, CLASS_PRINTER, "07/01/02 (printer)")?;
        let _intf = claim(&dev, ep.interface)?;
        // Printer class GET_DEVICE_ID: wIndex = interface << 8 | alternate setting.
        let data = dev
            .control_in(
                ControlIn {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: 0,
                    value: 0,
                    index: (ep.interface as u16) << 8,
                    length: 1024,
                },
                Duration::from_secs(2),
            )
            .wait()
            .map_err(usb)?;
        let len = data.get(..2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize).unwrap_or(0);
        Ok(String::from_utf8_lossy(&data[2.min(data.len())..len.clamp(2, data.len())]).into_owned())
    }

    fn ledm(&self, method: Method, path: &str, content_type: Option<&str>, body: &[u8]) -> Result<Response> {
        Ok(self.exchange(method, path, content_type, body, &|| false, None)?.expect("never canceled"))
    }

    fn ledm_get_abortable(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8])) -> Result<Response> {
        self.get_abortable(path, cancel, abort, None)
    }

    fn ledm_get_stream(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8]), sink: &mut dyn FnMut(&[u8])) -> Result<Response> {
        self.get_abortable(path, cancel, abort, Some(sink))
    }

    fn print(&self, data: &mut dyn Read, give_up: &dyn Fn() -> bool) -> Result<u64> {
        let _g = self.lock.lock().unwrap();
        let dev = self.open()?;
        let ep = Self::find(&dev, CLASS_PRINTER, "07/01/02 (printer)")?;
        let intf = claim(&dev, ep.interface)?;
        let mut w = intf.endpoint::<Bulk, Out>(ep.out).map_err(usb)?.writer(64 * 1024);
        // Short timeouts, so a stalled printer is noticed every second; nusb keeps the data
        // already submitted in flight across a timeout, and drops it with the endpoint.
        w.set_write_timeout(Duration::from_secs(1));
        let mut stalled_since: Option<Instant> = None;
        let stalled = |since: &mut Option<Instant>| -> Result<()> {
            if give_up() {
                return Err(DeviceError::PrintStopped);
            }
            let t = since.get_or_insert_with(Instant::now);
            if t.elapsed() > self.print_transfer_timeout {
                return Err(DeviceError::PrintStalled(self.print_transfer_timeout.as_secs()));
            }
            Ok(())
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut n = 0u64;
        loop {
            let k = match data.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            let mut off = 0;
            while off < k {
                match w.write(&buf[off..k]) {
                    Ok(m) => {
                        off += m;
                        n += m as u64;
                        stalled_since = None;
                    }
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => stalled(&mut stalled_since)?,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let mut res = w.flush_end();
        loop {
            match res {
                Ok(()) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    stalled(&mut stalled_since)?;
                    // Waits for what is in flight; submits nothing new.
                    res = w.flush();
                }
                Err(e) => return Err(usb(e)),
            }
        }
    }
}

/// Answers LEDM GETs from recorded replies (`<dir>/<name>.http`, as `tools/probe/ledm_probe.py`
/// writes them) and keeps print data in memory.
#[derive(Clone, Default)]
pub struct FakePrinter {
    pub device_id: String,
    pub replies: HashMap<String, Vec<u8>>,
    pub printed: Arc<Mutex<Vec<Vec<u8>>>>,
    /// What a scan returns (`<dir>/scan.jpg`), and the settings each scan was asked for.
    pub scan_image: Option<Vec<u8>>,
    pub scans: Arc<Mutex<Vec<String>>>,
}

impl FakePrinter {
    /// Loads the probe fixtures; file names map to LEDM paths.
    pub fn from_fixtures(dir: &Path) -> io::Result<Self> {
        let names = [
            ("product-status", inkwell_ledm::PATH_PRODUCT_STATUS),
            ("consumables", inkwell_ledm::PATH_CONSUMABLES),
            ("product-config", inkwell_ledm::PATH_PRODUCT_CONFIG),
            ("scan-caps", inkwell_ledm::PATH_SCAN_CAPS),
            ("scan-status", inkwell_ledm::PATH_SCAN_STATUS),
            ("discovery", "/DevMgmt/DiscoveryTree.xml"),
        ];
        let mut replies = HashMap::new();
        for (file, path) in names {
            let p = dir.join(format!("{file}.http"));
            if p.exists() {
                replies.insert(path.to_string(), std::fs::read(p)?);
            }
        }
        // Bodies saved on their own (no HTTP head): served as a plain 200.
        for (file, path) in [("product-usage", "/DevMgmt/ProductUsageDyn.xml"), ("product-logs", "/DevMgmt/ProductLogsDyn.xml")] {
            if let Ok(body) = std::fs::read(dir.join(format!("{file}.xml"))) {
                let mut raw = format!("HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
                raw.extend(body);
                replies.insert(path.to_string(), raw);
            }
        }
        let device_id = std::fs::read_to_string(dir.join("device-id.txt")).unwrap_or_default().trim().to_string();
        let scan_image = std::fs::read(dir.join("scan.jpg")).ok();
        Ok(Self { device_id, replies, printed: Default::default(), scan_image, scans: Default::default() })
    }
}

impl Printer for FakePrinter {
    fn device_id(&self) -> Result<String> {
        Ok(self.device_id.clone())
    }

    fn ledm(&self, method: Method, path: &str, _ct: Option<&str>, body: &[u8]) -> Result<Response> {
        // A scanner that is ready at once: one job, one page.
        if let Some(img) = &self.scan_image {
            let reply = |status: u16, headers: Vec<(String, String)>, body: Vec<u8>| Response { status, reason: String::new(), headers, body };
            let n = self.scans.lock().unwrap().len();
            match (method, path) {
                (Method::Post, inkwell_ledm::scan::PATH_SCAN_JOBS) => {
                    self.scans.lock().unwrap().push(String::from_utf8_lossy(body).into_owned());
                    return Ok(reply(201, vec![("location".into(), format!("http://localhost/Jobs/JobList/{}", n + 1))], vec![]));
                }
                (Method::Get, p) if p == format!("/Jobs/JobList/{n}") => {
                    let xml = format!(
                        "<j:Job xmlns:j=\"j\"><j:JobState>Processing</j:JobState><ScanJob><PreScanPage><PageState>ReadyToUpload</PageState><BinaryURL>/Scan/Jobs/{n}/Pages/1</BinaryURL></PreScanPage></ScanJob></j:Job>"
                    );
                    return Ok(reply(200, vec![], xml.into_bytes()));
                }
                (Method::Get, p) if p == format!("/Scan/Jobs/{n}/Pages/1") => return Ok(reply(200, vec![], img.clone())),
                (Method::Put, p) if p.starts_with("/Jobs/JobList/") => return Ok(reply(200, vec![], vec![])),
                _ => {}
            }
        }
        let key = path.to_string();
        let raw = match method {
            Method::Get => self.replies.get(&key),
            _ => None,
        }
        .ok_or(DeviceError::NotRecorded(format!("{method:?} {path}")))?;
        let mut p = ResponseParser::new();
        Ok(match p.feed(raw)? {
            Some(r) => r,
            None => p.finish()?.ok_or(DeviceError::NotRecorded(format!("{path}: incomplete recording")))?,
        })
    }

    fn print(&self, data: &mut dyn Read, _give_up: &dyn Fn() -> bool) -> Result<u64> {
        let mut v = Vec::new();
        let n = data.read_to_end(&mut v)? as u64;
        self.printed.lock().unwrap().push(v);
        Ok(n)
    }
}

/// A scanner that answers like an HP printer's LEDM scan side and sends one raw page of a known
/// pattern ([`FakeScanner::pixel`]), with optional padding per line and a short page; for tests.
pub struct FakeScanner {
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    /// Extra pixels per line the "device" sends (the BytesPerLine it reports includes them).
    pub pad: u32,
    /// Lines actually sent (fewer than `height` makes a short page).
    pub send_lines: u32,
    /// Bytes per body piece handed to a stream (how the USB reads would split it).
    pub piece: usize,
    /// Wait this long between pieces (a head that travels).
    pub delay: Duration,
    pub posted: Mutex<Vec<String>>,
}

impl FakeScanner {
    pub fn new(width: u32, height: u32, channels: u32) -> Self {
        Self { width, height, channels, pad: 0, send_lines: height, piece: 4096, delay: Duration::ZERO, posted: Default::default() }
    }

    pub fn pixel(&self, x: u32, y: u32, c: u32) -> u8 {
        ((x * 7 + y * 3 + c * 50) % 200) as u8
    }

    fn page(&self) -> Vec<u8> {
        let mut b = Vec::new();
        for y in 0..self.send_lines {
            for x in 0..self.width + self.pad {
                for c in 0..self.channels {
                    b.push(self.pixel(x, y, c));
                }
            }
        }
        b
    }
}

impl Printer for FakeScanner {
    fn device_id(&self) -> Result<String> {
        Ok("MFG:HP;MDL:FakeScanner;".into())
    }

    fn ledm(&self, method: Method, path: &str, _ct: Option<&str>, body: &[u8]) -> Result<Response> {
        let r = |status: u16, headers: &[(&str, &str)], body: Vec<u8>| Response {
            status,
            reason: String::new(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body,
        };
        Ok(match (method, path) {
            (Method::Get, inkwell_ledm::PATH_SCAN_STATUS) => r(200, &[], b"<ScanStatus><ScannerState>Idle</ScannerState></ScanStatus>".to_vec()),
            (Method::Post, inkwell_ledm::scan::PATH_SCAN_JOBS) => {
                self.posted.lock().unwrap().push(String::from_utf8_lossy(body).into_owned());
                r(201, &[("location", "/Jobs/JobList/7")], vec![])
            }
            (Method::Put, "/Jobs/JobList/7") => r(200, &[], vec![]),
            (Method::Get, "/Jobs/JobList/7") => r(
                200,
                &[],
                format!(
                    "<j:Job xmlns:j=\"j\"><j:JobState>Processing</j:JobState><ScanJob><PreScanPage><PageState>ReadyToUpload</PageState><BufferInfo><ImageWidth>{}</ImageWidth><ImageHeight>{}</ImageHeight><BytesPerLine>{}</BytesPerLine></BufferInfo><BinaryURL>/Scan/Jobs/7/Pages/1</BinaryURL></PreScanPage></ScanJob></j:Job>",
                    self.width,
                    self.height,
                    (self.width + self.pad) * self.channels
                )
                .into_bytes(),
            ),
            (Method::Get, "/Scan/Jobs/7/Pages/1") => r(200, &[], self.page()),
            (m, p) => return Err(DeviceError::NotRecorded(format!("{m:?} {p}"))),
        })
    }

    fn ledm_get_stream(&self, path: &str, cancel: &dyn Fn() -> bool, abort: (Method, &str, &[u8]), sink: &mut dyn FnMut(&[u8])) -> Result<Response> {
        let mut resp = self.ledm(Method::Get, path, None, b"")?;
        for piece in std::mem::take(&mut resp.body).chunks(self.piece.max(1)) {
            if cancel() {
                let _ = self.ledm(abort.0, abort.1, None, abort.2);
                return Err(DeviceError::ScanCanceled);
            }
            sink(piece);
            std::thread::sleep(self.delay);
        }
        Ok(resp)
    }

    fn print(&self, data: &mut dyn Read, _give_up: &dyn Fn() -> bool) -> Result<u64> {
        Ok(io::copy(data, &mut io::sink())?)
    }
}

/// One platen scan: posts the job, waits until the page is ready (polling every half second, up
/// to `ready_within`), and returns the page as the device sends it (JPEG or raw). `cancel` is
/// checked between polls; a canceled scan is canceled on the device too.
pub fn scan(p: &dyn Printer, settings: &inkwell_ledm::scan::ScanSettings, ready_within: Duration, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let mut page = Vec::new();
    scan_stream(p, settings, ready_within, cancel, &mut |_| (), &mut |b| page.extend_from_slice(b))?;
    Ok(page)
}

/// [`scan`], with the page handed to `sink` as it arrives: the device starts sending as soon as
/// the head moves, so a reader sees the page grow line by line. `ready` is told the job state
/// the moment the page is ready to upload (it carries the image size the device will send).
/// Returns the page's size in bytes.
pub fn scan_stream(
    p: &dyn Printer,
    settings: &inkwell_ledm::scan::ScanSettings,
    ready_within: Duration,
    cancel: &dyn Fn() -> bool,
    ready: &mut dyn FnMut(&inkwell_ledm::scan::ScanJobState),
    sink: &mut dyn FnMut(&[u8]),
) -> Result<u64> {
    use inkwell_ledm::scan::{self as s, ScanJobState};
    let deadline = Instant::now() + ready_within;
    // The scanner takes no job until the last one is over: a page that was canceled keeps it
    // busy for about ten seconds more (as the head returns), and a job posted meanwhile gets a 500.
    let job = loop {
        wait_scanner_idle(p, deadline, cancel)?;
        let resp = p.ledm(Method::Post, s::PATH_SCAN_JOBS, Some("text/xml"), settings.to_xml().as_bytes())?;
        match resp.status {
            200 | 201 => break s::location_path(resp.header("location").ok_or_else(|| DeviceError::Scan("no Location for the scan job".into()))?).to_string(),
            500 if Instant::now() < deadline && scanner_state(p).is_ok_and(|st| st != inkwell_ledm::ScannerState::Idle) => continue,
            other => return Err(DeviceError::Scan(format!("device refused the scan job: HTTP {other}"))),
        }
    };
    let abandon = || {
        let r = p.ledm(Method::Put, &job, Some("text/xml"), s::CANCEL_JOB.as_bytes());
        tracing::info!(job, canceled = ?r.map(|r| r.status), "scan job abandoned");
    };
    let url = loop {
        if cancel() {
            abandon();
            return Err(DeviceError::ScanCanceled);
        }
        let st = match p.ledm_get(&job).map(|r| ScanJobState::parse(&r.text())) {
            Ok(Ok(st)) => st,
            Ok(Err(e)) => {
                abandon();
                return Err(DeviceError::Scan(e.to_string()));
            }
            Err(e) => {
                abandon();
                return Err(e);
            }
        };
        if st.canceled() {
            return Err(DeviceError::Scan(format!("the device canceled the scan ({})", st.page_state.unwrap_or(st.job_state))));
        }
        if st.ready() {
            ready(&st);
            break st.binary_url.unwrap();
        }
        if Instant::now() > deadline {
            abandon();
            return Err(DeviceError::Scan(format!("page not ready within {} s", ready_within.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let mut n = 0u64;
    let page = p.ledm_get_stream(&url, cancel, (Method::Put, &job, s::CANCEL_JOB.as_bytes()), &mut |b| {
        n += b.len() as u64;
        sink(b)
    });
    let page = match page {
        Ok(page) => page,
        Err(DeviceError::ScanCanceled) => return Err(DeviceError::ScanCanceled),
        Err(e) => {
            abandon();
            return Err(e);
        }
    };
    if page.status != 200 || n == 0 {
        abandon();
        return Err(DeviceError::Scan(format!("page download failed: HTTP {}, {n} bytes", page.status)));
    }
    Ok(n)
}

/// The scanner's state (`/Scan/Status`).
pub fn scanner_state(p: &dyn Printer) -> Result<inkwell_ledm::ScannerState> {
    let r = p.ledm_get(inkwell_ledm::PATH_SCAN_STATUS)?;
    inkwell_ledm::parse_scan_status(&r.text()).map_err(|e| DeviceError::Scan(e.to_string()))
}

/// Waits (polling every second) until the scanner is idle; an error past `deadline`.
fn wait_scanner_idle(p: &dyn Printer, deadline: Instant, cancel: &dyn Fn() -> bool) -> Result<()> {
    loop {
        let st = scanner_state(p)?;
        if st == inkwell_ledm::ScannerState::Idle {
            return Ok(());
        }
        if cancel() {
            return Err(DeviceError::ScanCanceled);
        }
        if Instant::now() > deadline {
            return Err(DeviceError::Scan(format!("the scanner stayed busy ({st:?})")));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// What inkwell shows and acts on, read in two LEDM requests.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceStatus {
    pub status: inkwell_ledm::ProductStatus,
    pub consumables: Vec<inkwell_ledm::Consumable>,
}

#[derive(Debug, thiserror::Error)]
pub enum StatusError {
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error("{path}: HTTP {status}")]
    Status { path: &'static str, status: u16 },
    #[error("{path}: {source}")]
    Doc { path: &'static str, source: inkwell_ledm::DocError },
}

pub fn read_status(p: &dyn Printer) -> std::result::Result<DeviceStatus, StatusError> {
    let get = |path: &'static str| -> std::result::Result<String, StatusError> {
        let r = p.ledm_get(path)?;
        if r.status != 200 {
            return Err(StatusError::Status { path, status: r.status });
        }
        Ok(r.text())
    };
    let status = inkwell_ledm::ProductStatus::parse(&get(inkwell_ledm::PATH_PRODUCT_STATUS)?)
        .map_err(|source| StatusError::Doc { path: inkwell_ledm::PATH_PRODUCT_STATUS, source })?;
    let consumables = inkwell_ledm::parse_consumables(&get(inkwell_ledm::PATH_CONSUMABLES)?)
        .map_err(|source| StatusError::Doc { path: inkwell_ledm::PATH_CONSUMABLES, source })?;
    Ok(DeviceStatus { status, consumables })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> FakePrinter {
        FakePrinter::from_fixtures(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/deskjet2050")).unwrap()
    }

    #[test]
    fn status_from_fake() {
        let s = read_status(&fake()).unwrap();
        assert!(s.status.is_ready());
        assert_eq!(s.consumables.len(), 2);
    }

    #[test]
    fn fake_captures_print_data() {
        let f = fake();
        assert_eq!(f.print(&mut &b"\x1bE"[..], &|| false).unwrap(), 2);
        assert_eq!(f.printed.lock().unwrap()[0], b"\x1bE");
        assert!(f.device_id().unwrap().contains("MDL:Deskjet 2050"));
    }

    #[test]
    fn picks_the_printer() {
        let both = [CLASS_LEDM, CLASS_PRINTER];
        let any = UsbSelector::default();
        assert!(any.matches((0x03f0, 0x8711), None, &both));
        assert!(!any.matches((0x03f0, 0x8711), None, &[CLASS_PRINTER]), "no status channel");
        assert!(!any.matches((0x04a9, 0x1111), None, &both), "not HP");
        let one = UsbSelector { id: UsbSelector::parse_id("03f0:8711"), serial: Some("A".into()) };
        assert!(one.matches((0x03f0, 0x8711), Some("A"), &[]));
        assert!(!one.matches((0x03f0, 0x8711), Some("B"), &[]));
        assert_eq!(UsbSelector::parse_id("3f0"), None);
        assert_eq!(one.to_string(), "printer 03f0:8711 with serial number A");
    }

    #[test]
    fn unrecorded_path_is_an_error() {
        assert!(matches!(fake().ledm_get("/Nope"), Err(DeviceError::NotRecorded(_))));
    }
}

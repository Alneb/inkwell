//! A SANE network daemon (saned-compatible, protocol 3) over [`inkwell_scan::Scanner`]: any
//! SANE frontend with the `net` backend (Simple Scan, Skanpage, XSane, scanimage, NAPS2) scans
//! from inkwell and, unlike eSCL, receives the page line by line as the head travels, so it
//! shows real progress.
//!
//! One thread per control connection. START measures nothing itself: the scan starts on its own
//! thread, START is answered once the device knows the frame, and a data thread streams the
//! lines on the second connection while the control connection stays free for CANCEL.

pub mod options;
pub mod wire;

use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use inkwell_scan::{Frame, Scanner, Sink};
use options::{Offer, Value, Values};
use wire::{Reader, Writer};

pub const VERSION_CODE: i32 = 0x0100_0003;
pub const DEFAULT_PORT: u16 = 6566;
/// How long the client has to open the data connection (saned's default).
const DATA_CONNECT: Duration = Duration::from_secs(4);
/// The longest a cropped scan may take before START gives up (a 1200 dpi page takes minutes).
const CROP_WAIT: Duration = Duration::from_secs(20 * 60);

pub mod status {
    pub const GOOD: i32 = 0;
    pub const UNSUPPORTED: i32 = 1;
    pub const CANCELLED: i32 = 2;
    pub const DEVICE_BUSY: i32 = 3;
    pub const INVAL: i32 = 4;
    pub const EOF: i32 = 5;
    pub const IO_ERROR: i32 = 9;
    pub const ACCESS_DENIED: i32 = 11;
}

mod proc {
    pub const INIT: i32 = 0;
    pub const GET_DEVICES: i32 = 1;
    pub const OPEN: i32 = 2;
    pub const CLOSE: i32 = 3;
    pub const GET_OPTION_DESCRIPTORS: i32 = 4;
    pub const CONTROL_OPTION: i32 = 5;
    pub const GET_PARAMETERS: i32 = 6;
    pub const START: i32 = 7;
    pub const CANCEL: i32 = 8;
    pub const EXIT: i32 = 10;
}

/// How the scanner is listed (`GET_DEVICES`).
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub name: String,
    pub vendor: String,
    pub model: String,
    pub kind: String,
}

/// An address range clients may come from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Net {
    pub fn parse(s: &str) -> Option<Self> {
        let (a, p) = s.split_once('/').unwrap_or((s, ""));
        let addr: IpAddr = a.trim().parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = if p.is_empty() { max } else { p.trim().parse().ok().filter(|&p| p <= max)? };
        Some(Self { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let m = if self.prefix == 0 { 0 } else { u32::MAX << (32 - u32::from(self.prefix)) };
                u32::from(n) & m == u32::from(a) & m
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let m = if self.prefix == 0 { 0 } else { u128::MAX << (128 - u32::from(self.prefix)) };
                u128::from(n) & m == u128::from(a) & m
            }
            _ => false,
        }
    }

    /// Loopback and the private, link-local, CGNAT/VPN and unique-local ranges.
    pub fn local() -> Vec<Self> {
        ["127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16", "::1/128", "fc00::/7", "fe80::/10"]
            .iter()
            .filter_map(|s| Self::parse(s))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Clients may come only from these.
    pub allow: Vec<Net>,
    /// Data connections listen on a port from this range (inclusive), for firewalls; None = any.
    pub data_ports: Option<(u16, u16)>,
}

pub struct Server {
    pub scanner: Arc<Scanner>,
    pub device: DeviceInfo,
    pub cfg: Config,
    offer: Offer,
}

enum Event {
    Frame(Frame),
    Lines(Vec<u8>),
    Done(Result<(), inkwell_scan::Error>),
}

struct ChanSink(mpsc::Sender<Event>);

impl Sink for ChanSink {
    fn frame(&mut self, f: Frame) {
        let _ = self.0.send(Event::Frame(f));
    }
    fn lines(&mut self, d: &[u8]) {
        let _ = self.0.send(Event::Lines(d.to_vec()));
    }
}

struct Running {
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    frame: Frame,
}

struct Handle {
    values: Values,
    scan: Option<Running>,
}

impl Handle {
    fn scanning(&self) -> bool {
        self.scan.as_ref().is_some_and(|r| !r.done.load(Ordering::Relaxed))
    }
}

fn error_status(e: &inkwell_scan::Error) -> i32 {
    match e {
        inkwell_scan::Error::Busy => status::DEVICE_BUSY,
        inkwell_scan::Error::Canceled => status::CANCELLED,
        inkwell_scan::Error::Invalid(_) => status::INVAL,
        inkwell_scan::Error::Failed(_) => status::IO_ERROR,
    }
}

fn same_host(a: IpAddr, b: IpAddr) -> bool {
    let n = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    n(a) == n(b)
}

impl Server {
    pub fn new(scanner: Arc<Scanner>, device: DeviceInfo, cfg: Config) -> Self {
        let offer = Offer::from_caps(&scanner.caps);
        Self { scanner, device, cfg, offer }
    }

    /// Accepts connections until the listener fails; one thread each.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) {
        for conn in listener.incoming() {
            match conn {
                Ok(stream) => {
                    let me = self.clone();
                    let _ = std::thread::Builder::new().name("sane".into()).spawn(move || {
                        let peer = stream.peer_addr().ok();
                        match me.session(stream) {
                            Ok(()) => tracing::debug!(?peer, "SANE client left"),
                            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => tracing::debug!(?peer, "SANE client hung up"),
                            Err(e) => tracing::info!(?peer, "SANE session ended: {e}"),
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("SANE accept: {e}");
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }

    fn allowed(&self, ip: IpAddr) -> bool {
        self.cfg.allow.iter().any(|n| n.contains(ip))
    }

    /// One control connection.
    pub fn session(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let peer = stream.peer_addr()?;
        let local = stream.local_addr()?;
        let mut out = stream.try_clone()?;
        let mut r = Reader::new(BufReader::new(stream));
        let mut w = Writer::new();
        if r.word()? != proc::INIT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "first request is not INIT"));
        }
        let _client_version = r.word()?;
        let user = r.string()?;
        if !self.allowed(peer.ip()) {
            tracing::warn!(%peer, "SANE client refused (not in the allowed networks)");
            w.word(status::ACCESS_DENIED).word(0).send(&mut out)?;
            return Ok(());
        }
        tracing::info!(%peer, user = user.as_deref().unwrap_or("-"), "SANE client");
        w.word(status::GOOD).word(VERSION_CODE).send(&mut out)?;
        let mut handles: HashMap<i32, Handle> = HashMap::new();
        let mut next_handle = 0;
        let result = loop {
            let p = match r.word() {
                Ok(p) => p,
                Err(e) => break Err(e),
            };
            let step = match p {
                proc::GET_DEVICES => {
                    let d = &self.device;
                    w.word(status::GOOD).word(2).word(0);
                    w.string(Some(&d.name)).string(Some(&d.vendor)).string(Some(&d.model)).string(Some(&d.kind));
                    w.word(1).send(&mut out)
                }
                proc::OPEN => {
                    let name = r.string()?.unwrap_or_default();
                    if name.is_empty() || name == self.device.name {
                        let h = next_handle;
                        next_handle += 1;
                        handles.insert(h, Handle { values: Values::new(&self.offer), scan: None });
                        w.word(status::GOOD).word(h).string(None).send(&mut out)
                    } else {
                        w.word(status::INVAL).word(0).string(None).send(&mut out)
                    }
                }
                proc::CLOSE => {
                    let h = r.word()?;
                    if let Some(hd) = handles.remove(&h)
                        && let Some(run) = hd.scan
                    {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                    w.word(0).send(&mut out)
                }
                proc::GET_OPTION_DESCRIPTORS => {
                    let _h = r.word()?;
                    options::write_descriptors(&mut w, &self.offer);
                    w.send(&mut out)
                }
                proc::CONTROL_OPTION => self.control_option(&mut r, &mut w, &mut out, &mut handles),
                proc::GET_PARAMETERS => {
                    let h = r.word()?;
                    match handles.get(&h) {
                        Some(hd) => {
                            let f = match &hd.scan {
                                Some(run) => run.frame,
                                None => {
                                    let s = hd.values.settings(&self.offer);
                                    Frame::expected(&self.scanner.check(&s).unwrap_or(s))
                                }
                            };
                            let format = if f.channels == 3 { 1 } else { 0 };
                            w.word(status::GOOD).word(format).word(1).word(f.bytes_per_line() as i32).word(f.width as i32).word(f.height as i32).word(8);
                        }
                        None => {
                            w.word(status::INVAL).word(0).word(1).word(0).word(0).word(0).word(8);
                        }
                    }
                    w.send(&mut out)
                }
                proc::START => {
                    let h = r.word()?;
                    let st = match handles.get_mut(&h) {
                        Some(hd) => self.start(hd, peer, local),
                        None => Err(status::INVAL),
                    };
                    match st {
                        Ok(port) => w.word(status::GOOD).word(i32::from(port)).word(0x1234).string(None).send(&mut out),
                        Err(s) => w.word(s).word(0).word(0x1234).string(None).send(&mut out),
                    }
                }
                proc::CANCEL => {
                    let h = r.word()?;
                    if let Some(run) = handles.get(&h).and_then(|hd| hd.scan.as_ref()) {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                    w.word(0).send(&mut out)
                }
                proc::EXIT => break Ok(()),
                other => break Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown request {other}"))),
            };
            if let Err(e) = step {
                break Err(e);
            }
        };
        for hd in handles.values() {
            if let Some(run) = &hd.scan {
                run.cancel.store(true, Ordering::Relaxed);
            }
        }
        result
    }

    fn control_option(&self, r: &mut Reader<BufReader<TcpStream>>, w: &mut Writer, out: &mut TcpStream, handles: &mut HashMap<i32, Handle>) -> io::Result<()> {
        let h = r.word()?;
        let opt = r.word()?;
        let action = r.word()?;
        let (vtype, vsize, value) = if action == 2 {
            (0, 0, None)
        } else {
            let vtype = r.word()?;
            let vsize = r.word()?;
            let value = match vtype {
                options::TYPE_BOOL | options::TYPE_INT | options::TYPE_FIXED => Some(Value::Word(r.words()?.first().copied().unwrap_or(0))),
                options::TYPE_STRING => {
                    let b = r.bytes()?;
                    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                    Some(Value::Str(String::from_utf8_lossy(&b[..end]).into_owned()))
                }
                _ => {
                    r.bytes()?;
                    None
                }
            };
            (vtype, vsize, value)
        };
        let fail = |w: &mut Writer, st: i32| {
            w.word(st).word(0).word(vtype).word(0).word(0).string(None);
        };
        let id = usize::try_from(opt).ok().and_then(|i| options::ALL.get(i).copied());
        let (Some(hd), Some(id)) = (handles.get_mut(&h), id) else {
            fail(w, status::INVAL);
            return w.send(out);
        };
        let mut info = 0;
        match action {
            0 => {}
            1 => {
                if hd.scanning() {
                    fail(w, status::DEVICE_BUSY);
                    return w.send(out);
                }
                match value.as_ref().and_then(|v| options::set(id, v, &mut hd.values, &self.offer)) {
                    Some(i) => info = i,
                    None => {
                        tracing::debug!(?id, ?value, "SANE option refused");
                        fail(w, status::INVAL);
                        return w.send(out);
                    }
                }
            }
            _ => {
                fail(w, status::UNSUPPORTED);
                return w.send(out);
            }
        }
        let _ = vsize;
        match options::get(id, &hd.values, &self.offer) {
            Some(Value::Word(x)) => {
                w.word(status::GOOD).word(info).word(options::kind(id, &self.offer)).word(4).word(1).word(x).string(None);
            }
            Some(Value::Str(s)) => {
                let size = options::size(id, &self.offer);
                w.word(status::GOOD).word(info).word(options::TYPE_STRING).word(size).padded(&s, size as usize).string(None);
            }
            None => fail(w, status::INVAL),
        }
        w.send(out)
    }

    /// Starts a scan: returns the data port at once; the data follows when the device sends it.
    fn start(&self, hd: &mut Handle, peer: SocketAddr, local: SocketAddr) -> Result<u16, i32> {
        if hd.scanning() {
            return Err(status::DEVICE_BUSY);
        }
        let settings = self.scanner.check(&hd.values.settings(&self.offer)).map_err(|e| error_status(&e))?;
        let listener = self.bind_data(local.ip()).map_err(|e| {
            tracing::warn!("SANE data port: {e}");
            status::IO_ERROR
        })?;
        let port = listener.local_addr().map_err(|_| status::IO_ERROR)?.port();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let wait = if settings.cleanup.crop { CROP_WAIT } else { Duration::from_secs(10) };
        let (tx, rx) = mpsc::channel();
        let scanner = self.scanner.clone();
        let c = cancel.clone();
        std::thread::Builder::new()
            .name("sane-scan".into())
            .spawn(move || {
                let mut sink = ChanSink(tx.clone());
                let r = scanner.scan(&settings, &|| c.load(Ordering::Relaxed), &mut sink).map(|_| ());
                let _ = tx.send(Event::Done(r));
            })
            .map_err(|_| status::IO_ERROR)?;
        // The scanner promises the frame as soon as it takes the scan, before the device is
        // ready (which can take many seconds): START is answered at once, so the client shows
        // its progress while the device warms up, and a later failure arrives as the data
        // stream's status. With the crop, the page size is known only once the scan is done.
        let frame = match rx.recv_timeout(wait) {
            Ok(Event::Frame(f)) => f,
            Ok(Event::Done(Err(e))) => {
                tracing::info!("SANE scan did not start: {e}");
                return Err(error_status(&e));
            }
            _ => {
                cancel.store(true, Ordering::Relaxed);
                return Err(status::IO_ERROR);
            }
        };
        tracing::info!(%peer, ?frame, "SANE scan started");
        let (c, d) = (cancel.clone(), done.clone());
        let started = Instant::now();
        std::thread::Builder::new()
            .name("sane-data".into())
            .spawn(move || {
                let r = send_data(listener, peer.ip(), rx, &c);
                if let Err(e) = &r {
                    c.store(true, Ordering::Relaxed);
                    tracing::info!("SANE data connection: {e}");
                }
                tracing::info!(ok = r.is_ok(), secs = started.elapsed().as_secs_f32(), "SANE scan ended");
                d.store(true, Ordering::Relaxed);
            })
            .map_err(|_| status::IO_ERROR)?;
        hd.scan = Some(Running { cancel, done, frame });
        Ok(port)
    }

    fn bind_data(&self, ip: IpAddr) -> io::Result<TcpListener> {
        match self.cfg.data_ports {
            None => TcpListener::bind((ip, 0)),
            Some((lo, hi)) => {
                let mut last = io::Error::new(io::ErrorKind::AddrInUse, "no free data port");
                for p in lo..=hi {
                    match TcpListener::bind((ip, p)) {
                        Ok(l) => return Ok(l),
                        Err(e) => last = e,
                    }
                }
                Err(last)
            }
        }
    }
}

/// Accepts the client's data connection and streams the scan as records; ends with the status.
fn send_data(listener: TcpListener, peer: IpAddr, rx: mpsc::Receiver<Event>, cancel: &AtomicBool) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let until = Instant::now() + DATA_CONNECT;
    let stream = loop {
        match listener.accept() {
            Ok((s, from)) if same_host(from.ip(), peer) => break s,
            Ok((_, from)) => tracing::warn!(%from, "SANE data connection from another host refused"),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if Instant::now() > until {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the client did not open the data connection"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(listener);
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(120)))?;
    let mut out = BufWriter::with_capacity(256 * 1024, stream);
    let end = |out: &mut BufWriter<TcpStream>, st: i32| -> io::Result<()> {
        out.write_all(&[0xff; 4])?;
        out.write_all(&[st as u8])?;
        out.flush()
    };
    loop {
        // While the client cancels, the scan thread notices and ends with Done(Canceled).
        match rx.recv() {
            Ok(Event::Lines(d)) => {
                for rec in d.chunks(1 << 20) {
                    out.write_all(&(rec.len() as u32).to_be_bytes())?;
                    out.write_all(rec)?;
                }
                out.flush()?;
            }
            Ok(Event::Frame(_)) => {}
            Ok(Event::Done(Ok(()))) => return end(&mut out, status::EOF),
            Ok(Event::Done(Err(e))) => {
                if !cancel.load(Ordering::Relaxed) {
                    tracing::warn!("SANE scan failed: {e}");
                }
                return end(&mut out, error_status(&e));
            }
            Err(_) => return end(&mut out, status::IO_ERROR),
        }
    }
}

#[cfg(test)]
mod tests;

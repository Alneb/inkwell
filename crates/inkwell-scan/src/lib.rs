//! Scans as a stream of lines, for every protocol (SANE net, eSCL, the web UI).
//!
//! One [`Scanner`] owns the device's scan side and runs one scan at a time. A scan reports its
//! [`Frame`] (pixels, lines, channels) as soon as the device knows it, then hands whole lines
//! to the [`Sink`] as they arrive, through the live [`clean::Cleaner`] (or, with the smart
//! edges of [`layout`], the whole page at the end). With the raw transfer
//! (the default) the lines arrive while the head travels, so a SANE client draws the page
//! line by line; a JPEG transfer is faster on the wire but is decoded only once complete.

pub mod clean;
pub mod layout;

use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use inkwell_device::{DeviceError, Printer};
use inkwell_ledm::scan::{Format, ScanSettings};
use inkwell_ledm::{ScanCaps, ScanColor, ScanFormat};

pub use clean::Cleanup;

/// How the page travels from the device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transfer {
    /// Uncompressed lines: lossless, and live.
    #[default]
    Raw,
    /// The device's JPEG: about a third faster, softer, and complete only at the end.
    Jpeg,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub color: ScanColor,
    pub resolution: u32,
    /// x, y, width, height in 1/300 inch.
    pub region: (u32, u32, u32, u32),
    pub transfer: Transfer,
    pub cleanup: Cleanup,
}

/// The page as it will be delivered: 8 bits per sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 3 (RGB) or 1 (gray).
    pub channels: u8,
}

impl Frame {
    pub fn bytes_per_line(&self) -> usize {
        self.width as usize * self.channels as usize
    }

    /// The frame a scan with these settings will deliver (the device scales the region exactly).
    pub fn expected(s: &Settings) -> Self {
        let px = |v: u32| (u64::from(v) * u64::from(s.resolution) / 300) as u32;
        Self { width: px(s.region.2), height: px(s.region.3), channels: channels(s.color) }
    }
}

fn channels(c: ScanColor) -> u8 {
    if c == ScanColor::Color8 { 3 } else { 1 }
}

/// Both sinks get everything (the second is optional).
struct Tee<'a, 'b>(&'a mut dyn Sink, Option<&'b mut dyn Sink>);

impl Sink for Tee<'_, '_> {
    fn frame(&mut self, f: Frame) {
        self.0.frame(f);
        if let Some(l) = self.1.as_mut() {
            l.frame(f);
        }
    }
    fn lines(&mut self, d: &[u8]) {
        self.0.lines(d);
        if let Some(l) = self.1.as_mut() {
            l.lines(d);
        }
    }
}

/// Where a scan goes.
pub trait Sink {
    /// Called once, before any line.
    fn frame(&mut self, frame: Frame);
    /// Whole lines, in order; all of them add up to the frame.
    fn lines(&mut self, data: &[u8]);
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("the scanner is busy")]
    Busy,
    #[error("scan canceled")]
    Canceled,
    #[error("scan failed: {0}")]
    Failed(String),
}

impl From<DeviceError> for Error {
    fn from(e: DeviceError) -> Self {
        match e {
            DeviceError::ScanCanceled => Error::Canceled,
            e => Error::Failed(e.to_string()),
        }
    }
}

pub struct Scanner {
    pub caps: ScanCaps,
    device: Arc<dyn Printer>,
    busy: Mutex<()>,
    /// How long the device may take to have the page ready (and to become idle first).
    pub ready_within: Duration,
}

/// Colours offered (Gray8 and Color8 come raw and as JPEG; K1 is left out).
pub fn colors(caps: &ScanCaps) -> Vec<ScanColor> {
    caps.colors
        .iter()
        .filter(|c| c.color != ScanColor::K1 && c.formats.contains(&ScanFormat::Raw) && c.formats.contains(&ScanFormat::Jpeg))
        .map(|c| c.color)
        .collect()
}

/// Square resolutions offered for a colour, ascending.
pub fn resolutions(caps: &ScanCaps, color: ScanColor) -> Vec<u32> {
    let mut r: Vec<u32> = caps.resolutions.iter().filter(|r| r.x == r.y && r.colors.contains(&color)).map(|r| r.x).collect();
    r.sort_unstable();
    r.dedup();
    r
}

impl Scanner {
    pub fn new(device: Arc<dyn Printer>, caps: ScanCaps) -> Self {
        Self { caps, device, busy: Mutex::new(()), ready_within: Duration::from_secs(180) }
    }

    /// Checks settings against the device; the region is clipped to the platen.
    pub fn check(&self, s: &Settings) -> Result<Settings, Error> {
        if !colors(&self.caps).contains(&s.color) {
            return Err(Error::Invalid(format!("the device does not offer {:?}", s.color)));
        }
        if !resolutions(&self.caps, s.color).contains(&s.resolution) {
            return Err(Error::Invalid(format!("resolution {} is not offered for {:?}", s.resolution, s.color)));
        }
        let (maxw, maxh) = self.caps.max_size;
        let (x, y) = (s.region.0.min(maxw), s.region.1.min(maxh));
        let (w, h) = (s.region.2.min(maxw - x), s.region.3.min(maxh - y));
        if w < self.caps.min_size.0 || h < self.caps.min_size.1 {
            return Err(Error::Invalid(format!("region {w}x{h} is smaller than the minimum")));
        }
        Ok(Settings { region: (x, y, w, h), ..s.clone() })
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.busy.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// One scan into `sink`; [`Error::Busy`] if another is running. `cancel` is polled.
    ///
    /// Without the crop, the sink gets exactly `Frame::expected(&self.check(s)?)` at once, so a
    /// client can be told the page size before the device answers; should the device differ,
    /// lines are cropped or padded with white to fit. With the crop (`s.cleanup.crop`), the
    /// frame and all the lines come at the end, in the size the smart edges chose.
    pub fn scan(&self, s: &Settings, cancel: &dyn Fn() -> bool, sink: &mut dyn Sink) -> Result<Frame, Error> {
        self.scan_live(s, cancel, sink, None)
    }

    /// [`Scanner::scan`], and `live` gets the page as it arrives (before any crop), to show it
    /// growing; with the crop off, `sink` already gets the lines live and `live` gets the same.
    pub fn scan_live(&self, s: &Settings, cancel: &dyn Fn() -> bool, sink: &mut dyn Sink, live: Option<&mut dyn Sink>) -> Result<Frame, Error> {
        let s = self.check(s)?;
        let _g = match self.busy.try_lock() {
            Ok(g) => g,
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
        };
        if !s.cleanup.crop {
            let mut tee = Tee(sink, live);
            let mut fit = Conform::new(Frame::expected(&s), &mut tee);
            self.scan_device(&s, cancel, &mut fit)?;
            fit.finish();
            return Ok(fit.want);
        }
        // Smart edges need the whole page: it is collected, cut, then handed on at once.
        let mut page = Collect::default();
        let mut tee = Tee(&mut page, live);
        let mut fit = Conform::new(Frame::expected(&s), &mut tee);
        self.scan_device(&s, cancel, &mut fit)?;
        fit.finish();
        let want = fit.want;
        let t = Instant::now();
        let (frame, data, layout) = layout::smart_edges(page.data, want, s.resolution);
        tracing::info!(?layout, ?frame, secs = t.elapsed().as_secs_f32(), "smart edges");
        sink.frame(frame);
        sink.lines(&data);
        Ok(frame)
    }

    fn scan_device(&self, s: &Settings, cancel: &dyn Fn() -> bool, sink: &mut dyn Sink) -> Result<Frame, Error> {
        let t = Instant::now();
        let ledm = ScanSettings {
            resolution: s.resolution,
            color: s.color,
            format: if s.transfer == Transfer::Raw { Format::Raw } else { Format::Jpeg },
            region: s.region,
            q_factor: 15,
            brightness: 1000,
            contrast: 1000,
        };
        let ch = channels(s.color);
        let frame = match s.transfer {
            Transfer::Raw => self.raw(s, &ledm, ch, cancel, sink)?,
            Transfer::Jpeg => {
                let jpeg = inkwell_device::scan(self.device.as_ref(), &ledm, self.ready_within, cancel)?;
                if cancel() {
                    return Err(Error::Canceled);
                }
                let (frame, pixels) = decode_jpeg(&jpeg, ch)?;
                sink.frame(frame);
                let mut cl = clean::Cleaner::new(frame.width, frame.height, ch, s.resolution, s.cleanup);
                cl.push(&pixels, &mut |b| sink.lines(b));
                cl.finish(&mut |b| sink.lines(b));
                frame
            }
        };
        tracing::info!(?frame, settings = ?s, secs = t.elapsed().as_secs_f32(), "scan done");
        Ok(frame)
    }

    fn raw(&self, s: &Settings, ledm: &ScanSettings, ch: u8, cancel: &dyn Fn() -> bool, sink: &mut dyn Sink) -> Result<Frame, Error> {
        struct State<'a> {
            frame: Option<Frame>,
            /// Bytes per line as the device sends it (may carry padding).
            device_line: usize,
            partial: Vec<u8>,
            lines_in: usize,
            cleaner: Option<clean::Cleaner>,
            sink: &'a mut dyn Sink,
        }
        let mut st = State { frame: None, device_line: 0, partial: Vec::new(), lines_in: 0, cleaner: None, sink };
        let cell = std::cell::RefCell::new(&mut st);
        let expected = Frame::expected(s);
        inkwell_device::scan_stream(
            self.device.as_ref(),
            ledm,
            self.ready_within,
            cancel,
            &mut |job| {
                let mut st = cell.borrow_mut();
                let (w, h) = job.image_size.unwrap_or((expected.width, expected.height));
                let frame = Frame { width: w, height: h, channels: ch };
                st.device_line = job.bytes_per_line.map(|b| b as usize).filter(|&b| b >= frame.bytes_per_line()).unwrap_or(frame.bytes_per_line());
                st.cleaner = Some(clean::Cleaner::new(w, h, ch, s.resolution, s.cleanup));
                st.frame = Some(frame);
                st.sink.frame(frame);
            },
            &mut |bytes| {
                let mut guard = cell.borrow_mut();
                let st = &mut **guard;
                let Some(frame) = st.frame else { return };
                st.partial.extend_from_slice(bytes);
                let dl = st.device_line;
                let take = st.partial.len() / dl;
                let room = (frame.height as usize).saturating_sub(st.lines_in);
                let n = take.min(room);
                if n > 0 {
                    let bpl = frame.bytes_per_line();
                    let mut lines = Vec::with_capacity(n * bpl);
                    for l in st.partial[..n * dl].chunks_exact(dl) {
                        lines.extend_from_slice(&l[..bpl]);
                    }
                    st.lines_in += n;
                    let (cl, sink) = (st.cleaner.as_mut().expect("frame first"), &mut *st.sink);
                    cl.push(&lines, &mut |b| sink.lines(b));
                }
                st.partial.drain(..take * dl);
            },
        )?;
        let st = cell.into_inner();
        let frame = st.frame.ok_or_else(|| Error::Failed("the device sent no page".into()))?;
        // A short page is padded with white, so the client gets the lines it was promised.
        let missing = (frame.height as usize).saturating_sub(st.lines_in);
        if missing > 0 {
            tracing::warn!(missing, "the device sent a short page; padding with white");
            let pad = vec![255u8; missing * frame.bytes_per_line()];
            let (cl, sink) = (st.cleaner.as_mut().expect("frame first"), &mut *st.sink);
            cl.push(&pad, &mut |b| sink.lines(b));
        }
        let (cl, sink) = (st.cleaner.as_mut().expect("frame first"), &mut *st.sink);
        cl.finish(&mut |b| sink.lines(b));
        Ok(frame)
    }
}

/// Keeps the whole page.
#[derive(Default)]
struct Collect {
    data: Vec<u8>,
}

impl Sink for Collect {
    fn frame(&mut self, f: Frame) {
        self.data.reserve(f.bytes_per_line() * f.height as usize);
    }
    fn lines(&mut self, d: &[u8]) {
        self.data.extend_from_slice(d);
    }
}

/// Makes whatever the device delivers fit the promised frame.
struct Conform<'a> {
    want: Frame,
    got: Option<Frame>,
    lines_out: usize,
    partial: Vec<u8>,
    sink: &'a mut dyn Sink,
}

impl<'a> Conform<'a> {
    fn new(want: Frame, sink: &'a mut dyn Sink) -> Self {
        sink.frame(want);
        Self { want, got: None, lines_out: 0, partial: Vec::new(), sink }
    }

    /// After a successful scan, pads a short page with white.
    fn finish(&mut self) {
        if self.got.is_none() || self.lines_out >= self.want.height as usize {
            return;
        }
        let missing = self.want.height as usize - self.lines_out;
        self.sink.lines(&vec![255; missing * self.want.bytes_per_line()]);
        self.lines_out += missing;
    }
}

impl Sink for Conform<'_> {
    fn frame(&mut self, f: Frame) {
        if f != self.want {
            tracing::warn!(device = ?f, promised = ?self.want, "the device page differs from the request; fitting it");
        }
        self.got = Some(f);
    }

    fn lines(&mut self, data: &[u8]) {
        let Some(got) = self.got else { return };
        if got == self.want {
            let room = (self.want.height as usize - self.lines_out) * self.want.bytes_per_line();
            let n = data.len().min(room);
            self.lines_out += n / self.want.bytes_per_line().max(1);
            if n > 0 {
                self.sink.lines(&data[..n]);
            }
            return;
        }
        let (gl, wl) = (got.bytes_per_line(), self.want.bytes_per_line());
        self.partial.extend_from_slice(data);
        let take = self.partial.len() / gl;
        let n = take.min((self.want.height as usize).saturating_sub(self.lines_out));
        let mut out = Vec::with_capacity(n * wl);
        for l in self.partial[..n * gl].chunks_exact(gl) {
            let k = gl.min(wl);
            out.extend_from_slice(&l[..k]);
            out.resize(out.len() + (wl - k), 255);
        }
        self.partial.drain(..take * gl);
        self.lines_out += n;
        if !out.is_empty() {
            self.sink.lines(&out);
        }
    }
}

/// Decodes a JPEG into 8-bit lines with `channels` samples per pixel.
pub fn decode_jpeg(jpeg: &[u8], channels: u8) -> Result<(Frame, Vec<u8>), Error> {
    let mut d = jpeg_decoder::Decoder::new(jpeg);
    let px = d.decode().map_err(|e| Error::Failed(format!("JPEG from the device: {e}")))?;
    let info = d.info().ok_or_else(|| Error::Failed("JPEG without a header".into()))?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let pixels = match (info.pixel_format, channels) {
        (jpeg_decoder::PixelFormat::RGB24, 3) | (jpeg_decoder::PixelFormat::L8, 1) => px,
        (jpeg_decoder::PixelFormat::L8, 3) => px.iter().flat_map(|&v| [v, v, v]).collect(),
        (jpeg_decoder::PixelFormat::RGB24, 1) => {
            px.as_chunks::<3>().0.iter().map(|p| ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29) >> 8) as u8).collect()
        }
        (f, _) => return Err(Error::Failed(format!("JPEG pixel format {f:?}"))),
    };
    Ok((Frame { width: w, height: h, channels }, pixels))
}

#[cfg(test)]
mod tests;

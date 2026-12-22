//! eSCL ("AirScan", Mopria scan) on top of the printer's LEDM scan jobs (message
//! shapes after AirSane and the Mopria eSCL specification). The HTTP side lives in `inkwell serve`;
//! this crate answers the four resources:
//!
//! - `GET /eSCL/ScannerCapabilities` ([`Scanner::capabilities`]): from the device's ScanCaps.
//! - `GET /eSCL/ScannerStatus` ([`Scanner::status`]).
//! - `POST /eSCL/ScanJobs` ([`Scanner::create`]): checks the settings and starts the scan at once,
//!   on its own thread; the reply's `Location` is the job.
//! - `GET <job>/NextDocument` ([`Scanner::next_document`]): waits for the page, hands it over
//!   once (the platen has one page; the next call is 404, which ends the client's loop);
//!   `DELETE <job>` ([`Scanner::delete`]) cancels it.
//!
//! Scans run on the shared [`inkwell_scan::Scanner`] (raw transfer, live cleanup), so eSCL and
//! SANE take turns on the one device. The intent picks the cleanup: Document and TextAndGraphic
//! are cleaned (tint, glass edges), Photo is not; Preview uses the device's faster JPEG.
//! Formats: JPEG we encode ourselves (quality [`JPEG_QUALITY`]) and PDF wrapping that JPEG.
//! Black-and-white (K1) is raw only on this device and is not offered.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use inkwell_ledm::dom::Element;
use inkwell_ledm::{ScanCaps, ScanColor, ScanFormat};
use inkwell_scan::{Cleanup, Frame, Settings, Transfer};

pub mod pdf;

pub const NS: &str = r#"xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm""#;
pub const VERSION: &str = "2.63";
/// JPEG quality of what we send (the device's own JPEG is visibly softer: SCAN-LIVE.md §3).
pub const JPEG_QUALITY: u8 = 92;
/// Ended jobs stay listed in ScannerStatus this long.
pub const KEEP_ENDED: Duration = Duration::from_secs(300);

/// What the scanner says about itself.
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub make_and_model: String,
    pub serial: String,
    pub uuid: String,
    pub admin_uri: String,
    pub icon_uri: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutFormat {
    Jpeg,
    Pdf,
}

impl OutFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Pdf => "application/pdf",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Document,
    TextAndGraphic,
    Photo,
    Preview,
}

impl Intent {
    fn cleanup(self) -> Cleanup {
        if self == Self::Photo { Cleanup::OFF } else { Cleanup::DOCUMENT }
    }
}

/// A checked eSCL ScanSettings.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub color: ScanColor,
    pub resolution: u32,
    /// x, y, width, height in 1/300 inch.
    pub region: (u32, u32, u32, u32),
    pub format: OutFormat,
    pub intent: Intent,
}

impl Request {
    pub fn settings(&self) -> Settings {
        Settings {
            color: self.color,
            resolution: self.resolution,
            region: self.region,
            transfer: if self.intent == Intent::Preview { Transfer::Jpeg } else { Transfer::Raw },
            cleanup: self.intent.cleanup(),
        }
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn color_mode(c: ScanColor) -> Option<&'static str> {
    match c {
        ScanColor::Color8 => Some("RGB24"),
        ScanColor::Gray8 => Some("Grayscale8"),
        ScanColor::K1 => None,
    }
}

/// Colours the device can send as JPEG, which is what we serve.
fn jpeg_colors(caps: &ScanCaps) -> Vec<ScanColor> {
    caps.colors.iter().filter(|c| c.formats.contains(&ScanFormat::Jpeg) && color_mode(c.color).is_some()).map(|c| c.color).collect()
}

/// Resolutions (square) offered for a colour.
fn resolutions(caps: &ScanCaps, color: ScanColor) -> Vec<u32> {
    caps.resolutions.iter().filter(|r| r.x == r.y && r.colors.contains(&color)).map(|r| r.x).collect()
}

pub fn capabilities_xml(caps: &ScanCaps, info: &Info) -> String {
    let colors = jpeg_colors(caps);
    let mut res: Vec<u32> = colors.iter().flat_map(|&c| resolutions(caps, c)).collect();
    res.sort_unstable();
    res.dedup();
    let modes: String = colors.iter().filter_map(|&c| color_mode(c)).map(|m| format!("<scan:ColorMode>{m}</scan:ColorMode>")).collect();
    let formats: String = [OutFormat::Jpeg, OutFormat::Pdf]
        .iter()
        .map(|f| format!("<pwg:DocumentFormat>{0}</pwg:DocumentFormat><scan:DocumentFormatExt>{0}</scan:DocumentFormatExt>", f.mime()))
        .collect();
    let resx: String = res
        .iter()
        .map(|r| format!("<scan:DiscreteResolution><scan:XResolution>{r}</scan:XResolution><scan:YResolution>{r}</scan:YResolution></scan:DiscreteResolution>"))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities {NS}>
<pwg:Version>{VERSION}</pwg:Version>
<pwg:MakeAndModel>{mm}</pwg:MakeAndModel>
<pwg:SerialNumber>{sn}</pwg:SerialNumber>
<scan:UUID>{uuid}</scan:UUID>
<scan:AdminURI>{admin}</scan:AdminURI>
<scan:IconURI>{icon}</scan:IconURI>
<scan:Platen><scan:PlatenInputCaps>
<scan:MinWidth>{minw}</scan:MinWidth><scan:MaxWidth>{maxw}</scan:MaxWidth>
<scan:MinHeight>{minh}</scan:MinHeight><scan:MaxHeight>{maxh}</scan:MaxHeight>
<scan:MaxScanRegions>1</scan:MaxScanRegions>
<scan:SettingProfiles><scan:SettingProfile>
<scan:ColorModes>{modes}</scan:ColorModes>
<scan:DocumentFormats>{formats}</scan:DocumentFormats>
<scan:SupportedResolutions><scan:DiscreteResolutions>{resx}</scan:DiscreteResolutions></scan:SupportedResolutions>
<scan:ColorSpaces><scan:ColorSpace>sRGB</scan:ColorSpace></scan:ColorSpaces>
</scan:SettingProfile></scan:SettingProfiles>
<scan:SupportedIntents><scan:Intent>Document</scan:Intent><scan:Intent>TextAndGraphic</scan:Intent><scan:Intent>Photo</scan:Intent><scan:Intent>Preview</scan:Intent></scan:SupportedIntents>
<scan:MaxOpticalXResolution>{ox}</scan:MaxOpticalXResolution><scan:MaxOpticalYResolution>{oy}</scan:MaxOpticalYResolution>
<scan:RiskyLeftMargin>0</scan:RiskyLeftMargin><scan:RiskyRightMargin>0</scan:RiskyRightMargin><scan:RiskyTopMargin>0</scan:RiskyTopMargin><scan:RiskyBottomMargin>0</scan:RiskyBottomMargin>
</scan:PlatenInputCaps></scan:Platen>
</scan:ScannerCapabilities>
"#,
        mm = esc(&info.make_and_model),
        sn = esc(&info.serial),
        uuid = esc(&info.uuid),
        admin = esc(&info.admin_uri),
        icon = esc(&info.icon_uri),
        minw = caps.min_size.0,
        maxw = caps.max_size.0,
        minh = caps.min_size.1,
        maxh = caps.max_size.1,
        ox = caps.max_optical.0,
        oy = caps.max_optical.1,
    )
}

/// Parses and checks a client's ScanSettings against the device.
pub fn parse_settings(xml: &str, caps: &ScanCaps) -> Result<Request, String> {
    let r = Element::parse(xml).map_err(|e| format!("ScanSettings: {e}"))?;
    if r.name != "ScanSettings" {
        return Err(format!("expected ScanSettings, got {}", r.name));
    }
    if let Some(src) = r.text_of("InputSource")
        && src != "Platen"
    {
        return Err(format!("input source {src} is not available (platen only)"));
    }
    let color = match r.text_of("ColorMode").unwrap_or("RGB24") {
        "RGB24" => ScanColor::Color8,
        "Grayscale8" => ScanColor::Gray8,
        other => return Err(format!("colour mode {other} is not supported")),
    };
    if !jpeg_colors(caps).contains(&color) {
        return Err(format!("the device does not offer {color:?}"));
    }
    let num = |e: &Element, n: &str| -> Result<Option<u32>, String> {
        e.text_of(n).map(|t| t.trim().parse::<u32>().map_err(|_| format!("{n}: {t:?} is not a number"))).transpose()
    };
    let xres = num(&r, "XResolution")?.unwrap_or(300);
    let yres = num(&r, "YResolution")?.unwrap_or(xres);
    if xres != yres || !resolutions(caps, color).contains(&xres) {
        return Err(format!("resolution {xres}x{yres} is not offered for {color:?}"));
    }
    let (maxw, maxh) = caps.max_size;
    let mut region = (0, 0, maxw, maxh);
    if let Some(reg) = r.find("ScanRegion") {
        if let Some(u) = reg.text_of("ContentRegionUnits")
            && !u.ends_with("ThreeHundredthsOfInches")
        {
            return Err(format!("region units {u} are not supported"));
        }
        let x = num(reg, "XOffset")?.unwrap_or(0).min(maxw);
        let y = num(reg, "YOffset")?.unwrap_or(0).min(maxh);
        let w = num(reg, "Width")?.unwrap_or(maxw).min(maxw - x);
        let h = num(reg, "Height")?.unwrap_or(maxh).min(maxh - y);
        if w < caps.min_size.0 || h < caps.min_size.1 {
            return Err(format!("region {w}x{h} is smaller than the minimum"));
        }
        region = (x, y, w, h);
    }
    let format = match r.text_of("DocumentFormatExt").or(r.text_of("DocumentFormat")).unwrap_or("image/jpeg") {
        "image/jpeg" => OutFormat::Jpeg,
        "application/pdf" => OutFormat::Pdf,
        other => return Err(format!("document format {other} is not supported")),
    };
    let intent = match r.text_of("Intent").unwrap_or("Document") {
        "Photo" => Intent::Photo,
        "Preview" => Intent::Preview,
        "TextAndGraphic" => Intent::TextAndGraphic,
        _ => Intent::Document,
    };
    Ok(Request { color, resolution: xres, region, format, intent })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Processing,
    Completed,
    Canceled,
    Aborted,
}

pub struct Document {
    pub mime: &'static str,
    pub data: Vec<u8>,
    /// Pixels, when known (from the JPEG).
    pub size: Option<(u32, u32, u8)>,
}

struct JobData {
    state: JobState,
    result: Option<Result<Document, String>>,
    images: u32,
    taken: bool,
    ended: Option<Instant>,
}

struct Job {
    id: String,
    created: Instant,
    req: Request,
    cancel: AtomicBool,
    data: Mutex<JobData>,
    done: Condvar,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 409 Conflict: settings the scanner cannot do.
    #[error("{0}")]
    Invalid(String),
    /// 503: a scan is already running.
    #[error("the scanner is busy")]
    Busy,
    /// 404: no such job, or no more documents.
    #[error("not found")]
    NotFound,
    /// 500: the scan failed.
    #[error("scan failed: {0}")]
    Failed(String),
}

pub struct Scanner {
    pub info: Info,
    pub caps: ScanCaps,
    scan: Arc<inkwell_scan::Scanner>,
    jobs: Mutex<Vec<Arc<Job>>>,
    /// How long the device may take to have the page ready, and NextDocument to wait for it.
    pub ready_within: Duration,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn job_uuid(scanner: &str, n: u64) -> String {
    // Unique per process and scanner; eSCL only needs it to be a stable job name.
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let s = &scanner.get(..8).unwrap_or("00000000");
    format!("{s}-{:04x}-{:04x}-{:04x}-{:012x}", (n >> 16) as u16, n as u16, (t >> 48) as u16, t & 0xffff_ffff_ffff)
}

impl Scanner {
    pub fn new(scan: Arc<inkwell_scan::Scanner>, info: Info) -> Self {
        Self { info, caps: scan.caps.clone(), scan, jobs: Mutex::new(Vec::new()), ready_within: Duration::from_secs(300) }
    }

    pub fn capabilities(&self) -> String {
        capabilities_xml(&self.caps, &self.info)
    }

    fn prune(&self, jobs: &mut Vec<Arc<Job>>) {
        jobs.retain(|j| j.data.lock().unwrap().ended.is_none_or(|t| t.elapsed() < KEEP_ENDED));
    }

    pub fn status(&self) -> String {
        let mut jobs = self.jobs.lock().unwrap();
        self.prune(&mut jobs);
        let busy = self.scan.is_busy() || jobs.iter().any(|j| j.data.lock().unwrap().state == JobState::Processing);
        let infos: String = jobs
            .iter()
            .map(|j| {
                let d = j.data.lock().unwrap();
                let (state, reason) = match d.state {
                    JobState::Processing if d.result.is_some() => ("Processing", "JobScanningAndTransferring"),
                    JobState::Processing => ("Processing", "JobScanning"),
                    JobState::Completed => ("Completed", "JobCompletedSuccessfully"),
                    JobState::Canceled => ("Canceled", "JobCanceledByUser"),
                    JobState::Aborted => ("Aborted", "AbortedBySystem"),
                };
                let to_transfer = u32::from(d.result.as_ref().is_some_and(|r| r.is_ok()) && !d.taken);
                format!(
                    "<scan:JobInfo><pwg:JobUri>/eSCL/ScanJobs/{id}</pwg:JobUri><pwg:JobUuid>{id}</pwg:JobUuid><scan:Age>{age}</scan:Age><pwg:ImagesCompleted>{done}</pwg:ImagesCompleted><pwg:ImagesToTransfer>{to_transfer}</pwg:ImagesToTransfer><pwg:JobState>{state}</pwg:JobState><pwg:JobStateReasons><pwg:JobStateReason>{reason}</pwg:JobStateReason></pwg:JobStateReasons></scan:JobInfo>",
                    id = j.id,
                    age = j.created.elapsed().as_secs(),
                    done = d.images,
                )
            })
            .collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<scan:ScannerStatus {NS}>\n<pwg:Version>{VERSION}</pwg:Version>\n<pwg:State>{}</pwg:State>\n<scan:Jobs>{infos}</scan:Jobs>\n</scan:ScannerStatus>\n",
            if busy { "Processing" } else { "Idle" }
        )
    }

    fn find(&self, id: &str) -> Option<Arc<Job>> {
        self.jobs.lock().unwrap().iter().find(|j| j.id == id).cloned()
    }

    /// Starts a scan; returns the job id (`/eSCL/ScanJobs/<id>`).
    pub fn create(self: &Arc<Self>, settings_xml: &str) -> Result<String, Error> {
        let req = parse_settings(settings_xml, &self.caps).map_err(Error::Invalid)?;
        let job = {
            let mut jobs = self.jobs.lock().unwrap();
            self.prune(&mut jobs);
            if self.scan.is_busy() || jobs.iter().any(|j| j.data.lock().unwrap().state == JobState::Processing) {
                return Err(Error::Busy);
            }
            let job = Arc::new(Job {
                id: job_uuid(&self.info.uuid, NEXT.fetch_add(1, Ordering::Relaxed)),
                created: Instant::now(),
                req,
                cancel: AtomicBool::new(false),
                data: Mutex::new(JobData { state: JobState::Processing, result: None, images: 0, taken: false, ended: None }),
                done: Condvar::new(),
            });
            jobs.push(job.clone());
            job
        };
        tracing::info!(job = %job.id, req = ?job.req, "scan started");
        let me = self.clone();
        let j = job.clone();
        std::thread::Builder::new().name("scan".into()).spawn(move || me.run(&j)).map_err(|e| Error::Failed(e.to_string()))?;
        Ok(job.id.clone())
    }

    fn run(&self, job: &Job) {
        struct Collect {
            frame: Option<Frame>,
            data: Vec<u8>,
        }
        impl inkwell_scan::Sink for Collect {
            fn frame(&mut self, f: Frame) {
                self.data.reserve(f.bytes_per_line() * f.height as usize);
                self.frame = Some(f);
            }
            fn lines(&mut self, d: &[u8]) {
                self.data.extend_from_slice(d);
            }
        }
        let r = &job.req;
        let t = Instant::now();
        let mut out = Collect { frame: None, data: Vec::new() };
        let result = self
            .scan
            .scan(&r.settings(), &|| job.cancel.load(Ordering::Relaxed), &mut out)
            .map_err(|e| e.to_string())
            .and_then(|f| encode_jpeg(&out.data, f, r.resolution).map(|j| (f, j)))
            .map(|(f, jpeg)| {
                let size = Some((f.width, f.height, f.channels));
                match r.format {
                    OutFormat::Jpeg => Document { mime: OutFormat::Jpeg.mime(), data: jpeg, size },
                    OutFormat::Pdf => {
                        Document { mime: OutFormat::Pdf.mime(), data: pdf::from_jpeg(&jpeg, (f.width, f.height, f.channels), r.resolution), size }
                    }
                }
            });
        drop(out);
        let mut d = job.data.lock().unwrap();
        match &result {
            Ok(doc) => {
                tracing::info!(job = %job.id, bytes = doc.data.len(), size = ?doc.size, secs = t.elapsed().as_secs_f32(), "scan done");
                d.images = 1;
            }
            Err(e) => {
                tracing::warn!(job = %job.id, "scan failed: {e}");
                d.state = if job.cancel.load(Ordering::Relaxed) { JobState::Canceled } else { JobState::Aborted };
                d.ended = Some(Instant::now());
            }
        }
        d.result = Some(result);
        job.done.notify_all();
    }

    /// The scanned page, once; waits up to `ready_within` for it.
    pub fn next_document(&self, id: &str) -> Result<Document, Error> {
        let job = self.find(id).ok_or(Error::NotFound)?;
        let mut d = job.data.lock().unwrap();
        let deadline = Instant::now() + self.ready_within;
        while d.result.is_none() && !d.taken {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Failed("timed out waiting for the scan".into()));
            }
            d = job.done.wait_timeout(d, left).unwrap().0;
        }
        if d.taken {
            return Err(Error::NotFound);
        }
        match d.result.take().unwrap() {
            Ok(doc) => {
                d.taken = true;
                d.state = JobState::Completed;
                d.ended = Some(Instant::now());
                Ok(doc)
            }
            Err(e) => {
                // Report the failure once; afterwards the job has no documents.
                d.taken = true;
                Err(Error::Failed(e))
            }
        }
    }

    /// `ScanImageInfo` for a job whose page has been scanned.
    pub fn image_info(&self, id: &str) -> Result<String, Error> {
        let job = self.find(id).ok_or(Error::NotFound)?;
        let d = job.data.lock().unwrap();
        let (w, h, c) = match &d.result {
            Some(Ok(doc)) => doc.size.unwrap_or((0, 0, 3)),
            _ if d.taken => (0, 0, 3),
            _ => return Err(Error::NotFound),
        };
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<scan:ScanImageInfo {NS}><pwg:JobUri>/eSCL/ScanJobs/{id}</pwg:JobUri><pwg:JobUuid>{id}</pwg:JobUuid><scan:ActualWidth>{w}</scan:ActualWidth><scan:ActualHeight>{h}</scan:ActualHeight><scan:ActualBytesPerLine>{bpl}</scan:ActualBytesPerLine></scan:ScanImageInfo>\n",
            id = job.id,
            bpl = w * u32::from(c),
        ))
    }

    /// Cancels a running scan, or forgets a finished one.
    pub fn delete(&self, id: &str) -> Result<(), Error> {
        let job = self.find(id).ok_or(Error::NotFound)?;
        job.cancel.store(true, Ordering::Relaxed);
        let mut d = job.data.lock().unwrap();
        if d.state == JobState::Processing && !d.taken {
            d.state = JobState::Canceled;
        }
        d.ended.get_or_insert_with(Instant::now);
        Ok(())
    }
}

/// Encodes 8-bit lines as a baseline JPEG (4:4:4 for colour: text edges stay clean) with the
/// resolution in its JFIF header.
pub fn encode_jpeg(data: &[u8], f: Frame, dpi: u32) -> Result<Vec<u8>, String> {
    let (w, h) = (u16::try_from(f.width).map_err(|_| "image too wide for JPEG")?, u16::try_from(f.height).map_err(|_| "image too tall for JPEG")?);
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY);
    enc.set_density(jpeg_encoder::Density::Inch { x: dpi as u16, y: dpi as u16 });
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    let ct = if f.channels == 3 { jpeg_encoder::ColorType::Rgb } else { jpeg_encoder::ColorType::Luma };
    enc.encode(data, w, h, ct).map_err(|e| format!("JPEG: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests;

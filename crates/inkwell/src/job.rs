//! One print job, start to finish: render → scripted filters → driver → printer.
//! Every stage is logged by name; the job's working files live in their own directory under the
//! spool and are removed when the job ends, whatever the outcome.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use inkwell_device::{DeviceStatus, Printer};
use inkwell_pipeline::driver::{Driver, DriverReport, Hpcups, JobInfo};
use inkwell_pipeline::filter::{self, FilterOutcome};
use inkwell_pipeline::place;
use inkwell_pipeline::proc::Cancel;
use inkwell_pipeline::render::{Ghostscript, Scaling};
use inkwell_pipeline::sheets::{self, Sides};

use crate::config::Config;

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("putting several pages on a sheet: {0}")]
    Impose(String),
    #[error("spool: {0}")]
    Spool(std::io::Error),
    #[error("PPD: {0}")]
    Ppd(String),
    #[error(transparent)]
    Render(#[from] inkwell_pipeline::render::RenderError),
    #[error(transparent)]
    Place(#[from] inkwell_pipeline::place::PlaceError),
    #[error("unsupported document format (PDF, PostScript, PWG/CUPS raster and JPEG are)")]
    Format,
    #[error(transparent)]
    Driver(#[from] inkwell_pipeline::driver::DriverError),
    #[error("sending to the printer: {0}")]
    Send(#[from] inkwell_device::DeviceError),
    #[error("two-sided: {0}")]
    Sheets(#[from] inkwell_pipeline::sheets::SheetsError),
    #[error("writing {0}: {1}")]
    Output(PathBuf, std::io::Error),
    /// Stopped on request, during the named stage.
    #[error("canceled during {0}")]
    Canceled(&'static str),
}

impl JobError {
    /// The IPP job-state-reasons keyword for a job that ended with this error: the document's
    /// fault (a client can tell the user to send another file) or the system's.
    pub fn ipp_reason(&self) -> &'static str {
        match self {
            Self::Format | Self::Place(_) => "document-format-error",
            Self::Render(_) => "document-unprintable-error",
            Self::Canceled(_) => "job-canceled-by-user",
            _ => "aborted-by-system",
        }
    }
}

pub struct JobRequest<'a> {
    pub info: JobInfo,
    pub input: &'a Path,
    /// PPD option → choice, over the config's defaults.
    pub overrides: Vec<(String, String)>,
    pub copies: u32,
    /// Write the printer data here instead of sending it (dry run).
    pub pcl_out: Option<&'a Path>,
    pub cancel: Cancel,
    /// Only these pages (`1-3,5`), when set (IPP page-ranges).
    pub pages: Option<String>,
    /// IPP print-scaling of the job; the config's default when absent.
    pub scaling: Option<Scaling>,
    /// Told what the job is doing now, in words a person reads ("waiting for the printer: out of paper").
    pub progress: Option<&'a dyn Fn(&str)>,
    /// IPP sides. Two-sided needs the config's `manual_duplex` (else the job prints one-sided).
    pub sides: Sides,
    /// Several pages per sheet, or a booklet (imposed after rendering, before the filters).
    pub impose: Option<inkwell_pipeline::impose::Imposition>,
    /// The config's filters run (false: left out for this job, as the person asked).
    pub filters: bool,
    /// Waits until a person has done what it says and released the job; false when canceled.
    /// None: no one to wait for (dry run), the passes follow each other.
    pub hold: Option<&'a dyn Fn(&str) -> bool>,
}

impl std::fmt::Debug for JobRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobRequest").field("info", &self.info).field("input", &self.input).field("copies", &self.copies).finish_non_exhaustive()
    }
}

impl JobRequest<'_> {
    fn say(&self, what: &str) {
        if let Some(p) = self.progress {
            p(what);
        }
    }
}

#[derive(Debug)]
pub struct JobReport {
    pub pages: usize,
    pub filters: Vec<(String, FilterOutcome)>,
    pub driver: DriverReport,
    pub bytes: u64,
    pub elapsed: Duration,
}

/// Removes the job directory when dropped.
struct WorkDir(PathBuf);
impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(dir = %self.0.display(), "could not remove job directory: {e}");
        }
    }
}

/// The imposition a stored job asks for (`number-up`, `imposition-template` as IPP names them).
pub fn imposition_of(attrs: &serde_json::Map<String, serde_json::Value>) -> Option<inkwell_pipeline::impose::Imposition> {
    use inkwell_pipeline::impose::Imposition;
    if attrs.get("imposition-template").and_then(|v| v.as_str()) == Some("booklet") {
        return Some(Imposition::Booklet);
    }
    attrs.get("number-up").and_then(|v| v.as_u64()).filter(|&n| n > 1).map(|n| Imposition::NUp(n as u32))
}

/// What a document is, from its first bytes (clients' document-format is only a hint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocFormat {
    Pdf,
    PostScript,
    /// PWG raster or CUPS raster (any version).
    Raster,
    Jpeg,
    Unknown,
}

impl DocFormat {
    pub fn name(self) -> &'static str {
        match self {
            DocFormat::Pdf => "pdf",
            DocFormat::PostScript => "postscript",
            DocFormat::Raster => "raster",
            DocFormat::Jpeg => "jpeg",
            DocFormat::Unknown => "unknown",
        }
    }
    pub fn from_magic(head: &[u8]) -> Self {
        match head {
            [b'%', b'P', b'D', b'F', ..] => DocFormat::Pdf,
            [b'%', b'!', ..] => DocFormat::PostScript,
            [0xFF, 0xD8, 0xFF, ..] => DocFormat::Jpeg,
            [a, b, c, d, ..] if matches!(&[*a, *b, *c, *d], b"RaS2" | b"RaS3" | b"RaSt" | b"2SaR" | b"3SaR" | b"tSaR") => DocFormat::Raster,
            _ => DocFormat::Unknown,
        }
    }
    pub fn sniff(path: &Path) -> std::io::Result<Self> {
        use std::io::Read;
        let mut head = [0u8; 8];
        let n = std::fs::File::open(path)?.read(&mut head)?;
        Ok(Self::from_magic(&head[..n]))
    }
}

/// Universal Exit Language then a PCL reset: after a cancel mid-send this ends the job in the
/// printer, which then ejects the partial page instead of waiting for the rest of it.
pub(crate) const END_OF_JOB: &[u8] = b"\x1b%-12345X\x1bE\x1b%-12345X";
/// How long a canceled job waits for the printer to take [`END_OF_JOB`].
const END_OF_JOB_PATIENCE: Duration = Duration::from_secs(20);

/// The job's printer data, failing (so the USB copy stops) once the job is canceled.
struct CancelableReader<R> {
    inner: R,
    cancel: Cancel,
}
impl<R: std::io::Read> std::io::Read for CancelableReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_canceled() {
            return Err(std::io::Error::other(inkwell_pipeline::proc::CANCELED));
        }
        // Small reads, so a cancel is noticed within ~64 KiB of data.
        let n = buf.len().min(64 * 1024);
        self.inner.read(&mut buf[..n])
    }
}

/// How often a job waiting for the printer looks at it again.
const READY_POLL: Duration = Duration::from_secs(5);

/// Waits while the printer says it cannot print (out of paper, jammed, door open, cartridge
/// missing): the job stays processing, as it would with CUPS, until someone fixes the printer or
/// cancels the job. An unreadable status only warns (printing still works without LEDM).
fn wait_ready(printer: &dyn Printer, req: &JobRequest<'_>, id: u64) -> Result<(), JobError> {
    let cancel = &req.cancel;
    let mut waiting_for: Option<String> = None;
    loop {
        match inkwell_device::read_status(printer) {
            Ok(DeviceStatus { status, consumables }) => {
                let blocking: Vec<_> = status.categories.iter().filter(|c| c.blocks_printing()).collect();
                if blocking.is_empty() {
                    for c in &consumables {
                        tracing::info!(cartridge = %c.label, state = ?c.state, percent = ?c.percent_remaining, "supply");
                    }
                    if waiting_for.is_some() {
                        tracing::info!(job = id, "printer ready again");
                    }
                    tracing::info!(categories = ?status.categories, "printer status");
                    return Ok(());
                }
                let why = blocking.iter().map(|c| c.describe()).collect::<Vec<_>>().join("; ");
                if waiting_for.as_deref() != Some(why.as_str()) {
                    tracing::warn!(job = id, blocking = %why, "printer cannot print; the job waits");
                    req.say(&format!("waiting for the printer: {why}"));
                    waiting_for = Some(why);
                }
            }
            Err(e) => {
                tracing::warn!("printer status unreadable ({e}); sending anyway");
                return Ok(());
            }
        }
        let t = Instant::now();
        while t.elapsed() < READY_POLL {
            if cancel.is_canceled() {
                return Err(JobError::Canceled("waiting for the printer"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn run(cfg: &Config, printer: &dyn Printer, req: &JobRequest<'_>) -> Result<JobReport, JobError> {
    let t0 = Instant::now();
    let id = req.info.id;
    let dir = cfg.spool_dir.join(format!("job-{id}"));
    std::fs::create_dir_all(&dir).map_err(JobError::Spool)?;
    let _cleanup = WorkDir(dir.clone());
    let choices = cfg.choices(&req.overrides);
    tracing::info!(job = id, title = %req.info.title, ?choices, "job start");

    let ppd = inkwell_ppd::Ppd::open(&cfg.ppd).map_err(|e| JobError::Ppd(e.to_string()))?;
    let raster = dir.join("render.ras");
    let canceled = |stage| if req.cancel.is_canceled() { Err(JobError::Canceled(stage)) } else { Ok(()) };
    let gs = Ghostscript { program: cfg.gs.clone(), cancel: Some(req.cancel.clone()), page_list: req.pages.clone(), ..Default::default() };
    let t = Instant::now();
    let format = DocFormat::sniff(req.input).map_err(JobError::Spool)?;
    tracing::info!(job = id, ?format, "document");
    req.say("preparing the pages");
    let pages = match format {
        DocFormat::Pdf | DocFormat::PostScript => gs.render(&ppd, &choices, req.scaling.unwrap_or(cfg.scaling), req.input, &raster).map_err(JobError::from),
        DocFormat::Raster | DocFormat::Jpeg => (|| {
            let blank = Ghostscript { page_list: None, ..gs.clone() };
            let tmpl = place::template(&blank, &ppd, &choices, &dir)?;
            let m = ppd.hw_margins().unwrap_or([0.0; 4]);
            if format == DocFormat::Jpeg {
                place::jpeg_file(req.input, &tmpl, m, &raster)
            } else {
                place::raster_file(req.input, &tmpl, m, &raster, req.pages.as_deref())
            }
        })()
        .map_err(JobError::from),
        DocFormat::Unknown => Err(JobError::Format),
    }
    .or_else(|e| -> Result<usize, JobError> {
        canceled("render")?;
        Err(e)
    })?;
    canceled("render")?;
    tracing::info!(job = id, pages, secs = t.elapsed().as_secs_f32(), "stage render done");

    let (raster, pages) = match req.impose {
        None => (raster, pages),
        Some(how) => {
            let t = Instant::now();
            req.say("putting the pages on the sheets");
            let out = dir.join("imposed.ras");
            let sheets = inkwell_pipeline::impose::impose(&raster, &out, how).map_err(|e| JobError::Impose(e.to_string()))?;
            let _ = std::fs::remove_file(&raster);
            tracing::info!(job = id, ?how, pages, sheets, secs = t.elapsed().as_secs_f32(), "stage impose done");
            (out, sheets)
        }
    };
    canceled("impose")?;

    let t = Instant::now();
    req.say("adjusting the pages for the printer");
    let (filtered, filters) = if req.filters {
        filter::run_chain(&cfg.filters, &raster, &dir, Some(&req.cancel))
    } else {
        (raster.clone(), cfg.filters.iter().map(|f| (f.name.clone(), FilterOutcome::Disabled)).collect())
    };
    canceled("filters")?;
    tracing::info!(job = id, ?filters, secs = t.elapsed().as_secs_f32(), "stage filters done");

    // Passes: the printer data and how many times it is sent; a person acts between passes.
    let duplex = match (req.sides, &cfg.manual_duplex) {
        (Sides::One, _) => None,
        (_, None) => {
            tracing::warn!(job = id, "two-sided asked, but the config has no manual_duplex: printing one-sided");
            None
        }
        (_, Some(_)) if pages < 2 => None,
        (s, Some(how)) => Some((s, how)),
    };
    let driver = Hpcups { program: cfg.hpcups.clone(), ppd: cfg.ppd.clone(), timeout: Duration::from_secs(600), cancel: Some(req.cancel.clone()) };
    let t = Instant::now();
    req.say("converting for the printer");
    let convert = |input: &Path, out: &Path| {
        driver.convert(&req.info, &choices, input, out).or_else(|e| -> Result<_, JobError> {
            canceled("driver")?;
            Err(e.into())
        })
    };
    let copies = req.copies.max(1);
    let (passes, report, instructions): (Vec<(PathBuf, u32)>, DriverReport, Option<&str>) = match duplex {
        None => {
            let pcl = dir.join("job.pcl");
            let report = convert(&filtered, &pcl)?;
            (vec![(pcl, copies)], report, None)
        }
        Some((sides, how)) => {
            let split_dir = dir.join("pages");
            std::fs::create_dir_all(&split_dir).map_err(JobError::Spool)?;
            let split = sheets::split(&filtered, &split_dir)?;
            let (fronts, backs) = sheets::plan(split.len(), copies as usize, sides, how);
            tracing::info!(job = id, ?sides, sheets = fronts.len(), "two-sided by hand: fronts, then backs");
            let mut report = DriverReport { pages: 0, states: vec![] };
            let mut passes = vec![];
            for (name, list) in [("fronts", &fronts), ("backs", &backs)] {
                let ras = dir.join(format!("{name}.ras"));
                sheets::assemble(&split, list, &ras)?;
                let pcl = dir.join(format!("{name}.pcl"));
                let r = convert(&ras, &pcl)?;
                let _ = std::fs::remove_file(&ras);
                report.pages += r.pages;
                report.states.extend(r.states);
                passes.push((pcl, 1));
            }
            let _ = std::fs::remove_dir_all(&split_dir);
            (passes, report, Some(how.instructions.as_str()))
        }
    };
    canceled("driver")?;
    tracing::info!(job = id, pages = report.pages, states = ?report.states, secs = t.elapsed().as_secs_f32(), "stage driver done");

    let t = Instant::now();
    let mut bytes = 0;
    if let Some(out) = req.pcl_out {
        let mut all = vec![];
        for (pcl, n) in &passes {
            let data = std::fs::read(pcl).map_err(|e| JobError::Output(pcl.clone(), e))?;
            for _ in 0..*n {
                all.extend_from_slice(&data);
            }
        }
        std::fs::write(out, &all).map_err(|e| JobError::Output(out.into(), e))?;
        bytes = all.len() as u64;
        tracing::info!(job = id, out = %out.display(), bytes, passes = passes.len(), "stage send skipped (dry run)");
    } else {
        for (i, (pcl, n)) in passes.iter().enumerate() {
            if i > 0 {
                let what = instructions.unwrap_or("Release the job to go on.");
                tracing::info!(job = id, "side one sent; the job waits for the person to turn the stack over");
                let released = match req.hold {
                    Some(hold) => hold(what),
                    None => true,
                };
                if !released || req.cancel.is_canceled() {
                    return Err(JobError::Canceled("waiting for the second side"));
                }
                tracing::info!(job = id, "released; printing the backs");
            }
            let side = if passes.len() > 1 { Some(i + 1) } else { None };
            bytes += send(printer, req, pcl, *n, side)?;
        }
        tracing::info!(job = id, bytes, secs = t.elapsed().as_secs_f32(), "stage send done");
    }
    let elapsed = t0.elapsed();
    tracing::info!(job = id, pages, bytes, secs = elapsed.as_secs_f32(), "job done");
    Ok(JobReport { pages, filters, driver: report, bytes, elapsed })
}

/// Sends one pass `copies` times; `side` names it in the progress of a two-sided job.
fn send(printer: &dyn Printer, req: &JobRequest<'_>, pcl: &Path, copies: u32, side: Option<usize>) -> Result<u64, JobError> {
    let id = req.info.id;
    let canceled = |stage| if req.cancel.is_canceled() { Err(JobError::Canceled(stage)) } else { Ok(()) };
    wait_ready(printer, req, id)?;
    let mut bytes = 0;
    for copy in 1..=copies {
        canceled("send")?;
        req.say(&match side {
            Some(s) => format!("printing side {s} of 2"),
            None if copies > 1 => format!("printing copy {copy} of {copies}"),
            None => "printing".to_string(),
        });
        let f = std::fs::File::open(pcl).map_err(|e| JobError::Output(pcl.into(), e))?;
        let mut r = CancelableReader { inner: f, cancel: req.cancel.clone() };
        match printer.print(&mut r, &|| req.cancel.is_canceled()) {
            Ok(n) => bytes += n,
            Err(e) if req.cancel.is_canceled() => {
                tracing::warn!(job = id, copy, "send stopped ({e}); ending the job in the printer");
                // A printer that is out of paper takes nothing until it is fed; then the
                // next job's own UEL ends this one in the printer.
                let since = Instant::now();
                if let Err(e) = printer.print(&mut &END_OF_JOB[..], &|| since.elapsed() > END_OF_JOB_PATIENCE) {
                    tracing::warn!(job = id, "could not end the job in the printer: {e}");
                }
                return Err(JobError::Canceled("send"));
            }
            Err(e) => return Err(e.into()),
        }
        tracing::info!(job = id, copy, copies, bytes, "copy sent");
    }
    Ok(bytes)
}

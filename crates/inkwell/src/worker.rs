//! The queue worker: takes spooled jobs one at a time and runs them. While a job runs, a watcher
//! thread keeps its heartbeat fresh and turns a cancel written to the spool (by any process) into
//! the job's [`Cancel`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use inkwell_device::Printer;
use inkwell_pipeline::driver::JobInfo;
use inkwell_pipeline::filter::FilterOutcome;
use inkwell_pipeline::proc::Cancel;
use inkwell_pipeline::render::Scaling;
use inkwell_pipeline::sheets::Sides;
use inkwell_spool::{Job, Outcome, Spool};

use crate::config::Config;
use crate::job::{self, JobError};

const WATCH_EVERY: Duration = Duration::from_millis(300);

/// Runs one claimed job to its end and records the outcome.
pub fn process(cfg: &Config, printer: &dyn Printer, spool: &mut Spool, j: &Job) -> Result<Outcome, inkwell_spool::Error> {
    let cancel = Cancel::default();
    let done = AtomicBool::new(false);
    let document = spool.document(j.id);
    let shared: &Spool = spool;
    let progress = |what: &str| {
        tracing::info!(job = j.id, progress = what);
        if let Err(e) = shared.set_progress(j.id, Some(what)) {
            tracing::warn!(job = j.id, "progress: {e}");
        }
    };
    // Waits for a person: the job shows what to do until someone releases it (or cancels it).
    let hold = |what: &str| {
        tracing::info!(job = j.id, held = what, "waiting for a person");
        if let Err(e) = shared.set_held(j.id, Some(what)) {
            tracing::warn!(job = j.id, "hold: {e}");
        }
        let released = loop {
            if cancel.is_canceled() {
                break false;
            }
            match shared.release_requested(j.id) {
                Ok(true) => break true,
                Ok(false) => {}
                Err(e) => tracing::warn!(job = j.id, "hold: {e}"),
            }
            std::thread::sleep(WATCH_EVERY);
        };
        if let Err(e) = shared.set_held(j.id, None) {
            tracing::warn!(job = j.id, "hold: {e}");
        }
        released
    };
    let outcome = std::thread::scope(|s| {
        s.spawn(|| watch(&cfg.spool_dir, j.id, &cancel, &done));
        let req = job::JobRequest {
            info: JobInfo { id: j.id as u64, user: j.user.clone(), title: j.title.clone() },
            input: &document,
            overrides: j.options.clone(),
            copies: j.copies,
            pcl_out: None,
            cancel: cancel.clone(),
            pages: j.attrs.get("page-ranges").and_then(|v| v.as_str()).map(str::to_string),
            scaling: j.attrs.get("print-scaling").and_then(|v| v.as_str()).and_then(Scaling::from_ipp),
            progress: Some(&progress),
            sides: j.attrs.get("sides").and_then(|v| v.as_str()).and_then(Sides::from_ipp).unwrap_or(Sides::One),
            impose: job::imposition_of(&j.attrs),
            hold: Some(&hold),
            filters: j.attrs.get(inkwell_ipp::NO_FILTERS).and_then(|v| v.as_str()) != Some("off"),
        };
        let r = job::run(cfg, printer, &req);
        done.store(true, Ordering::SeqCst);
        match r {
            Ok(r) => {
                let fell_back: Vec<String> = r
                    .filters
                    .iter()
                    .filter_map(|(name, o)| match o {
                        FilterOutcome::FellBack(why) => Some(format!("filter {name} skipped: {why}")),
                        _ => None,
                    })
                    .collect();
                let mut notes = fell_back;
                notes.extend(r.driver.states.iter().filter(|s| s.starts_with('+')).map(|s| format!("printer: {}", &s[1..])));
                Outcome::Completed { pages: r.pages as i64, bytes: r.bytes as i64, message: (!notes.is_empty()).then(|| notes.join("; ")) }
            }
            Err(JobError::Canceled(stage)) => Outcome::Canceled { message: format!("canceled during {stage}") },
            Err(e) => Outcome::Aborted { message: e.to_string(), reason: Some(e.ipp_reason().into()) },
        }
    });
    tracing::info!(job = j.id, ?outcome, "job ended");
    spool.finish(j.id, &outcome)?;
    Ok(outcome)
}

/// Own connection, so it never waits on the worker's.
fn watch(dir: &Path, id: i64, cancel: &Cancel, done: &AtomicBool) {
    let spool = match Spool::open(dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(job = id, "watcher cannot open the spool ({e}); cancel will not work for this job");
            return;
        }
    };
    while !done.load(Ordering::SeqCst) {
        match spool.heartbeat(id) {
            Ok(true) if !cancel.is_canceled() => {
                tracing::info!(job = id, "cancel requested");
                cancel.cancel();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(job = id, "heartbeat: {e}"),
        }
        std::thread::sleep(WATCH_EVERY);
    }
}

/// Works the queue until it is empty (`stop_when_idle`) or forever, polling when idle. With
/// `until`, returns as soon as that job has ended, whoever ran it.
pub fn run_queue(cfg: &Config, printer: &dyn Printer, until: Option<i64>, stop_when_idle: bool) -> Result<(), inkwell_spool::Error> {
    let mut spool = Spool::open(&cfg.spool_dir)?;
    loop {
        if let Some(id) = until
            && spool.get(id)?.state.is_terminal()
        {
            return Ok(());
        }
        if inkwell_spool::paused(&cfg.spool_dir).is_some() {
            // Paused: nothing starts. A run that was to empty the queue ends here.
            if stop_when_idle && until.is_none() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        match spool.claim_next()? {
            Some(j) => {
                process(cfg, printer, &mut spool, &j)?;
            }
            None if stop_when_idle && until.is_none() => return Ok(()),
            None => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkwell_device::FakePrinter;
    use inkwell_ledm::http::{Method, Response};
    use inkwell_spool::{NewJob, State};
    use std::io::Read;
    use std::path::PathBuf;
    use std::time::Instant;

    const PPD: &str = "/usr/share/ppd/HP/hp-deskjet_2050_j510_series.ppd.gz";
    const HPCUPS: &str = "/usr/lib/cups/filter/hpcups";

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// Host-config-shaped test setup; None (with a message) where gs/hpcups/the PPD are missing.
    fn setup(filters: serde_json::Value) -> Option<(tempfile::TempDir, Config, FakePrinter)> {
        let gs_ok = std::process::Command::new("gs").arg("--version").output().is_ok();
        if !gs_ok || !Path::new(PPD).exists() || !Path::new(HPCUPS).exists() {
            eprintln!("skipped: gs, hpcups or the HPLIP PPD not installed");
            return None;
        }
        let base = root().join("target/test-tmp");
        std::fs::create_dir_all(&base).unwrap();
        let d = tempfile::tempdir_in(base).unwrap();
        let cfg: Config = serde_json::from_value(serde_json::json!({
            "ppd": PPD,
            "hpcups": HPCUPS,
            "defaults": { "PageSize": "A4", "OutputMode": "Best", "ColorModel": "KGray", "MediaType": "Plain" },
            "filters": filters,
            "spool_dir": d.path().join("spool"),
        }))
        .unwrap();
        cfg.check().unwrap();
        let printer = FakePrinter::from_fixtures(&root().join("tests/fixtures/deskjet2050")).unwrap();
        Some((d, cfg, printer))
    }

    fn submit(cfg: &Config) -> i64 {
        let mut s = Spool::open(&cfg.spool_dir).unwrap();
        let job = NewJob { user: "t".into(), title: "testpage".into(), options: vec![], copies: 1, attrs: Default::default() };
        s.submit(&job, &root().join("tests/data/testpage.pdf")).unwrap()
    }

    /// Cancels `id` through its own spool connection once the job is processing (as `inkwell
    /// cancel` from another process would), after `when` says so.
    /// Cancels the job once it is processing and `when` holds; the thread returns when it did.
    fn cancel_when(cfg: &Config, id: i64, when: impl Fn() -> bool + Send + 'static) -> std::thread::JoinHandle<Instant> {
        let dir = cfg.spool_dir.clone();
        std::thread::spawn(move || {
            let mut s = Spool::open(&dir).unwrap();
            let t = Instant::now();
            while !(s.get(id).unwrap().state == State::Processing && when()) {
                assert!(t.elapsed() < Duration::from_secs(120), "job never reached the cancel point");
                std::thread::sleep(Duration::from_millis(20));
            }
            s.cancel(id, "test").unwrap();
            Instant::now()
        })
    }

    #[test]
    fn queued_job_prints() {
        let Some((_d, cfg, printer)) = setup(serde_json::json!([])) else { return };
        let id = submit(&cfg);
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        let s = Spool::open(&cfg.spool_dir).unwrap();
        let j = s.get(id).unwrap();
        assert_eq!(j.state, State::Completed, "{:?}", j.message);
        assert_eq!(j.pages, Some(1));
        let printed = printer.printed.lock().unwrap();
        assert_eq!(printed.len(), 1);
        assert_eq!(j.bytes, Some(printed[0].len() as i64));
        assert!(printed[0].starts_with(b"\x1bE\x1b%-12345X@PJL"), "reset, then a PJL job");
        assert!(!s.document(id).exists());
    }

    #[test]
    fn a_paused_queue_starts_nothing() {
        let Some((_d, cfg, p)) = setup(serde_json::json!([])) else { return };
        let id = submit(&cfg);
        inkwell_spool::set_paused(&cfg.spool_dir, Some("admin")).unwrap();
        run_queue(&cfg, &p, None, true).unwrap();
        assert_eq!(Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap().state, State::Pending);
        inkwell_spool::set_paused(&cfg.spool_dir, None).unwrap();
        run_queue(&cfg, &p, None, true).unwrap();
        assert_eq!(Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap().state, State::Completed);
    }

    #[test]
    fn cancel_kills_a_running_filter() {
        let slow = serde_json::json!([{ "name": "slow", "command": ["sh", "-c", "sleep 600", "f"], "timeout_s": 900 }]);
        let Some((_d, cfg, printer)) = setup(slow) else { return };
        let id = submit(&cfg);
        // The render takes a few seconds; the filter starts after it.
        let spool_dir = cfg.spool_dir.clone();
        let canceller = cancel_when(&cfg, id, move || {
            std::fs::read_dir(&spool_dir).unwrap().flatten().any(|e| {
                e.file_name().to_string_lossy().starts_with("job-")
                    && std::fs::read_dir(e.path()).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("filter-0"))
            })
        });
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        // Timed from the cancel, with room: under the parallel suite the disk stalls for seconds
        // (big rasters), which slows the render and even the spool's SQLite; the filter takes 600 s.
        let canceled = canceller.join().unwrap();
        assert!(canceled.elapsed() < Duration::from_secs(120), "the 600 s filter was not killed");
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!((j.state, j.message.as_deref()), (State::Canceled, Some("canceled during filters")));
        assert!(printer.printed.lock().unwrap().is_empty(), "nothing reaches the printer");
    }

    /// The fake printer, but it takes a while to accept data.
    #[derive(Clone)]
    struct SlowPrinter {
        inner: FakePrinter,
        started: Arc<AtomicBool>,
    }
    use std::sync::Arc;
    impl Printer for SlowPrinter {
        fn device_id(&self) -> inkwell_device::Result<String> {
            self.inner.device_id()
        }
        fn ledm(&self, m: Method, p: &str, ct: Option<&str>, b: &[u8]) -> inkwell_device::Result<Response> {
            self.inner.ledm(m, p, ct, b)
        }
        fn print(&self, data: &mut dyn Read, _give_up: &dyn Fn() -> bool) -> inkwell_device::Result<u64> {
            self.started.store(true, Ordering::SeqCst);
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let r = loop {
                match data.read(&mut buf) {
                    Ok(0) => break Ok(got.len() as u64),
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                    Err(e) => break Err(e.into()),
                }
                std::thread::sleep(Duration::from_millis(100)); // ~380 KB page: ~10 s, room for a loaded test machine to cancel
            };
            self.inner.printed.lock().unwrap().push(got);
            r
        }
    }

    #[test]
    fn cancel_during_send_ends_the_printer_job() {
        let Some((_d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let printer = SlowPrinter { inner: fake, started: Default::default() };
        let id = submit(&cfg);
        let started = printer.started.clone();
        let canceller = cancel_when(&cfg, id, move || started.load(Ordering::SeqCst));
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        canceller.join().unwrap();
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!((j.state, j.message.as_deref()), (State::Canceled, Some("canceled during send")));
        let printed = printer.inner.printed.lock().unwrap();
        assert_eq!(printed.len(), 2, "partial data, then the end-of-job sequence");
        assert_eq!(printed[1], job::END_OF_JOB);
    }

    /// A printer out of paper: it takes nothing at all until it is fed (here: never), so only
    /// `give_up` can end a send.
    #[derive(Clone)]
    struct StalledPrinter {
        inner: FakePrinter,
        started: Arc<AtomicBool>,
    }
    impl Printer for StalledPrinter {
        fn device_id(&self) -> inkwell_device::Result<String> {
            self.inner.device_id()
        }
        fn ledm(&self, m: Method, p: &str, ct: Option<&str>, b: &[u8]) -> inkwell_device::Result<Response> {
            self.inner.ledm(m, p, ct, b)
        }
        fn print(&self, _data: &mut dyn Read, give_up: &dyn Fn() -> bool) -> inkwell_device::Result<u64> {
            self.started.store(true, Ordering::SeqCst);
            loop {
                if give_up() {
                    return Err(inkwell_device::DeviceError::PrintStopped);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// Out of paper (as the real printer reported it) for its first `empty_for` status reads.
    struct EmptyTrayPrinter {
        inner: FakePrinter,
        empty_for: usize,
        reads: std::sync::atomic::AtomicUsize,
    }
    impl Printer for EmptyTrayPrinter {
        fn device_id(&self) -> inkwell_device::Result<String> {
            self.inner.device_id()
        }
        fn ledm(&self, m: Method, p: &str, ct: Option<&str>, b: &[u8]) -> inkwell_device::Result<Response> {
            if p == inkwell_ledm::PATH_PRODUCT_STATUS && self.reads.fetch_add(1, Ordering::SeqCst) < self.empty_for {
                let raw = std::fs::read(root().join("tests/fixtures/deskjet2050/product-status-out-of-paper.http")).unwrap();
                return Ok(inkwell_ledm::http::ResponseParser::new().feed(&raw).unwrap().unwrap());
            }
            self.inner.ledm(m, p, ct, b)
        }
        fn print(&self, data: &mut dyn Read, give_up: &dyn Fn() -> bool) -> inkwell_device::Result<u64> {
            self.inner.print(data, give_up)
        }
    }

    #[test]
    fn a_job_waits_for_paper() {
        let Some((_d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let printer = EmptyTrayPrinter { inner: fake, empty_for: 2, reads: Default::default() };
        let id = submit(&cfg);
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!(j.state, State::Completed, "{:?}", j.message);
        assert_eq!(printer.reads.load(Ordering::SeqCst), 3, "two empty-tray reads, then ready");
        assert_eq!(printer.inner.printed.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_waiting_job_says_why() {
        let Some((_d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let printer = Arc::new(EmptyTrayPrinter { inner: fake, empty_for: usize::MAX, reads: Default::default() });
        let id = submit(&cfg);
        let dir = cfg.spool_dir.clone();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let s2 = seen.clone();
        let canceller = cancel_when(&cfg, id, move || {
            let p = Spool::open(&dir).unwrap().get(id).unwrap().progress;
            let waiting = p.as_deref().is_some_and(|p| p.starts_with("waiting for the printer"));
            if waiting {
                *s2.lock().unwrap() = p;
            }
            waiting
        });
        run_queue(&cfg, printer.as_ref(), Some(id), false).unwrap();
        canceller.join().unwrap();
        assert_eq!(seen.lock().unwrap().as_deref(), Some("waiting for the printer: out of paper: load paper in the tray"));
        // Progress is for running jobs only.
        assert_eq!(Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap().progress, None);
    }

    #[test]
    fn a_broken_document_is_the_documents_fault() {
        let Some((d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let bad = d.path().join("bad.pdf");
        std::fs::write(&bad, b"%PDF-1.4\nthis is not a pdf\n").unwrap();
        let id = Spool::open(&cfg.spool_dir)
            .unwrap()
            .submit(&NewJob { user: "t".into(), title: "bad".into(), options: vec![], copies: 1, attrs: Default::default() }, &bad)
            .unwrap();
        run_queue(&cfg, &fake, Some(id), false).unwrap();
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!((j.state, j.reason.as_deref()), (State::Aborted, Some("document-unprintable-error")), "{:?}", j.message);
    }

    #[test]
    fn cancel_while_waiting_for_paper() {
        let Some((_d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let printer = Arc::new(EmptyTrayPrinter { inner: fake, empty_for: usize::MAX, reads: Default::default() });
        let id = submit(&cfg);
        let p = printer.clone();
        let canceller = cancel_when(&cfg, id, move || p.reads.load(Ordering::SeqCst) > 0);
        run_queue(&cfg, printer.as_ref(), Some(id), false).unwrap();
        canceller.join().unwrap();
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!((j.state, j.message.as_deref()), (State::Canceled, Some("canceled during waiting for the printer")));
        assert!(printer.inner.printed.lock().unwrap().is_empty());
    }

    #[test]
    fn cancel_while_the_printer_is_stalled() {
        let Some((_d, cfg, fake)) = setup(serde_json::json!([])) else { return };
        let printer = StalledPrinter { inner: fake, started: Default::default() };
        let id = submit(&cfg);
        let started = printer.started.clone();
        let canceller = cancel_when(&cfg, id, move || started.load(Ordering::SeqCst));
        let t = Instant::now();
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        canceller.join().unwrap();
        let j = Spool::open(&cfg.spool_dir).unwrap().get(id).unwrap();
        assert_eq!((j.state, j.message.as_deref()), (State::Canceled, Some("canceled during send")));
        // Rendering takes its time; the stalled end-of-job gets 20 s; nothing waits for minutes.
        assert!(t.elapsed() < Duration::from_secs(90), "took {:?}", t.elapsed());
    }

    /// Client formats other than PDF take the same road: PWG raster (as gs writes it for a client)
    /// and JPEG both complete, and the printer data has ink on the page.
    #[test]
    fn pwg_and_jpeg_jobs_print() {
        let Some((d, cfg, printer)) = setup(serde_json::json!([])) else { return };
        let pwg = d.path().join("page.pwg");
        let ok = std::process::Command::new("gs")
            .args([
                "-q",
                "-dSAFER",
                "-dBATCH",
                "-dNOPAUSE",
                "-sDEVICE=pwgraster",
                "-r300",
                "-dcupsColorSpace=18",
                "-dcupsBitsPerColor=8",
                "-sPAPERSIZE=a4",
                "-dFIXEDMEDIA",
            ])
            .arg(format!("-sOutputFile={}", pwg.display()))
            .arg(root().join("tests/data/testpage.pdf"))
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let jpg = root().join("../inkwell-src/cups/examples/color.jpg");
        let mut docs = vec![("pwg", pwg)];
        if jpg.exists() {
            docs.push(("jpeg", jpg));
        }
        let mut s = Spool::open(&cfg.spool_dir).unwrap();
        for (name, doc) in &docs {
            let id = s.submit(&NewJob { user: "t".into(), title: name.to_string(), options: vec![], copies: 1, attrs: Default::default() }, doc).unwrap();
            run_queue(&cfg, &printer, Some(id), false).unwrap();
            let j = s.get(id).unwrap();
            assert_eq!(j.state, State::Completed, "{name}: {:?}", j.message);
            let data = printer.printed.lock().unwrap().last().unwrap().clone();
            let decoded = inkwell_pcl::decode(&data).unwrap();
            assert_eq!(decoded.pages.len(), 1, "{name}");
            let ink = decoded.pages[0].gray().iter().filter(|&&g| g < 128).count();
            assert!(ink > 50_000, "{name}: only {ink} dark pixels reached the printer data");
        }
    }

    /// IPP page-ranges reach both paths: Ghostscript for PDF, placement for PWG raster.
    #[test]
    fn page_ranges_are_honoured() {
        let Some((d, cfg, printer)) = setup(serde_json::json!([])) else { return };
        let pdf = root().join("../inkwell-src/cups/examples/testfile.pdf");
        if !pdf.exists() {
            eprintln!("skipped: {} missing", pdf.display());
            return;
        }
        let pwg = d.path().join("two.pwg");
        assert!(
            std::process::Command::new("gs")
                .args([
                    "-q",
                    "-dSAFER",
                    "-dBATCH",
                    "-dNOPAUSE",
                    "-sDEVICE=pwgraster",
                    "-r150",
                    "-dcupsColorSpace=18",
                    "-dcupsBitsPerColor=8",
                    "-dFirstPage=1",
                    "-dLastPage=2"
                ])
                .arg(format!("-sOutputFile={}", pwg.display()))
                .arg(&pdf)
                .status()
                .unwrap()
                .success()
        );
        let mut s = Spool::open(&cfg.spool_dir).unwrap();
        for (doc, want) in [(&pdf, 3), (&pwg, 1)] {
            let mut attrs = serde_json::Map::new();
            attrs.insert("page-ranges".into(), "2-3,5".into());
            let id = s.submit(&NewJob { user: "t".into(), title: "ranges".into(), options: vec![], copies: 1, attrs }, doc).unwrap();
            run_queue(&cfg, &printer, Some(id), false).unwrap();
            let j = s.get(id).unwrap();
            assert_eq!((j.state, j.pages), (State::Completed, Some(want)), "{}: {:?}", doc.display(), j.message);
            let data = printer.printed.lock().unwrap().last().unwrap().clone();
            assert_eq!(inkwell_pcl::decode(&data).unwrap().pages.len(), want as usize);
        }
    }

    /// Two-sided by hand: the fronts go out, the job waits (held, IPP processing-stopped) until
    /// released, then the backs: page 2 turned for short-edge, and a blank back for sheet 2.
    #[test]
    fn manual_two_sided_waits_for_the_flip() {
        let Some((_d, mut cfg, printer)) = setup(serde_json::json!([])) else { return };
        let pdf = root().join("../inkwell-src/cups/examples/testfile.pdf");
        if !pdf.exists() {
            eprintln!("skipped: {} missing", pdf.display());
            return;
        }
        cfg.manual_duplex = Some(Default::default());
        let mut s = Spool::open(&cfg.spool_dir).unwrap();
        let mut attrs = serde_json::Map::new();
        attrs.insert("page-ranges".into(), "1-3".into());
        attrs.insert("sides".into(), "two-sided-short-edge".into());
        let id = s.submit(&NewJob { user: "t".into(), title: "duplex".into(), options: vec![], copies: 1, attrs }, &pdf).unwrap();
        let printed = printer.printed.clone();
        let dir = cfg.spool_dir.clone();
        let flipper = std::thread::spawn(move || {
            let s = Spool::open(&dir).unwrap();
            let t = Instant::now();
            while s.get(id).unwrap().held.is_none() {
                assert!(t.elapsed() < Duration::from_secs(120), "never held");
                std::thread::sleep(Duration::from_millis(50));
            }
            let fronts = printed.lock().unwrap().clone();
            assert_eq!(fronts.len(), 1, "only the fronts before the flip");
            assert_eq!(inkwell_pcl::decode(&fronts[0]).unwrap().pages.len(), 2);
            assert!(s.release(id).unwrap());
        });
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        flipper.join().unwrap();
        let j = s.get(id).unwrap();
        assert_eq!((j.state, j.pages, j.held), (State::Completed, Some(3), None), "{:?}", j.message);
        let all = printer.printed.lock().unwrap().clone();
        assert_eq!(all.len(), 2);
        assert_eq!(inkwell_pcl::decode(&all[1]).unwrap().pages.len(), 2, "page 2 and a blank back");
    }

    #[test]
    fn cancel_while_held() {
        let Some((_d, mut cfg, printer)) = setup(serde_json::json!([])) else { return };
        let pdf = root().join("../inkwell-src/cups/examples/testfile.pdf");
        if !pdf.exists() {
            return;
        }
        cfg.manual_duplex = Some(Default::default());
        let mut s = Spool::open(&cfg.spool_dir).unwrap();
        let mut attrs = serde_json::Map::new();
        attrs.insert("page-ranges".into(), "1-2".into());
        attrs.insert("sides".into(), "two-sided-long-edge".into());
        let id = s.submit(&NewJob { user: "t".into(), title: "duplex".into(), options: vec![], copies: 1, attrs }, &pdf).unwrap();
        let dir = cfg.spool_dir.clone();
        let c = cancel_when(&cfg, id, move || Spool::open(&dir).unwrap().get(id).unwrap().held.is_some());
        run_queue(&cfg, &printer, Some(id), false).unwrap();
        c.join().unwrap();
        assert_eq!(s.get(id).unwrap().state, State::Canceled);
        assert_eq!(printer.printed.lock().unwrap().len(), 1, "the backs never went out");
    }
}

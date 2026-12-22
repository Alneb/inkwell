//! inkwell: print and scan server for HP USB printers.

mod config;
mod job;
mod send;
mod serve;
mod spa;
mod web;
mod web_admin;
mod web_device;
mod web_docs;
mod web_draft;
mod web_notes;
mod web_pdf;
mod web_scan;
mod worker;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use inkwell_device::{FakePrinter, Printer, UsbPrinter, UsbSelector};
use inkwell_pipeline::driver::JobInfo;
use inkwell_pipeline::sheets::Sides;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Host configuration (JSON).
    #[arg(long, global = true, default_value = "/etc/inkwell/config.json")]
    config: PathBuf,
    /// Use recorded replies from this directory instead of the USB printer.
    #[arg(long, global = true)]
    fake: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Printer status and supplies (LEDM).
    Status,
    /// The printer's IEEE 1284 device ID.
    DeviceId,
    /// One raw LEDM request (for debugging): prints the reply's status line, headers and body.
    Ledm {
        /// GET, POST, PUT or DELETE.
        method: String,
        path: String,
        /// Request body (sent as text/xml).
        #[arg(long)]
        body: Option<PathBuf>,
    },
    /// One platen scan straight from the device to a file, logging how the page arrives (debugging;
    /// stop `serve` first, or its status polls compete for the device).
    Scan {
        out: PathBuf,
        #[arg(long, default_value_t = 300)]
        resolution: u32,
        /// color or gray.
        #[arg(long, default_value = "color")]
        color: String,
        /// jpeg or raw (raw: lines of 8-bit samples, as the device sends them).
        #[arg(long, default_value = "jpeg")]
        format: String,
        /// x,y,width,height in 1/300 inch (default: the whole platen, 2550x3508).
        #[arg(long)]
        region: Option<String>,
        /// JPEG CompressionQFactor as LEDM takes it (lower = better; HPLIP sends 15).
        #[arg(long, default_value_t = 15)]
        q: u32,
    },
    /// Check the configuration (PPD, defaults, filters) and exit.
    CheckConfig,
    /// Queue a PDF and wait until it has printed (or run it straight to a file with --pcl-out).
    Print {
        file: PathBuf,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value_t = 1)]
        copies: u32,
        /// PPD option over the defaults, e.g. -o OutputMode=Normal (repeatable).
        #[arg(short = 'o', value_parser = parse_kv)]
        option: Vec<(String, String)>,
        /// Write the printer data to this file instead of printing (bypasses the queue).
        #[arg(long)]
        pcl_out: Option<PathBuf>,
        /// Queue it and return; a running `inkwell work` prints it.
        #[arg(long, conflicts_with = "pcl_out")]
        no_wait: bool,
        /// one-sided, two-sided-long-edge or two-sided-short-edge (by hand: the job waits for
        /// `inkwell release` after side one).
        #[arg(long, default_value = "one-sided", value_parser = parse_sides)]
        sides: String,
        /// Pages per sheet: 2, 4, 6, 9 or 16.
        #[arg(long, value_parser = parse_number_up)]
        number_up: Option<u32>,
        /// A booklet: folding order, two pages per side, two-sided on the short edge.
        #[arg(long, conflicts_with = "number_up")]
        booklet: bool,
    },
    /// ID or passport copy: the front and the back of a card at true size on one sheet. Scans the
    /// glass twice (turn the card over when asked; stop `serve` first), or takes both sides as
    /// images already cut to the card (--front, --back: PNM or JPEG).
    CopyId {
        #[arg(long, requires = "back")]
        front: Option<PathBuf>,
        #[arg(long, requires = "front")]
        back: Option<PathBuf>,
        /// Scan resolution, or the resolution of the --front/--back images.
        #[arg(long, default_value_t = 300)]
        dpi: u32,
        /// color or gray.
        #[arg(long, default_value = "color")]
        color: String,
        #[arg(long, default_value_t = 1)]
        copies: u32,
        /// PPD option over the defaults (repeatable).
        #[arg(short = 'o', value_parser = parse_kv)]
        option: Vec<(String, String)>,
        /// Write the composed sheet (CUPS raster) here instead of printing.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// List jobs, newest first.
    Jobs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Cancel a job: a pending one never starts; a processing one stops at once.
    Cancel { id: i64 },
    /// Let a job that waits for a person go on (e.g. after turning the stack over for side two).
    Release { id: i64 },
    /// Decode printer data (as `print --pcl-out` writes it) into one image per page: what would
    /// reach the paper. Writes PREFIX-N.pgm (or .ppm with --color) and prints the job's setup.
    DecodePcl {
        file: PathBuf,
        prefix: PathBuf,
        #[arg(long)]
        color: bool,
    },
    /// Run the IPP printer, the queue worker and the status poller (needs the config's ipp section).
    Serve {
        /// Write the Avahi service file (as `avahi-service` prints it) here at start, for the
        /// host's avahi-daemon (a container has no mDNS of its own).
        #[arg(long, requires = "admin_url")]
        avahi_file: Option<PathBuf>,
        /// The status page URL it advertises, e.g. http://printer.lan:8631/
        #[arg(long)]
        admin_url: Option<String>,
    },
    /// Print the Avahi service file that advertises the IPP printer (DNS-SD).
    AvahiService {
        /// The status page URL to advertise (adminurl), e.g. http://printer.lan:8631/
        #[arg(long)]
        admin_url: String,
    },
    /// Work the queue: print pending jobs one at a time.
    Work {
        /// Stop when the queue is empty instead of waiting for more.
        #[arg(long)]
        once: bool,
    },
}

fn fmt_time(t: Option<i64>) -> String {
    t.map(|t| t.to_string()).unwrap_or_else(|| "-".into())
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| format!("expected KEY=VALUE, got {s:?}"))
}

fn parse_number_up(s: &str) -> Result<u32, String> {
    s.parse::<u32>().ok().filter(|n| inkwell_pipeline::impose::NUMBER_UP.contains(n)).ok_or_else(|| format!("expected 1, 2, 4, 6, 9 or 16, got {s:?}"))
}

fn parse_sides(s: &str) -> Result<String, String> {
    Sides::from_ipp(s).map(|_| s.to_string()).ok_or_else(|| format!("expected one-sided, two-sided-long-edge or two-sided-short-edge, got {s:?}"))
}

/// The job attributes that carry `sides` (as IPP stores it), when two-sided.
fn sides_attr(sides: &str, number_up: Option<u32>, booklet: bool) -> serde_json::Map<String, serde_json::Value> {
    let mut m = serde_json::Map::new();
    if booklet {
        m.insert("imposition-template".into(), "booklet".into());
        m.insert("sides".into(), "two-sided-short-edge".into());
    } else if sides != "one-sided" {
        m.insert("sides".into(), sides.into());
    }
    if let Some(n) = number_up.filter(|&n| n > 1) {
        m.insert("number-up".into(), n.into());
    }
    m
}

fn printer(cli: &Cli, usb: UsbSelector) -> Result<Box<dyn Printer>, String> {
    Ok(match &cli.fake {
        Some(dir) => Box::new(FakePrinter::from_fixtures(dir).map_err(|e| format!("{}: {e}", dir.display()))?),
        None => Box::new(UsbPrinter::new(usb)),
    })
}

/// Queues a file and, unless `no_wait`, prints the queue up to it and reports how it ended.
fn queue(cli: &Cli, cfg: &config::Config, job: &inkwell_spool::NewJob, file: &std::path::Path, no_wait: bool) -> Result<(), String> {
    let mut spool = inkwell_spool::Spool::open(&cfg.spool_dir).map_err(|e| e.to_string())?;
    let id = spool.submit(job, file).map_err(|e| e.to_string())?;
    println!("job {id} queued");
    if no_wait {
        return Ok(());
    }
    let p = printer(cli, cfg.usb())?;
    worker::run_queue(cfg, p.as_ref(), Some(id), false).map_err(|e| e.to_string())?;
    let j = spool.get(id).map_err(|e| e.to_string())?;
    println!("job {id}: {}{}", j.state, j.message.map(|m| format!(" ({m})")).unwrap_or_default());
    if j.state == inkwell_spool::State::Completed { Ok(()) } else { Err(format!("job {id} {}", j.state)) }
}

/// Collects a whole scan.
#[derive(Default)]
struct Collect {
    frame: Option<inkwell_scan::Frame>,
    data: Vec<u8>,
}

impl inkwell_scan::Sink for Collect {
    fn frame(&mut self, frame: inkwell_scan::Frame) {
        self.frame = Some(frame);
    }
    fn lines(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
    }
}

/// Asks for the card, scans the whole glass and cuts the card out (smart edges).
fn scan_card(scanner: &inkwell_scan::Scanner, dpi: u32, gray: bool, ask: &str) -> Result<(inkwell_scan::Frame, Vec<u8>), String> {
    eprintln!("{ask}");
    std::io::stdin().read_line(&mut String::new()).map_err(|e| e.to_string())?;
    let s = inkwell_scan::Settings {
        color: if gray { inkwell_ledm::ScanColor::Gray8 } else { inkwell_ledm::ScanColor::Color8 },
        resolution: dpi,
        region: (0, 0, 2550, 3508),
        transfer: inkwell_scan::Transfer::Raw,
        cleanup: inkwell_scan::Cleanup::DOCUMENT,
    };
    let whole = inkwell_scan::Frame::expected(&scanner.check(&s).map_err(|e| e.to_string())?);
    eprintln!("scanning…");
    let mut c = Collect::default();
    let frame = scanner.scan(&s, &|| false, &mut c).map_err(|e| e.to_string())?;
    if frame == whole {
        return Err("no card found on the glass (the scan came out as a whole page); is the card on the glass and the lid closed?".into());
    }
    Ok((frame, c.data))
}

/// A side given as an image: PNM (P5/P6) or JPEG, 8 bits.
fn load_image(path: &std::path::Path, gray: bool) -> Result<(inkwell_scan::Frame, Vec<u8>), String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (frame, data) = if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        inkwell_scan::decode_jpeg(&b, if gray { 1 } else { 3 }).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        read_pnm(&b).ok_or_else(|| format!("{}: not an 8-bit PNM (P5/P6) or JPEG", path.display()))?
    };
    Ok((frame, data))
}

fn read_pnm(b: &[u8]) -> Option<(inkwell_scan::Frame, Vec<u8>)> {
    let channels = match b.get(..2)? {
        b"P5" => 1,
        b"P6" => 3,
        _ => return None,
    };
    let mut fields = Vec::new();
    let mut i = 2;
    while fields.len() < 3 {
        while b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        if b[i] == b'#' {
            while *b.get(i)? != b'\n' {
                i += 1;
            }
            continue;
        }
        let s = i;
        while !b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(&b[s..i]).ok()?.parse::<u32>().ok()?);
    }
    let [w, h, max] = fields[..] else { return None };
    let n = w as usize * h as usize * channels;
    let data = b.get(i + 1..i + 1 + n)?;
    (max == 255).then(|| (inkwell_scan::Frame { width: w, height: h, channels: channels as u8 }, data.to_vec()))
}

pub(crate) fn write_raster(path: &std::path::Path, page: &inkwell_raster::Page) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut w = inkwell_raster::Writer::new(std::io::BufWriter::new(f), *b"3SaR").map_err(|e| e.to_string())?;
    w.write_page(page).map_err(|e| e.to_string())?;
    std::io::Write::flush(&mut w.into_inner()).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(cli: &Cli) -> Result<(), String> {
    match &cli.cmd {
        Cmd::Status => {
            let p = printer(cli, UsbSelector::default())?;
            let s = inkwell_device::read_status(p.as_ref()).map_err(|e| e.to_string())?;
            println!("ready: {}", s.status.is_ready());
            println!("status: {:?}", s.status.categories);
            for a in &s.status.alerts {
                println!("alert: {} ({}){}", a.id, a.severity, a.marker_color.as_ref().map(|c| format!(", {c}")).unwrap_or_default());
            }
            for c in &s.consumables {
                let pct = c.percent_remaining.map(|p| format!("{p} %")).unwrap_or_else(|| "-".into());
                println!("cartridge {}: {:?}, {}, brand {}", c.label, c.state, pct, c.brand.as_deref().unwrap_or("?"));
            }
            Ok(())
        }
        Cmd::DeviceId => {
            println!("{}", printer(cli, UsbSelector::default())?.device_id().map_err(|e| e.to_string())?);
            Ok(())
        }
        Cmd::Ledm { method, path, body } => {
            use inkwell_ledm::http::Method;
            let m = match method.to_ascii_uppercase().as_str() {
                "GET" => Method::Get,
                "POST" => Method::Post,
                "PUT" => Method::Put,
                "DELETE" => Method::Delete,
                other => return Err(format!("unknown method {other}")),
            };
            let data = match body {
                Some(f) => std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?,
                None => Vec::new(),
            };
            let ct = body.as_ref().map(|_| "text/xml");
            let r = printer(cli, UsbSelector::default())?.ledm(m, path, ct, &data).map_err(|e| e.to_string())?;
            println!("{} {}", r.status, r.reason);
            for (k, v) in &r.headers {
                println!("{k}: {v}");
            }
            println!();
            println!("{}", String::from_utf8_lossy(&r.body));
            Ok(())
        }
        Cmd::Scan { out, resolution, color, format, region, q } => {
            use inkwell_ledm::scan::{Format, ScanSettings};
            let color = match color.as_str() {
                "color" => inkwell_ledm::ScanColor::Color8,
                "gray" => inkwell_ledm::ScanColor::Gray8,
                other => return Err(format!("unknown colour {other}")),
            };
            let format = match format.as_str() {
                "jpeg" => Format::Jpeg,
                "raw" => Format::Raw,
                other => return Err(format!("unknown format {other}")),
            };
            let region = match region {
                Some(r) => {
                    let v: Vec<u32> = r.split(',').map(|x| x.trim().parse().map_err(|_| format!("bad region {r}"))).collect::<Result<_, _>>()?;
                    let [x, y, w, h] = v[..] else { return Err(format!("bad region {r}")) };
                    (x, y, w, h)
                }
                None => (0, 0, 2550, 3508),
            };
            let settings = ScanSettings { resolution: *resolution, color, format, region, q_factor: *q, brightness: 1000, contrast: 1000 };
            let p = printer(cli, UsbSelector::default())?;
            let t = std::time::Instant::now();
            let mut file = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?);
            let mut n = 0u64;
            let mut last = 0.0f32;
            let mut err = None;
            let total = inkwell_device::scan_stream(
                p.as_ref(),
                &settings,
                std::time::Duration::from_secs(180),
                &|| false,
                &mut |st| eprintln!("{:6.2} s  ready: {:?} {:?}", t.elapsed().as_secs_f32(), st.image_size, st.binary_url),
                &mut |b| {
                    n += b.len() as u64;
                    let now = t.elapsed().as_secs_f32();
                    if now - last >= 1.0 {
                        last = now;
                        eprintln!("{now:6.2} s  {n} bytes");
                    }
                    if let Err(e) = std::io::Write::write_all(&mut file, b) {
                        err.get_or_insert(e);
                    }
                },
            )
            .map_err(|e| e.to_string())?;
            if let Some(e) = err {
                return Err(format!("{}: {e}", out.display()));
            }
            std::io::Write::flush(&mut file).map_err(|e| e.to_string())?;
            eprintln!("{:6.2} s  done: {total} bytes", t.elapsed().as_secs_f32());
            Ok(())
        }
        Cmd::CheckConfig => {
            config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            println!("{}: ok", cli.config.display());
            Ok(())
        }
        Cmd::Print { file, title, copies, option, pcl_out, no_wait, sides, number_up, booklet } => {
            let attrs = sides_attr(sides, *number_up, *booklet);
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let user = std::env::var("USER").unwrap_or_else(|_| "inkwell".into());
            let title = title.clone().unwrap_or_else(|| file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            if let Some(out) = pcl_out {
                let p = printer(cli, cfg.usb())?;
                let info = JobInfo { id: 0, user, title };
                let req = job::JobRequest {
                    info,
                    input: file,
                    overrides: option.clone(),
                    copies: *copies,
                    pcl_out: Some(out),
                    cancel: Default::default(),
                    pages: None,
                    scaling: None,
                    progress: None,
                    sides: attrs.get("sides").and_then(|v| v.as_str()).and_then(Sides::from_ipp).unwrap_or(Sides::One),
                    hold: None,
                    impose: job::imposition_of(&attrs),
                    filters: true,
                };
                let r = job::run(&cfg, p.as_ref(), &req).map_err(|e| e.to_string())?;
                println!(
                    "{} page(s), {} bytes, {:.1} s; filters: {:?}; driver states: {:?}",
                    r.pages,
                    r.bytes,
                    r.elapsed.as_secs_f32(),
                    r.filters,
                    r.driver.states
                );
                return Ok(());
            }
            queue(cli, &cfg, &inkwell_spool::NewJob { user, title, options: option.clone(), copies: *copies, attrs }, file, *no_wait)
        }
        Cmd::CopyId { front, back, dpi, color, copies, option, out } => {
            let gray = match color.as_str() {
                "color" => false,
                "gray" => true,
                other => return Err(format!("unknown colour {other}")),
            };
            let sides = match (front, back) {
                (Some(f), Some(b)) => [load_image(f, gray)?, load_image(b, gray)?],
                _ => {
                    let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
                    let device: std::sync::Arc<dyn Printer> = printer(cli, cfg.usb())?.into();
                    let caps = device
                        .ledm_get(inkwell_ledm::PATH_SCAN_CAPS)
                        .map_err(|e| e.to_string())
                        .and_then(|r| inkwell_ledm::ScanCaps::parse(&r.text()).map_err(|e| e.to_string()))
                        .map_err(|e| format!("scan capabilities: {e}"))?;
                    let scanner = inkwell_scan::Scanner::new(device, caps);
                    let front = scan_card(&scanner, *dpi, gray, "Put the card on the glass, front side down, and press Enter.")?;
                    let back = scan_card(&scanner, *dpi, gray, "Turn the card over (back side down) and press Enter.")?;
                    [front, back]
                }
            };
            let [front, back] = sides.each_ref().map(|(f, d)| inkwell_pipeline::copies::Image {
                width: f.width as usize,
                height: f.height as usize,
                channels: f.channels as usize,
                dpi: *dpi as f64,
                data: d,
            });
            let (page, placed) = inkwell_pipeline::copies::id_sheet(&front, &back, &inkwell_pipeline::copies::Media::a4(300)).map_err(|e| e.to_string())?;
            for (name, p) in ["front", "back"].iter().zip(placed) {
                let [_, _, w, h] = p.mm;
                let note = if p.scale < 1.0 { format!(" (shrunk to {:.0} % to fit half the sheet)", p.scale * 100.0) } else { " (true size)".into() };
                eprintln!("{name}: {w:.1} x {h:.1} mm{note}");
            }
            let path = match out {
                Some(o) => o.clone(),
                None => {
                    let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
                    std::fs::create_dir_all(&cfg.spool_dir).map_err(|e| e.to_string())?;
                    cfg.spool_dir.join(format!("copy-id-{}.ras", std::process::id()))
                }
            };
            write_raster(&path, &page)?;
            if out.is_none() {
                let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
                let user = std::env::var("USER").unwrap_or_else(|_| "inkwell".into());
                let job = inkwell_spool::NewJob { user, title: "ID copy".into(), options: option.clone(), copies: *copies, attrs: Default::default() };
                let r = queue(cli, &cfg, &job, &path, false);
                let _ = std::fs::remove_file(&path);
                return r;
            }
            println!("sheet written to {}", path.display());
            Ok(())
        }
        Cmd::Jobs { limit, json } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let jobs = inkwell_spool::Spool::open(&cfg.spool_dir).and_then(|s| s.list(*limit)).map_err(|e| e.to_string())?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&jobs).map_err(|e| e.to_string())?);
                return Ok(());
            }
            for j in jobs {
                println!(
                    "{:>5}  {:<10}  {:<12}  {:<30}  created {}  finished {}  pages {}  {}",
                    j.id,
                    j.state.to_string() + if j.cancel_requested && !j.state.is_terminal() { "*" } else { "" },
                    j.user,
                    j.title,
                    j.created,
                    fmt_time(j.finished),
                    j.pages.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
                    j.held.map(|h| format!("WAITING: {h} (inkwell release {})", j.id)).or(j.message).unwrap_or_default()
                );
            }
            Ok(())
        }
        Cmd::Cancel { id } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let mut spool = inkwell_spool::Spool::open(&cfg.spool_dir).map_err(|e| e.to_string())?;
            let user = std::env::var("USER").unwrap_or_else(|_| "?".into());
            match spool.cancel(*id, &format!("canceled by {user}")).map_err(|e| e.to_string())? {
                inkwell_spool::CancelResult::Canceled => println!("job {id} canceled"),
                inkwell_spool::CancelResult::Requested => println!("job {id}: cancel sent to the worker"),
                inkwell_spool::CancelResult::AlreadyEnded(s) => println!("job {id} had already ended: {s}"),
            }
            Ok(())
        }
        Cmd::Release { id } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let spool = inkwell_spool::Spool::open(&cfg.spool_dir).map_err(|e| e.to_string())?;
            if spool.release(*id).map_err(|e| e.to_string())? {
                println!("job {id} released");
                Ok(())
            } else {
                Err(format!("job {id} is not waiting for anyone"))
            }
        }
        Cmd::DecodePcl { file, prefix, color } => {
            let data = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
            let job = inkwell_pcl::decode(&data).map_err(|e| e.to_string())?;
            for l in &job.pjl {
                println!("{l}");
            }
            for (c, v, d) in &job.commands {
                println!("ESC{c} {v}{}", if d.is_empty() { String::new() } else { format!(" {d:02x?}") });
            }
            for (n, p) in job.pages.iter().enumerate() {
                let out = PathBuf::from(format!("{}-{}.{}", prefix.display(), n + 1, if *color { "ppm" } else { "pgm" }));
                let mut w = std::io::BufWriter::new(std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?);
                if *color { p.write_ppm(&mut w) } else { p.write_pgm(&mut w) }.map_err(|e| e.to_string())?;
                let ink = p.gray().iter().map(|&g| 255 - g as u64).sum::<u64>() as f64 / (p.width * p.height).max(1) as f64 / 255.0;
                println!(
                    "page {}: {}x{} px at {:?} dpi, ink {:.2} % of the sent area -> {}",
                    n + 1,
                    p.width,
                    p.height,
                    p.resolution,
                    ink * 100.0,
                    out.display()
                );
            }
            Ok(())
        }
        Cmd::Serve { avahi_file, admin_url } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let device: std::sync::Arc<dyn Printer> = match &cli.fake {
                Some(dir) => std::sync::Arc::new(FakePrinter::from_fixtures(dir).map_err(|e| format!("{}: {e}", dir.display()))?),
                None => std::sync::Arc::new(UsbPrinter::new(cfg.usb())),
            };
            let avahi = avahi_file.clone().zip(admin_url.clone());
            serve::run(cfg, device, avahi)
        }
        Cmd::AvahiService { admin_url } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let ipp = cfg.ipp.as_ref().ok_or("the config has no ipp section")?;
            let ppd = inkwell_ppd::Ppd::open(&cfg.ppd).map_err(|e| e.to_string())?;
            let id = printer(cli, cfg.usb())?.device_id().unwrap_or_default();
            let mut st = inkwell_ipp::Static::new(&ppd, &id, ipp.uuid.as_deref(), cfg.defaults.clone())?;
            st.two_sided = cfg.manual_duplex.is_some();
            print!("{}", inkwell_ipp::dnssd::avahi_service(ipp, &st, admin_url, true));
            Ok(())
        }
        Cmd::Work { once } => {
            let cfg = config::Config::load(&cli.config).map_err(|e| e.to_string())?;
            let p = printer(cli, cfg.usb())?;
            worker::run_queue(&cfg, p.as_ref(), None, *once).map_err(|e| e.to_string())
        }
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        // Colours only on a terminal: a container's log and the journal would keep the escapes.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    let cli = Cli::parse();
    if !matches!(cli.cmd, Cmd::Serve { .. }) {
        // A command-line tool piped into `head` should just stop, as other Unix tools do; Rust
        // ignores SIGPIPE, which turns the closed pipe into a panic in println!. (The server
        // keeps ignoring it: a client that hangs up is an error to handle, not a reason to exit.)
        // SAFETY: restoring the default disposition of a signal, before any thread is started.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("inkwell: {e}");
            ExitCode::FAILURE
        }
    }
}

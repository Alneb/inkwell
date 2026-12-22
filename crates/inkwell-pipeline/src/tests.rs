//! End-to-end on this machine's tools: the test page through render → choke → hpcups.
//! Skipped (with a message) where gs, hpcups or the HPLIP PPD are not installed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::driver::{Driver, Hpcups, JobInfo};
use crate::filter::{self, FilterOutcome, FilterSpec};
use crate::render::{Ghostscript, Scaling};

const PPD: &str = "/usr/share/ppd/HP/hp-deskjet_2050_j510_series.ppd.gz";
const HPCUPS: &str = "/usr/lib/cups/filter/hpcups";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn have(tools: &[&str]) -> bool {
    let missing: Vec<_> = tools.iter().filter(|t| which(t).is_none()).collect();
    if !missing.is_empty() {
        eprintln!("skipped: missing {missing:?}");
    }
    missing.is_empty()
}

fn which(t: &str) -> Option<PathBuf> {
    if t.starts_with('/') {
        return Path::new(t).exists().then(|| t.into());
    }
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(t)).find(|c| c.exists()))
}

const BEST_A4_KGRAY: [(&str, &str); 5] = [("PageSize", "A4"), ("OutputMode", "Best"), ("ColorModel", "KGray"), ("MediaType", "Plain"), ("InputSlot", "Auto")];

#[test]
fn testpage_to_pcl() {
    if !have(&["gs", PPD, HPCUPS]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let ras = d.path().join("page.ras");
    let pages = Ghostscript::default().render(&ppd, &BEST_A4_KGRAY, Scaling::Fit, &root().join("tests/data/testpage.pdf"), &ras).unwrap();
    assert_eq!(pages, 1);

    let f = std::fs::File::open(&ras).unwrap();
    let mut r = inkwell_raster::Reader::new(std::io::BufReader::new(f)).unwrap();
    let h = r.skip_page().unwrap().unwrap();
    assert_eq!(h.resolution(), (600, 600));
    assert_eq!(h.row_step(), 2, "KGray: black only");
    assert_eq!(h.page_size_name(), "A4");

    // Identity filter in the chain (python's choke is covered in filter.rs; keep this test fast).
    let identity = FilterSpec {
        name: "identity".into(),
        command: vec!["sh".into(), "-c".into(), "cat".into(), "f".into()],
        enabled: true,
        params: Default::default(),
        timeout_s: 30,
    };
    let (filtered, outcomes) = filter::run_chain(&[identity], &ras, d.path(), None);
    assert_eq!(outcomes[0].1, FilterOutcome::Applied { pages: 1 });

    let pcl = d.path().join("page.pcl");
    let hp = Hpcups { program: HPCUPS.into(), ppd: PPD.into(), timeout: Duration::from_secs(120), cancel: None };
    let job = JobInfo { id: 1, user: "test".into(), title: "testpage".into() };
    let report = hp.convert(&job, &BEST_A4_KGRAY, &filtered, &pcl).unwrap();
    assert_eq!(report.pages, 1);
    let b = std::fs::read(&pcl).unwrap();
    let find = |n: &[u8]| b.windows(n.len()).position(|w| w == n);
    // Configure raster data: 600x600, Mode 10 .
    let crd = find(b"\x1b*g12W").expect("CRD");
    assert_eq!(&b[crd + 6..crd + 18], &[0x06, 0x07, 0x00, 0x01, 0x02, 0x58, 0x02, 0x58, 0x0a, 0x01, 0x20, 0x01]);
    assert!(find(b"\x1b*o5W\x0b\x01\x00\x00\x02").is_some(), "K-only grey mode");
    assert!(b.starts_with(b"\x1bE\x1b%-12345X") && b.ends_with(b"\x1bE\x1b%-12345X"), "job framing");
}

#[test]
fn unknown_choice_fails_before_running_anything() {
    if !have(&[PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let err =
        Ghostscript::default().argv(&ppd, &[("PageSize", "A4"), ("OutputMode", "Bestest")], Scaling::Fit, Path::new("x.pdf"), Path::new("y.ras")).unwrap_err();
    assert!(err.to_string().contains("no choice Bestest"), "{err}");
}

#[test]
fn garbage_input_is_a_render_error() {
    if !have(&["gs", PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let bad = d.path().join("bad.pdf");
    std::fs::write(&bad, b"%PDF-1.4\nthis is not a pdf").unwrap();
    assert!(Ghostscript::default().render(&ppd, &BEST_A4_KGRAY, Scaling::Fit, &bad, &d.path().join("o.ras")).is_err());
}

/// Renders the test page (Best, K only) and returns (raster file, PCL file, tempdir).
fn testpage_raster_and_pcl() -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
    if !have(&["gs", PPD, HPCUPS]) {
        return None;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let ras = d.path().join("page.ras");
    Ghostscript::default().render(&ppd, &BEST_A4_KGRAY, Scaling::Fit, &root().join("tests/data/testpage.pdf"), &ras).unwrap();
    let pcl = d.path().join("page.pcl");
    let hp = Hpcups { program: HPCUPS.into(), ppd: PPD.into(), timeout: Duration::from_secs(120), cancel: None };
    hp.convert(&JobInfo { id: 1, user: "t".into(), title: "t".into() }, &BEST_A4_KGRAY, &ras, &pcl).unwrap();
    Some((d, ras, pcl))
}

/// Compares a decoded page with the raster hpcups was given: same origin and width; rows hpcups
/// left out at the bottom must be white. Returns (pixels that differ beyond Mode 10's one lossy
/// bit, pixels that differ only by blue's LSB).
fn compare(p: &inkwell_pcl::Page, page: &inkwell_raster::Page) -> (usize, usize) {
    let h = &page.header;
    assert_eq!(p.width, h.width() as usize);
    assert!(p.height <= h.height() as usize);
    let (mut bad, mut blue_lsb) = (0, 0);
    for y in 0..h.height() as usize {
        let want = &page.row(y)[..p.width * 3];
        for x in 0..p.width {
            let w = &want[x * 3..x * 3 + 3];
            let g = if y < p.height { &p.rgb[(y * p.width + x) * 3..(y * p.width + x) * 3 + 3] } else { &[255u8, 255, 255][..] };
            if w == g {
                continue;
            }
            if w[..2] == g[..2] && w[2].abs_diff(g[2]) == 1 {
                blue_lsb += 1;
            } else {
                if bad < 5 {
                    eprintln!("({x},{y}) want {w:?} got {g:?}");
                }
                bad += 1;
            }
        }
    }
    (bad, blue_lsb)
}

fn first_page(ras: &Path) -> inkwell_raster::Page {
    let f = std::fs::File::open(ras).unwrap();
    inkwell_raster::Reader::new(std::io::BufReader::new(f)).unwrap().next_page().unwrap().unwrap()
}

/// What hpcups sends for the test page decodes to exactly the raster it was given.
#[test]
fn decoded_hpcups_output_is_the_raster() {
    let Some((_d, ras, pcl)) = testpage_raster_and_pcl() else { return };
    let job = inkwell_pcl::decode(&std::fs::read(&pcl).unwrap()).unwrap();
    assert_eq!(job.pages.len(), 1);
    assert_eq!(job.pages[0].resolution, Some((600, 600)));
    let (bad, blue_lsb) = compare(&job.pages[0], &first_page(&ras));
    eprintln!("test page: {blue_lsb} px differ by blue's LSB only (its grey patches)");
    assert_eq!(bad, 0);
}

/// Bilevel noise with runs of every length (literals, runs, W/NE/cached sources, long VLI
/// counts) through the real hpcups: decoded exactly. Then grey and colour blocks: hpcups's lossy
/// ErnieFilter and Mode 10's blue LSB allow small errors only.
#[test]
fn decoder_matches_hpcups_on_noise() {
    let Some((d, src, _)) = testpage_raster_and_pcl() else { return };
    let mut page = first_page(&src);
    let (w, h) = (page.header.width() as usize, 1200usize.min(page.header.height() as usize));
    let mut seed = 0x2545F4914F6CDD1Du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let bpl = page.header.bytes_per_line() as usize;
    page.data.iter_mut().for_each(|b| *b = 255);
    for y in 0..h {
        let row = &mut page.data[y * bpl..y * bpl + w * 3];
        let mut x = 0;
        while x < w {
            let len = match rnd() % 4 {
                0 => 1,
                1 => 1 + rnd() % 8,
                2 => 1 + rnd() % 300,
                _ => 1 + rnd() % 2000,
            } as usize;
            let v = if rnd() % 2 == 0 { 0 } else { 255 };
            for b in &mut row[x * 3..((x + len).min(w)) * 3] {
                *b = v;
            }
            x += len;
        }
        if y % 3 == 0 {
            // Repeat the row above sometimes, so seed copies and north-east sources occur.
            if y > 0 && rnd() % 2 == 0 {
                let (a, b) = page.data.split_at_mut(y * bpl);
                b[..w * 3].copy_from_slice(&a[(y - 1) * bpl..(y - 1) * bpl + w * 3]);
            }
        }
    }
    let run = |page: &inkwell_raster::Page, name: &str| {
        let ras = d.path().join(format!("{name}.ras"));
        let sync: [u8; 4] = std::fs::read(&src).unwrap()[..4].try_into().unwrap();
        let mut wr = inkwell_raster::Writer::new(std::fs::File::create(&ras).unwrap(), sync).unwrap();
        wr.write_page(page).unwrap();
        drop(wr);
        let pcl = d.path().join(format!("{name}.pcl"));
        let hp = Hpcups { program: HPCUPS.into(), ppd: PPD.into(), timeout: Duration::from_secs(120), cancel: None };
        hp.convert(&JobInfo { id: 1, user: "t".into(), title: "t".into() }, &BEST_A4_KGRAY, &ras, &pcl).unwrap();
        let job = inkwell_pcl::decode(&std::fs::read(&pcl).unwrap()).unwrap();
        compare(&job.pages[0], &first_page(&ras))
    };
    assert_eq!(run(&page, "bilevel"), (0, 0), "bilevel noise decodes exactly");

    // Contone: 16x16 blocks of random colours on the first rows.
    for y in 0..256 {
        for x in 0..w {
            let blk = (((y / 16) * 7919 + (x / 16) * 104729) as u64).wrapping_mul(0x9E3779B97F4A7C15);
            let px = &mut page.data[y * bpl + x * 3..y * bpl + x * 3 + 3];
            px.copy_from_slice(&[(blk >> 8) as u8, (blk >> 16) as u8, (blk >> 24) as u8]);
        }
    }
    let (bad, blue_lsb) = run(&page, "contone");
    eprintln!("contone: {blue_lsb} px differ by blue's LSB only");
    assert_eq!(bad, 0, "flat colour blocks: only blue's lost LSB may differ");
}

/// The test page sent as a client would (PWG raster, sRGB 8-bit, 600 dpi, A4), placed by inkwell,
/// against Ghostscript rendering the PDF straight onto the driver's page: same ink, edges within
/// the sub-pixel shift of the HWMargins (75.12 px).
#[test]
fn pwg_page_placed_like_the_pdf_render() {
    if !have(&["gs", PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let pdf = root().join("tests/data/testpage.pdf");
    let pwg = d.path().join("page.pwg");
    let ok = std::process::Command::new("gs")
        .args([
            "-q",
            "-dSAFER",
            "-dBATCH",
            "-dNOPAUSE",
            "-sDEVICE=pwgraster",
            "-r600",
            "-dcupsColorSpace=19",
            "-dcupsBitsPerColor=8",
            "-sPAPERSIZE=a4",
            "-dFIXEDMEDIA",
        ])
        .arg(format!("-sOutputFile={}", pwg.display()))
        .arg(&pdf)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let gs = Ghostscript::default();
    let tmpl = crate::place::template(&gs, &ppd, &BEST_A4_KGRAY, d.path()).unwrap();
    let placed = d.path().join("placed.ras");
    let m = ppd.hw_margins().unwrap();
    assert_eq!(crate::place::raster_file(&pwg, &tmpl, m, &placed, None).unwrap(), 1);
    let direct = d.path().join("direct.ras");
    gs.render(&ppd, &BEST_A4_KGRAY, Scaling::None, &pdf, &direct).unwrap();

    let read = |p: &Path| inkwell_raster::Reader::new(std::io::BufReader::new(std::fs::File::open(p).unwrap())).unwrap().next_page().unwrap().unwrap();
    let (a, b) = (read(&placed), read(&direct));
    assert_eq!(a.header.as_bytes(), b.header.as_bytes(), "same header as the PDF path");
    let ink = |p: &inkwell_raster::Page| p.data.iter().map(|&v| 255 - v as u64).sum::<u64>() as f64;
    let ratio = ink(&a) / ink(&b);
    let differ = a.data.chunks(3).zip(b.data.chunks(3)).filter(|(x, y)| x != y).count() as f64 / (a.data.len() / 3) as f64;
    eprintln!("ink ratio {ratio:.4}, {:.3} % of pixels differ", differ * 100.0);
    assert!((ratio - 1.0).abs() < 0.01, "ink ratio {ratio}");
    assert!(differ < 0.01, "{differ}");
}

/// CUPS's sample photo (512x768) on A4: fitted inside the imageable area, colours kept.
#[test]
fn jpeg_is_turned_and_fitted() {
    let jpg = root().join("../inkwell-src/cups/examples/color.jpg");
    if !have(&["gs", PPD]) || !jpg.exists() {
        eprintln!("skipped: gs, PPD or {} missing", jpg.display());
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let tmpl = crate::place::template(&Ghostscript::default(), &ppd, &BEST_A4_KGRAY, d.path()).unwrap();
    let out = d.path().join("photo.ras");
    let m = ppd.hw_margins().unwrap();
    assert_eq!(crate::place::jpeg_file(&jpg, &tmpl, m, &out).unwrap(), 1);
    let f = std::fs::File::open(&out).unwrap();
    let p = inkwell_raster::Reader::new(std::io::BufReader::new(f)).unwrap().next_page().unwrap().unwrap();
    assert_eq!(p.header.as_bytes(), tmpl.as_bytes());
    let (w, h) = (p.header.width() as usize, p.header.height() as usize);
    let painted = |x: usize, y: usize| p.data[(y * w + x) * 3..(y * w + x) * 3 + 3] != [255, 255, 255];
    let rows: Vec<usize> = (0..h).filter(|&y| (0..w).step_by(7).any(|x| painted(x, y))).collect();
    let cols: Vec<usize> = (0..w).filter(|&x| (0..h).step_by(7).any(|y| painted(x, y))).collect();
    let (rh, cw) = (rows.last().unwrap() - rows[0] + 1, cols.last().unwrap() - cols[0] + 1);
    eprintln!("photo covers {cw}x{rh} of {w}x{h}");
    assert!(rh as f64 > 0.97 * h as f64 || cw as f64 > 0.97 * w as f64, "fitted to one side");
    // Not cut by the margins: what is visible keeps the photo's (turned) aspect ratio.
    let (iw, ih) = {
        let bytes = std::fs::read(&jpg).unwrap();
        let mut dec = zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(&bytes));
        dec.decode_headers().unwrap();
        let i = dec.info().unwrap();
        (i.width as f64, i.height as f64)
    };
    let want = iw.max(ih) / iw.min(ih);
    let got = rh as f64 / cw as f64;
    assert!((got / want - 1.0).abs() < 0.01, "aspect {got:.4} vs the photo's {want:.4}");
    let colourful = p.data.chunks(3).filter(|c| c[0].abs_diff(c[1]) > 40 || c[1].abs_diff(c[2]) > 40).count();
    assert!(colourful > 10_000, "colour kept ({colourful} colourful px)");
}

/// Colour (PPD ColorModel=RGB is RGBW, 32 bits): a PWG colour page placed like the PDF render.
#[test]
fn pwg_colour_page_placed_like_the_pdf_render() {
    if !have(&["gs", PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let ps = d.path().join("patches.ps");
    std::fs::write(&ps, "%!PS\n/p { setrgbcolor newpath moveto 100 0 rlineto 0 100 rlineto -100 0 rlineto closepath fill } def\n100 600 1 0 0 p 250 600 .2 .4 .6 p 400 600 .5 .5 .5 p 100 400 0 0 0 p\nshowpage\n").unwrap();
    let pwg = d.path().join("c.pwg");
    assert!(
        std::process::Command::new("gs")
            .args([
                "-q",
                "-dSAFER",
                "-dBATCH",
                "-dNOPAUSE",
                "-sDEVICE=pwgraster",
                "-r600",
                "-dcupsColorSpace=19",
                "-dcupsBitsPerColor=8",
                "-sPAPERSIZE=a4",
                "-dFIXEDMEDIA"
            ])
            .arg(format!("-sOutputFile={}", pwg.display()))
            .arg(&ps)
            .status()
            .unwrap()
            .success()
    );
    let colour = [("PageSize", "A4"), ("OutputMode", "Best"), ("ColorModel", "RGB"), ("MediaType", "Plain"), ("InputSlot", "Auto")];
    let gs = Ghostscript::default();
    let tmpl = crate::place::template(&gs, &ppd, &colour, d.path()).unwrap();
    assert_eq!(tmpl.chunky_bytes_per_pixel(), Some(4));
    let placed = d.path().join("placed.ras");
    crate::place::raster_file(&pwg, &tmpl, ppd.hw_margins().unwrap(), &placed, None).unwrap();
    let direct = d.path().join("direct.ras");
    gs.render(&ppd, &colour, Scaling::None, &ps, &direct).unwrap();
    let read = |p: &Path| inkwell_raster::Reader::new(std::io::BufReader::new(std::fs::File::open(p).unwrap())).unwrap().next_page().unwrap().unwrap();
    let (a, b) = (read(&placed), read(&direct));
    assert_eq!(a.header.as_bytes(), b.header.as_bytes());
    let differ = a.data.chunks(4).zip(b.data.chunks(4)).filter(|(x, y)| x != y).count();
    let total = a.data.len() / 4;
    eprintln!("colour: {differ} of {total} px differ");
    assert!((differ as f64) < total as f64 * 0.001, "{differ} px differ");
}

/// print-scaling=auto: an A4 PDF prints at actual size on A4 (Fit shrinks it 5.4 %);
/// a Letter page, too wide for A4, is fitted; PostScript is fitted.
#[test]
fn auto_scaling_keeps_a4_at_actual_size() {
    if !have(&["gs", PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let gs = Ghostscript::default();
    let a4 = root().join("tests/data/testpage.pdf");
    assert_eq!(gs.pdf_page_sizes(&a4).unwrap(), vec![(595.0, 842.0)]);
    assert_eq!(gs.resolve(&ppd, &BEST_A4_KGRAY, Scaling::Auto, &a4), Scaling::None);
    assert_eq!(gs.resolve(&ppd, &BEST_A4_KGRAY, Scaling::Fit, &a4), Scaling::Fit);

    let d = crate::tests_tmp();
    let letter = d.path().join("letter.pdf");
    let st = std::process::Command::new("gs")
        .args(["-q", "-dSAFER", "-dBATCH", "-dNOPAUSE", "-sDEVICE=pdfwrite", "-sPAPERSIZE=letter", "-dFIXEDMEDIA"])
        .arg(format!("-sOutputFile={}", letter.display()))
        .args(["-c", "showpage"])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(gs.pdf_page_sizes(&letter).unwrap(), vec![(612.0, 792.0)]);
    assert_eq!(gs.resolve(&ppd, &BEST_A4_KGRAY, Scaling::Auto, &letter), Scaling::Fit);

    let ps = root().join("tests/data/testpage.ps");
    assert_eq!(gs.resolve(&ppd, &BEST_A4_KGRAY, Scaling::Auto, &ps), Scaling::Fit);
}

/// The page is the PPD's PageSize whatever the host's default paper is (some default to
/// Letter: an A4 job came out on a Letter page, shrunk 0.946 on paper).
#[test]
fn page_size_does_not_follow_the_host_default_paper() {
    if !have(&["gs", PPD]) {
        return;
    }
    let ppd = inkwell_ppd::Ppd::open(Path::new(PPD)).unwrap();
    let d = crate::tests_tmp();
    let ras = d.path().join("page.ras");
    let mut argv = Ghostscript::default().argv(&ppd, &BEST_A4_KGRAY, Scaling::None, &root().join("tests/data/testpage.pdf"), &ras).unwrap();
    argv.insert(1, "-sPAPERSIZE=letter".into());
    assert!(std::process::Command::new(&argv[0]).args(&argv[1..]).output().unwrap().status.success());
    let hdr = std::fs::read(&ras).unwrap();
    let u = |off: usize| u32::from_le_bytes(hdr[4 + off..8 + off].try_into().unwrap());
    assert_eq!((u(352), u(356)), (595, 842), "PageSize in points");
    assert_eq!(u(372), 4812, "cupsWidth: A4 width less the 9 pt side margins at 600 dpi");
}

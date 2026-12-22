//! PDF (and PostScript) → CUPS raster with Ghostscript's `cups` device, set up entirely from the
//! driver's PPD: the PostScript code of the chosen choices, the PPD's hardware margins, and the
//! page size name. This is the call libcupsfilters' `universal` makes,
//! minus the CUPS scheduler. Checked against the CUPS chain's own raster: same ink to 0.1 %.

use std::path::{Path, PathBuf};
use std::time::Duration;

use inkwell_ppd::Ppd;

use crate::proc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scaling {
    /// IPP `auto`/`auto-fit`, as CUPS does it: a PDF whose pages all fit the paper prints at actual
    /// size; one with a larger page is fitted. PostScript (page sizes unknown up front) is fitted.
    Auto,
    /// Scale each page to the paper's printable area (`-dPDFFitPage`), up or down.
    Fit,
    /// Actual size; content outside the paper is cut.
    None,
}

impl Scaling {
    /// IPP `print-scaling` keyword. `fill` has no crop-to-fill here yet and fits instead.
    pub fn from_ipp(keyword: &str) -> Option<Self> {
        match keyword {
            "auto" | "auto-fit" => Some(Self::Auto),
            "fit" | "fill" => Some(Self::Fit),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// A page fits the paper when neither side is more than this much bigger (an A4 PDF's MediaBox,
/// 595×842 pt, is a hair taller than the PPD's 595.44×841.68).
const FIT_TOLERANCE: f64 = 1.01;

/// Whether every page (width, height in points) fits on paper of `paper` size, unrotated.
pub fn pages_fit(pages: &[(f64, f64)], paper: (f64, f64)) -> bool {
    !pages.is_empty() && pages.iter().all(|&(w, h)| w <= paper.0 * FIT_TOLERANCE && h <= paper.1 * FIT_TOLERANCE)
}

#[derive(Clone, Debug)]
pub struct Ghostscript {
    pub program: PathBuf,
    pub timeout: Duration,
    pub cancel: Option<proc::Cancel>,
    /// Only these pages (`1-3,5`; Ghostscript's -sPageList syntax), when set.
    pub page_list: Option<String>,
}

impl Default for Ghostscript {
    fn default() -> Self {
        Self { program: "gs".into(), timeout: Duration::from_secs(600), cancel: None, page_list: None }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("PPD: {0}")]
    Ppd(String),
    #[error("ghostscript: {0}")]
    Gs(String),
}

impl Ghostscript {
    /// The full argv. `choices` are PPD option → choice, e.g. ("OutputMode", "Best").
    pub fn argv(&self, ppd: &Ppd, choices: &[(&str, &str)], scaling: Scaling, input: &Path, output: &Path) -> Result<Vec<String>, RenderError> {
        let page_size = choices.iter().find(|(k, _)| *k == "PageSize").map(|(_, v)| *v).ok_or_else(|| RenderError::Ppd("no PageSize chosen".into()))?;
        let code = ppd.setup_code(choices).map_err(RenderError::Ppd)?;
        let mut setup = String::new();
        if let Some([l, b, r, t]) = ppd.hw_margins() {
            setup.push_str(&format!("<</.HWMargins[{l} {b} {r} {t}] /Margins[0 0]>>setpagedevice "));
        }
        setup.push_str(&code.join(" "));
        let mut argv: Vec<String> = [
            self.program.to_string_lossy().as_ref(),
            "-q",
            "-dSAFER",
            "-dNOPAUSE",
            "-dBATCH",
            "-dNOINTERPOLATE",
            "-dNOMEDIAATTRS",
            "-dFIXEDMEDIA",
            "-sDEVICE=cups",
            "-sstdout=%stderr",
            "-scupsRenderingIntent=auto",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        argv.push(format!("-scupsPageSizeName={page_size}"));
        // -dFIXEDMEDIA locks the device's *initial* size, and the PageSize code in `setup` comes too
        // late to change it, so give the size up front. Without this the host's default paper
        // (libpaper, the locale) wins: an A4 job comes out on a Letter page where that is Letter.
        let (w, h) = ppd.media(page_size).map(|m| m.size).ok_or_else(|| RenderError::Ppd(format!("no PaperDimension for {page_size}")))?;
        argv.push(format!("-dDEVICEWIDTHPOINTS={w}"));
        argv.push(format!("-dDEVICEHEIGHTPOINTS={h}"));
        if ppd.attr("cupsManualCopies").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            argv.push("-dcupsManualCopies".into());
        }
        // An unresolved Auto (see `render`) fits, the safe side.
        if scaling != Scaling::None {
            argv.push("-dPDFFitPage".into());
        }
        if let Some(list) = &self.page_list {
            if list.is_empty() || !list.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '-') {
                return Err(RenderError::Ppd(format!("bad page list {list:?}")));
            }
            argv.push(format!("-sPageList={list}"));
        }
        argv.push(format!("-sOutputFile={}", output.display()));
        argv.extend(["-c".to_string(), setup, "-f".to_string(), input.display().to_string()]);
        Ok(argv)
    }

    /// Renders `input` to a raster file; returns the number of pages written.
    pub fn render(&self, ppd: &Ppd, choices: &[(&str, &str)], scaling: Scaling, input: &Path, output: &Path) -> Result<usize, RenderError> {
        let scaling = self.resolve(ppd, choices, scaling, input);
        let argv = self.argv(ppd, choices, scaling, input, output)?;
        tracing::debug!(?argv, "ghostscript");
        let mut errors = Vec::new();
        // Ghostscript keeps its band lists (~40 MB a page at 600 dpi) in TMPDIR, /tmp by default:
        // a small tmpfs on the server. Beside the output they go in the job's own directory.
        let tmp = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let env = [("TMPDIR", tmp.display().to_string())];
        let res = proc::run_ok(&proc::Run { argv: &argv, env: &env, stdin: None, stdout: None, timeout: self.timeout, cancel: self.cancel.as_ref() }, |line| {
            if line.contains("Error") || line.starts_with("ERROR") {
                tracing::warn!(target: "gs", "{line}");
                errors.push(line.to_string());
            } else {
                tracing::debug!(target: "gs", "{line}");
            }
        });
        res.map_err(|e| RenderError::Gs(if errors.is_empty() { e } else { format!("{e}: {}", errors.join("; ")) }))?;
        let f = std::fs::File::open(output).map_err(|e| RenderError::Gs(format!("no output: {e}")))?;
        let mut r = inkwell_raster::Reader::new(std::io::BufReader::new(f)).map_err(|e| RenderError::Gs(format!("bad output: {e}")))?;
        let mut pages = 0;
        while r.skip_page().map_err(|e| RenderError::Gs(format!("bad output: {e}")))?.is_some() {
            pages += 1;
        }
        if pages == 0 {
            return Err(RenderError::Gs(format!("no pages rendered{}", if errors.is_empty() { String::new() } else { format!(": {}", errors.join("; ")) })));
        }
        Ok(pages)
    }

    /// Turns Auto into Fit or None for this document; Fit and None pass through.
    pub fn resolve(&self, ppd: &Ppd, choices: &[(&str, &str)], scaling: Scaling, input: &Path) -> Scaling {
        if scaling != Scaling::Auto {
            return scaling;
        }
        let paper = choices.iter().find(|(k, _)| *k == "PageSize").and_then(|(_, v)| ppd.media(v)).map(|m| m.size);
        let decided = match (paper, is_pdf(input)) {
            (Some(paper), true) => match self.pdf_page_sizes(input) {
                Ok(pages) => Some(if pages_fit(&pages, paper) { Scaling::None } else { Scaling::Fit }),
                Err(e) => {
                    tracing::warn!("page sizes unreadable ({e}); fitting");
                    None
                }
            },
            _ => None,
        };
        let s = decided.unwrap_or(Scaling::Fit);
        tracing::info!(scaling = ?s, "print-scaling auto");
        s
    }

    /// Each page's MediaBox size in points (width, height; /Rotate 90 or 270 swaps them).
    pub fn pdf_page_sizes(&self, input: &Path) -> Result<Vec<(f64, f64)>, RenderError> {
        const PS: &str = "InkwellFile (r) file runpdfbegin 1 1 pdfpagecount { pdfgetpage dup /MediaBox pget pop \
             (inkwell-page ) print ==only ( ) print /Rotate pget not { 0 } if == } for quit";
        let argv: Vec<String> = vec![
            self.program.to_string_lossy().into_owned(),
            "-q".into(),
            "-dSAFER".into(),
            "-dNODISPLAY".into(),
            "-dBATCH".into(),
            "-sstdout=%stderr".into(),
            format!("--permit-file-read={}", input.display()),
            format!("-sInkwellFile={}", input.display()),
            "-c".into(),
            PS.into(),
        ];
        let mut pages = Vec::new();
        let mut bad = None;
        proc::run_ok(&proc::Run { argv: &argv, env: &[], stdin: None, stdout: None, timeout: Duration::from_secs(60), cancel: self.cancel.as_ref() }, |line| {
            match line.strip_prefix("inkwell-page ").map(parse_page_line) {
                Some(Some(p)) => pages.push(p),
                Some(None) => bad = Some(line.to_string()),
                None => {}
            }
        })
        .map_err(RenderError::Gs)?;
        if let Some(line) = bad {
            return Err(RenderError::Gs(format!("unreadable page size {line:?}")));
        }
        if pages.is_empty() {
            return Err(RenderError::Gs("no pages".into()));
        }
        Ok(pages)
    }
}

/// `[llx lly urx ury] rotate` → (width, height) as the page is shown.
fn parse_page_line(s: &str) -> Option<(f64, f64)> {
    let (bx, rot) = s.trim().strip_prefix('[')?.split_once(']')?;
    let n: Vec<f64> = bx.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
    let [llx, lly, urx, ury] = n[..] else { return None };
    let (w, h) = ((urx - llx).abs(), (ury - lly).abs());
    let rot: i64 = rot.trim().parse().ok()?;
    Some(if rot.rem_euclid(180) == 90 { (h, w) } else { (w, h) })
}

fn is_pdf(input: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 1024];
    let n = std::fs::File::open(input).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    head[..n].windows(5).any(|w| w == b"%PDF-")
}

#[cfg(test)]
mod scaling_tests {
    use super::*;

    #[test]
    fn page_lines() {
        assert_eq!(parse_page_line("[0 0 595 842] 0"), Some((595.0, 842.0)));
        assert_eq!(parse_page_line("[0 0 842 595.5] 90"), Some((595.5, 842.0)));
        assert_eq!(parse_page_line("[10 20 622 812] -270"), Some((792.0, 612.0)));
        assert_eq!(parse_page_line("[0 0 595] 0"), None);
    }

    #[test]
    fn fit_decision() {
        let a4 = (595.44, 841.68);
        assert!(pages_fit(&[(595.0, 842.0)], a4), "an A4 PDF prints 1:1 on A4");
        assert!(pages_fit(&[(420.0, 595.0), (595.0, 842.0)], a4), "A5 too");
        assert!(!pages_fit(&[(595.0, 842.0), (612.0, 792.0)], a4), "a Letter page is too wide for A4");
        assert!(!pages_fit(&[], a4));
        assert_eq!(Scaling::from_ipp("auto-fit"), Some(Scaling::Auto));
        assert_eq!(Scaling::from_ipp("fill"), Some(Scaling::Fit));
        assert_eq!(Scaling::from_ipp("crop"), None);
    }
}

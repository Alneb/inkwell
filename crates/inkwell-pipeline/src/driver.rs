//! Drivers turn CUPS raster into the printer's language. Today: HPLIP's `hpcups`, run as the CUPS
//! filter it is (argv `job user title copies options`, `$PPD`, raster on stdin, PCL on stdout).
//! Later a native PCL3GUI encoder implements the same trait and hpcups leaves the server.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::proc;

#[derive(Clone, Debug)]
pub struct JobInfo {
    pub id: u64,
    pub user: String,
    pub title: String,
}

/// What a driver reported while converting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriverReport {
    pub pages: usize,
    /// CUPS `STATE:` keywords it raised (e.g. `marker-supply-low-warning`), `+`/`-` kept.
    pub states: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("driver: {0}")]
pub struct DriverError(pub String);

pub trait Driver: Send + Sync {
    fn name(&self) -> &str;
    fn convert(&self, job: &JobInfo, choices: &[(&str, &str)], raster: &Path, output: &Path) -> Result<DriverReport, DriverError>;
}

#[derive(Clone, Debug)]
pub struct Hpcups {
    pub program: PathBuf,
    /// The PPD hpcups reads its model settings from (margins, mech offset, language).
    pub ppd: PathBuf,
    pub timeout: Duration,
    pub cancel: Option<proc::Cancel>,
}

/// CUPS filters must not see spaces or quotes inside option values; PPD choice names have none,
/// but host config values are checked anyway.
fn options_arg(choices: &[(&str, &str)]) -> Result<String, DriverError> {
    let bad = |s: &str| s.is_empty() || s.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '=');
    choices
        .iter()
        .map(|(k, v)| if bad(k) || bad(v) { Err(DriverError(format!("bad option {k}={v}"))) } else { Ok(format!("{k}={v}")) })
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.join(" "))
}

impl Driver for Hpcups {
    fn name(&self) -> &str {
        "hpcups"
    }

    fn convert(&self, job: &JobInfo, choices: &[(&str, &str)], raster: &Path, output: &Path) -> Result<DriverReport, DriverError> {
        let argv =
            vec![self.program.to_string_lossy().into_owned(), job.id.to_string(), job.user.clone(), job.title.clone(), "1".into(), options_arg(choices)?];
        let mut report = DriverReport::default();
        let mut errors = Vec::new();
        proc::run_ok(
            &proc::Run {
                argv: &argv,
                env: &[("PPD", self.ppd.to_string_lossy().into_owned())],
                stdin: Some(raster),
                stdout: Some(output),
                timeout: self.timeout,
                cancel: self.cancel.as_ref(),
            },
            |line| {
                if let Some(st) = line.strip_prefix("STATE:") {
                    report.states.extend(st.split_whitespace().map(str::to_string));
                } else if line.starts_with("PAGE:") {
                    report.pages += 1;
                } else if line.starts_with("ERROR:") {
                    errors.push(line.to_string());
                }
                if !line.starts_with("DEBUG") {
                    tracing::info!(target: "hpcups", "{line}");
                } else {
                    tracing::trace!(target: "hpcups", "{line}");
                }
            },
        )
        .map_err(|e| DriverError(if errors.is_empty() { e } else { format!("{e}: {}", errors.join("; ")) }))?;
        if report.pages == 0 {
            return Err(DriverError(format!("hpcups produced no pages{}", if errors.is_empty() { String::new() } else { format!(": {}", errors.join("; ")) })));
        }
        Ok(report)
    }
}

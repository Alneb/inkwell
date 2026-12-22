//! Scripted raster filters: external programs between the renderer and the driver.
//!
//! inkwell hardwires no image processing here. A filter is any executable named in the host
//! config; the contract (docs/FILTERS.md) is CUPS raster in on stdin, CUPS raster out on stdout,
//! the same pages with byte-identical headers, parameters as one JSON object in argv's last
//! element, and messages on stderr. A filter that fails, times out or breaks the contract is
//! logged and **its output discarded**: the job continues with the filter's input, so a filter can
//! never stop printing.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::proc;

use serde::Deserialize;

/// One filter as the host config declares it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FilterSpec {
    pub name: String,
    /// argv; the JSON parameters are appended as one more argument.
    pub command: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub params: serde_json::Map<String, serde_json::Value>,
    /// Per job; a filter still running then is killed.
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
}

fn yes() -> bool {
    true
}
fn default_timeout() -> u64 {
    300
}

#[derive(Debug, PartialEq, Eq)]
pub enum FilterOutcome {
    /// The filter's output is used.
    Applied {
        pages: usize,
    },
    Disabled,
    /// The filter's output was discarded; the input goes on unchanged.
    FellBack(String),
}

/// Page headers of a raster file (data skipped): the shape a filter must preserve.
fn headers(path: &Path) -> Result<Vec<Vec<u8>>, String> {
    let f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut r = inkwell_raster::Reader::new(BufReader::new(f)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(h) = r.skip_page().map_err(|e| e.to_string())? {
        out.push(h.as_bytes().to_vec());
    }
    Ok(out)
}

/// Runs one filter from `input` to `output`. Returns the file the job should continue with
/// (`output` on success, `input` otherwise) and what happened.
pub fn run(spec: &FilterSpec, input: &Path, output: &Path, cancel: Option<&proc::Cancel>) -> (PathBuf, FilterOutcome) {
    if !spec.enabled {
        return (input.to_path_buf(), FilterOutcome::Disabled);
    }
    match run_checked(spec, input, output, cancel) {
        Ok(pages) => {
            tracing::info!(filter = %spec.name, pages, "filter applied");
            (output.to_path_buf(), FilterOutcome::Applied { pages })
        }
        Err(why) => {
            tracing::warn!(filter = %spec.name, %why, "filter output discarded; continuing with its input");
            let _ = std::fs::remove_file(output);
            (input.to_path_buf(), FilterOutcome::FellBack(why))
        }
    }
}

fn run_checked(spec: &FilterSpec, input: &Path, output: &Path, cancel: Option<&proc::Cancel>) -> Result<usize, String> {
    let mut argv = spec.command.clone();
    argv.push(serde_json::Value::Object(spec.params.clone()).to_string());
    let name = spec.name.clone();
    proc::run_ok(
        &proc::Run { argv: &argv, env: &[], stdin: Some(input), stdout: Some(output), timeout: Duration::from_secs(spec.timeout_s), cancel },
        |line| tracing::info!(filter = %name, "{line}"),
    )?;
    let want = headers(input)?;
    let got = headers(output).map_err(|e| format!("output is not valid raster: {e}"))?;
    if want.len() != got.len() {
        return Err(format!("page count changed: {} in, {} out", want.len(), got.len()));
    }
    if let Some(i) = want.iter().zip(&got).position(|(a, b)| a != b) {
        return Err(format!("page {} header changed", i + 1));
    }
    Ok(got.len())
}

/// Runs the chain in order; each filter reads the previous one's chosen file. Temporary files
/// go in `dir`. Returns the final file and each filter's outcome. Once `cancel` is set the
/// remaining filters are skipped; the caller checks it before going on.
pub fn run_chain(specs: &[FilterSpec], input: &Path, dir: &Path, cancel: Option<&proc::Cancel>) -> (PathBuf, Vec<(String, FilterOutcome)>) {
    let mut cur = input.to_path_buf();
    let mut outcomes = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        if cancel.is_some_and(proc::Cancel::is_canceled) {
            break;
        }
        let out = dir.join(format!("filter-{i}-{}.ras", sanitize(&spec.name)));
        let (next, outcome) = run(spec, &cur, &out, cancel);
        cur = next;
        outcomes.push((spec.name.clone(), outcome));
    }
    (cur, outcomes)
}

fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A two-page little-endian v3 stream, 4×2 RGB.
    fn raster(path: &Path) {
        let mut raw = [0u8; inkwell_raster::HEADER_SIZE];
        let mut put = |off: usize, v: u32| raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(276, 600);
        put(280, 600);
        put(372, 4);
        put(376, 2);
        put(384, 8);
        put(388, 24);
        put(392, 12);
        put(400, 1);
        let mut f = File::create(path).unwrap();
        f.write_all(b"3SaR").unwrap();
        for _ in 0..2 {
            f.write_all(&raw).unwrap();
            f.write_all(&[0u8; 24]).unwrap();
        }
    }

    fn spec(cmd: &[&str]) -> FilterSpec {
        FilterSpec { name: "t".into(), command: cmd.iter().map(|s| s.to_string()).collect(), enabled: true, params: Default::default(), timeout_s: 5 }
    }

    fn sh(script: &str) -> FilterSpec {
        // `sh -c script name params`: the params arrive as $1.
        spec(&["sh", "-c", script, "filter"])
    }

    #[test]
    fn identity_filter_is_applied() {
        let d = crate::tests_tmp();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        raster(&i);
        let (chosen, out) = run(&sh("cat"), &i, &o, None);
        assert_eq!((chosen, out), (o, FilterOutcome::Applied { pages: 2 }));
    }

    #[test]
    fn params_arrive_as_json() {
        let d = crate::tests_tmp();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        raster(&i);
        let mut s = sh(r#"[ "$1" = '{"r":25}' ] && cat"#);
        s.params.insert("r".into(), 25.into());
        assert_eq!(run(&s, &i, &o, None).1, FilterOutcome::Applied { pages: 2 });
    }

    #[test]
    fn broken_filters_fall_back_to_input() {
        let d = crate::tests_tmp();
        let i = d.path().join("in.ras");
        raster(&i);
        let cases = [
            (sh("cat >/dev/null; exit 3"), "exited with"),
            (sh("head -c 100"), "not valid raster"),
            (sh("head -c 1824"), "page count changed"), // sync + 1 whole page
            (sh("sleep 10"), "timed out"),
            (spec(&["/nonexistent/filter"]), "spawn"),
        ];
        for (mut s, want) in cases {
            s.timeout_s = 1;
            let o = d.path().join("out.ras");
            let (chosen, outcome) = run(&s, &i, &o, None);
            assert_eq!(chosen, i, "{want}");
            match outcome {
                FilterOutcome::FellBack(why) => assert!(why.contains(want), "{want}: {why}"),
                other => panic!("{want}: {other:?}"),
            }
            assert!(!o.exists(), "discarded output removed");
        }
    }

    #[test]
    fn header_change_is_rejected() {
        let d = crate::tests_tmp();
        let (i, o) = (d.path().join("in.ras"), d.path().join("out.ras"));
        raster(&i);
        // Flip one header byte of page 1 (offset 4 + 300).
        let s = sh(r#"python3 -c 'import sys; b=bytearray(sys.stdin.buffer.read()); b[304]^=1; sys.stdout.buffer.write(b)'"#);
        assert!(matches!(run(&s, &i, &o, None).1, FilterOutcome::FellBack(w) if w.contains("header changed")));
    }

    #[test]
    fn disabled_and_chain() {
        let d = crate::tests_tmp();
        let i = d.path().join("in.ras");
        raster(&i);
        let mut off = sh("exit 1");
        off.enabled = false;
        let (end, outs) = run_chain(&[off, sh("cat"), sh("exit 1"), sh("cat")], &i, d.path(), None);
        assert_eq!(outs.iter().map(|(_, o)| o).collect::<Vec<_>>()[0], &FilterOutcome::Disabled);
        assert!(matches!(outs[2].1, FilterOutcome::FellBack(_)));
        assert_eq!(end, d.path().join("filter-3-t.ras"));
    }

    /// The real choke script on the test page: applied, and it changes pixels.
    #[test]
    fn choke_script_changes_the_page() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let gz = root.join("tests/data/best.ras.gz");
        if !gz.exists() || std::process::Command::new("python3").arg("-c").arg("import scipy").status().map(|s| !s.success()).unwrap_or(true) {
            eprintln!("skipped: test data or python3+scipy not present");
            return;
        }
        let d = crate::tests_tmp();
        let i = d.path().join("in.ras");
        std::io::copy(&mut flate2::read::GzDecoder::new(File::open(gz).unwrap()), &mut File::create(&i).unwrap()).unwrap();
        let script = root.join("filters/choke.py");
        let mut s = spec(&["python3", "-I", script.to_str().unwrap()]);
        s.name = "choke".into();
        s.timeout_s = 120;
        let o = d.path().join("out.ras");
        assert_eq!(run(&s, &i, &o, None).1, FilterOutcome::Applied { pages: 1 });
        assert_ne!(std::fs::read(&i).unwrap(), std::fs::read(&o).unwrap(), "choke changed nothing");
    }
}

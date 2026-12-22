//! Running one external program of the pipeline (renderer, filter, driver): files in and out,
//! an empty environment plus what the caller adds, a timeout, and stderr relayed line by line.
//!
//! Each program runs in a process group of its own, and a cancel or timeout kills the whole
//! group: a scripted filter's children would otherwise live on, holding its stderr open (and the
//! job waiting) until they end.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Set from anywhere (another thread, a spool watcher) to stop a job: a program still running is
/// killed and its stage fails with [`CANCELED`].
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_canceled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The error text of a stage stopped by [`Cancel`].
pub const CANCELED: &str = "canceled";

pub struct Run<'a> {
    pub argv: &'a [String],
    pub env: &'a [(&'a str, String)],
    pub stdin: Option<&'a Path>,
    pub stdout: Option<&'a Path>,
    pub timeout: Duration,
    pub cancel: Option<&'a Cancel>,
}

/// Runs to completion; `on_line` sees each stderr line. Errors are human-readable reasons.
pub fn run(r: &Run<'_>, on_line: impl FnMut(&str) + Send) -> Result<ExitStatus, String> {
    let (prog, args) = r.argv.split_first().ok_or("empty command")?;
    let mut cmd = Command::new(prog);
    cmd.args(args).env_clear().env("PATH", std::env::var_os("PATH").unwrap_or_default()).env("LANG", "C.UTF-8").stderr(Stdio::piped()).process_group(0);
    for (k, v) in r.env {
        cmd.env(k, v);
    }
    cmd.stdin(match r.stdin {
        Some(p) => Stdio::from(File::open(p).map_err(|e| format!("open {}: {e}", p.display()))?),
        None => Stdio::null(),
    });
    cmd.stdout(match r.stdout {
        Some(p) => Stdio::from(File::create(p).map_err(|e| format!("create {}: {e}", p.display()))?),
        None => Stdio::null(),
    });
    let mut child = cmd.spawn().map_err(|e| format!("spawn {prog}: {e}"))?;
    let stderr = child.stderr.take().unwrap();
    std::thread::scope(|s| {
        let relay = s.spawn(move || {
            let mut on_line = on_line;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                on_line(&line);
            }
        });
        let deadline = Instant::now() + r.timeout;
        let result = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if r.cancel.is_some_and(Cancel::is_canceled) => {
                    kill_group(&mut child);
                    break Err(CANCELED.to_string());
                }
                Ok(None) if Instant::now() >= deadline => {
                    kill_group(&mut child);
                    break Err(format!("timed out after {} s", r.timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => break Err(e.to_string()),
            }
        };
        let _ = relay.join();
        result
    })
}

/// Kills the child's process group (its own: see `process_group(0)`), then reaps the child.
fn kill_group(child: &mut Child) {
    if let Ok(pgid) = i32::try_from(child.id()) {
        // SAFETY: a plain kill(2) on the group the child leads.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `run` that also requires exit status 0.
pub fn run_ok(r: &Run<'_>, on_line: impl FnMut(&str) + Send) -> Result<(), String> {
    let st = run(r, on_line)?;
    if st.success() { Ok(()) } else { Err(format!("{} exited with {st}", r.argv[0])) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_kills_a_running_program() {
        let cancel = Cancel::default();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c.cancel();
        });
        let argv = ["sleep".to_string(), "30".to_string()];
        let t = Instant::now();
        let r = run(&Run { argv: &argv, env: &[], stdin: None, stdout: None, timeout: Duration::from_secs(60), cancel: Some(&cancel) }, |_| {});
        assert_eq!(r.unwrap_err(), CANCELED);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn cancel_kills_the_programs_children_too() {
        let cancel = Cancel::default();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c.cancel();
        });
        // The shell waits on a child that holds stderr: killing the shell alone would leave it.
        let argv = ["sh".to_string(), "-c".to_string(), "sleep 30; true".to_string()];
        let t = Instant::now();
        let r = run(&Run { argv: &argv, env: &[], stdin: None, stdout: None, timeout: Duration::from_secs(60), cancel: Some(&cancel) }, |_| {});
        assert_eq!(r.unwrap_err(), CANCELED);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }
}

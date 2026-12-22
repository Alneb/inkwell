//! The job queue. Jobs and their states live in one SQLite file; each pending job's document is a
//! copy under `<dir>/docs/`, removed when the job ends. Several processes may share a spool (the
//! CLI and the server): SQLite's locking makes `claim_next` atomic, and a cancel written by one
//! process is seen by the worker of another through [`Spool::cancel_requested`].
//!
//! States are IPP's (RFC 8011 §5.3.7): `pending → processing → completed | canceled | aborted`,
//! and `pending → canceled`. One job is processing at a time: there is one printer.
//! A worker refreshes its job's heartbeat while it works; a processing job whose heartbeat is
//! older than [`STALE_AFTER`] belonged to a worker that died, and is aborted (not retried: part of
//! it may already be on paper).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub const STALE_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pending,
    Processing,
    Completed,
    Canceled,
    Aborted,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Processing => "processing",
            State::Completed => "completed",
            State::Canceled => "canceled",
            State::Aborted => "aborted",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "pending" => State::Pending,
            "processing" => State::Processing,
            "completed" => State::Completed,
            "canceled" => State::Canceled,
            "aborted" => State::Aborted,
            _ => return Err(Error::Corrupt(format!("unknown state {s:?}"))),
        })
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, State::Completed | State::Canceled | State::Aborted)
    }
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a client asks for.
#[derive(Clone, Debug, Default)]
pub struct NewJob {
    pub user: String,
    pub title: String,
    /// PPD option → choice over the host defaults.
    pub options: Vec<(String, String)>,
    pub copies: u32,
    /// Protocol-level attributes kept with the job (see [`Job::attrs`]).
    pub attrs: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Job {
    pub id: i64,
    pub user: String,
    pub title: String,
    pub options: Vec<(String, String)>,
    pub copies: u32,
    pub state: State,
    pub cancel_requested: bool,
    /// Unix seconds.
    pub created: i64,
    pub started: Option<i64>,
    pub finished: Option<i64>,
    pub pages: Option<i64>,
    pub bytes: Option<i64>,
    /// Why it ended (errors, cancel), or a note such as a filter that fell back.
    pub message: Option<String>,
    /// Created but its document has not arrived yet; never claimed while so.
    pub incoming: bool,
    /// The client's job attributes, as the protocol layer stored them.
    pub attrs: serde_json::Map<String, serde_json::Value>,
    /// While processing: what the job is doing now ("waiting for the printer: out of paper").
    pub progress: Option<String>,
    /// Why it was aborted, as an IPP job-state-reasons keyword (e.g. `document-format-error`).
    pub reason: Option<String>,
    /// While processing: the job waits for a person to do this, then to release it
    /// (e.g. "turn the stack over" between the sides of a manual two-sided job).
    pub held: Option<String>,
}

/// How a job ended, as the worker reports it.
#[derive(Clone, Debug)]
pub enum Outcome {
    Completed {
        pages: i64,
        bytes: i64,
        message: Option<String>,
    },
    Canceled {
        message: String,
    },
    /// `reason`: an IPP job-state-reasons keyword; `aborted-by-system` when None.
    Aborted {
        message: String,
        reason: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CancelResult {
    /// It had not started; it never will.
    Canceled,
    /// The worker was told; it stops at once and marks it canceled.
    Requested,
    AlreadyEnded(State),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("spool database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("spool files: {0}")]
    Io(#[from] std::io::Error),
    #[error("no job {0}")]
    NoSuchJob(i64),
    #[error("spool database is corrupt: {0}")]
    Corrupt(String),
    #[error("job {0} is not waiting for a document (it is {1})")]
    NotIncoming(i64, State),
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Spool {
    db: Connection,
    dir: PathBuf,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jobs (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    user             TEXT NOT NULL,
    title            TEXT NOT NULL,
    options          TEXT NOT NULL,          -- JSON [[key, value], ...]
    copies           INTEGER NOT NULL,
    state            TEXT NOT NULL,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    created          INTEGER NOT NULL,
    started          INTEGER,
    finished         INTEGER,
    heartbeat        INTEGER,
    pages            INTEGER,
    bytes            INTEGER,
    message          TEXT,
    incoming         INTEGER NOT NULL DEFAULT 0, -- created, document not yet received (IPP Create-Job)
    attrs            TEXT NOT NULL DEFAULT '{}', -- the client's job attributes (JSON object), opaque here
    progress         TEXT,                       -- while processing: what it is doing now
    reason           TEXT,                       -- aborted: IPP job-state-reasons keyword
    held             TEXT,                       -- processing, waiting for a person: what to do
    release_requested INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS jobs_state ON jobs (state, id);
CREATE TABLE IF NOT EXISTS events (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      INTEGER NOT NULL,
    kind    TEXT NOT NULL,      -- start | state | ink | pause | resume
    state   TEXT NOT NULL,      -- idle | processing | stopped
    reasons TEXT NOT NULL,      -- IPP printer-state-reasons, space separated
    message TEXT NOT NULL,
    detail  TEXT NOT NULL DEFAULT '{}' -- JSON: ink levels for kind ink
);
";

/// The printer log keeps this many events, the newest.
pub const KEEP_EVENTS: i64 = 5000;

/// Columns added after the first schema, for spools created before them.
const MIGRATIONS: &[(&str, &str)] = &[
    ("incoming", "ALTER TABLE jobs ADD COLUMN incoming INTEGER NOT NULL DEFAULT 0"),
    ("attrs", "ALTER TABLE jobs ADD COLUMN attrs TEXT NOT NULL DEFAULT '{}'"),
    ("progress", "ALTER TABLE jobs ADD COLUMN progress TEXT"),
    ("reason", "ALTER TABLE jobs ADD COLUMN reason TEXT"),
    ("held", "ALTER TABLE jobs ADD COLUMN held TEXT"),
    ("release_requested", "ALTER TABLE jobs ADD COLUMN release_requested INTEGER NOT NULL DEFAULT 0"),
];

const COLUMNS: &str =
    "id, user, title, options, copies, state, cancel_requested, created, started, finished, pages, bytes, message, incoming, attrs, progress, reason, held";

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Job, String)> {
    let options: String = r.get(3)?;
    let state: String = r.get(5)?;
    Ok((
        Job {
            id: r.get(0)?,
            user: r.get(1)?,
            title: r.get(2)?,
            options: serde_json::from_str(&options).unwrap_or_default(),
            copies: r.get(4)?,
            state: State::Pending, // replaced below
            cancel_requested: r.get::<_, i64>(6)? != 0,
            created: r.get(7)?,
            started: r.get(8)?,
            finished: r.get(9)?,
            pages: r.get(10)?,
            bytes: r.get(11)?,
            message: r.get(12)?,
            incoming: r.get::<_, i64>(13)? != 0,
            attrs: serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or_default(),
            progress: r.get(15)?,
            reason: r.get(16)?,
            held: r.get(17)?,
        },
        state,
    ))
}

fn finish_row((mut job, state): (Job, String)) -> Result<Job> {
    job.state = State::parse(&state)?;
    Ok(job)
}

impl Spool {
    /// Opens (creating if needed) the spool in `dir`: `dir/spool.sqlite` and `dir/docs/`.
    ///
    /// The setup (WAL, schema, migrations) is done by one opener at a time: switching a new
    /// database to WAL fails at once ("database is locked", the busy timeout does not apply)
    /// while another connection is setting it up, as the server's threads did on a fresh
    /// volume. Within the process a lock orders them; across processes the setup is retried.
    pub fn open(dir: &Path) -> Result<Self> {
        static SETUP: std::sync::Mutex<()> = std::sync::Mutex::new(());
        std::fs::create_dir_all(dir.join("docs"))?;
        let db = Connection::open(dir.join("spool.sqlite"))?;
        db.busy_timeout(Duration::from_secs(10))?;
        let _one = SETUP.lock().unwrap_or_else(|e| e.into_inner());
        let mut tries = 0;
        loop {
            match Self::setup(&db) {
                Ok(()) => break,
                Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::DatabaseBusy && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Self { db, dir: dir.to_path_buf() })
    }

    fn setup(db: &Connection) -> rusqlite::Result<()> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.execute_batch(SCHEMA)?;
        for (col, sql) in MIGRATIONS {
            let has: bool = db.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('jobs') WHERE name = ?1)", [col], |r| r.get(0))?;
            if !has {
                db.execute_batch(sql)?;
            }
        }
        Ok(())
    }

    /// Where a job's document is kept while the job is pending or processing.
    pub fn document(&self, id: i64) -> PathBuf {
        self.dir.join("docs").join(format!("{id}.doc"))
    }

    /// Queues a copy of `document`. The job exists only once its copy is complete.
    pub fn submit(&mut self, job: &NewJob, document: &Path) -> Result<i64> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Self::insert(&tx, job, false)?;
        let dest = self.dir.join("docs").join(format!("{id}.doc"));
        let tmp = dest.with_extension("part");
        if let Err(e) = std::fs::copy(document, &tmp).and_then(|_| std::fs::rename(&tmp, &dest)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into()); // tx dropped: rolled back
        }
        tx.commit()?;
        Ok(id)
    }

    fn insert(tx: &rusqlite::Transaction<'_>, job: &NewJob, incoming: bool) -> Result<i64> {
        tx.execute(
            "INSERT INTO jobs (user, title, options, copies, state, created, incoming, attrs) VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7)",
            params![
                job.user,
                job.title,
                serde_json::to_string(&job.options).unwrap(),
                job.copies.max(1),
                now(),
                incoming as i64,
                serde_json::Value::Object(job.attrs.clone()).to_string()
            ],
        )?;
        Ok(tx.last_insert_rowid())
    }

    /// A job whose document comes later ([`Spool::attach`]); until then it is pending but never
    /// claimed. One left incoming past `timeout` is aborted by [`Spool::expire_incoming`].
    pub fn create(&mut self, job: &NewJob) -> Result<i64> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Self::insert(&tx, job, true)?;
        tx.commit()?;
        Ok(id)
    }

    /// Gives an incoming job its document (copied) and lets it be printed. Options and
    /// attributes learnt with the document are merged in.
    pub fn attach(&mut self, id: i64, document: &Path, attrs: &serde_json::Map<String, serde_json::Value>) -> Result<()> {
        let j = self.get(id)?;
        if !j.incoming || j.state != State::Pending {
            return Err(Error::NotIncoming(id, j.state));
        }
        let dest = self.document(id);
        let tmp = dest.with_extension("part");
        std::fs::copy(document, &tmp).and_then(|_| std::fs::rename(&tmp, &dest)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        let mut all = j.attrs;
        all.extend(attrs.clone());
        let n = self.db.execute(
            "UPDATE jobs SET incoming = 0, attrs = ?2 WHERE id = ?1 AND incoming = 1 AND state = 'pending'",
            params![id, serde_json::Value::Object(all).to_string()],
        )?;
        if n == 0 {
            let _ = std::fs::remove_file(&dest);
            return Err(Error::NotIncoming(id, self.get(id)?.state));
        }
        Ok(())
    }

    /// Aborts incoming jobs created more than `timeout` ago (IPP multiple-operation-time-out).
    pub fn expire_incoming(&mut self, timeout: Duration) -> Result<Vec<i64>> {
        let t = now();
        let mut st = self.db.prepare("SELECT id FROM jobs WHERE incoming = 1 AND state = 'pending' AND created < ?1")?;
        let ids: Vec<i64> = st.query_map([t - timeout.as_secs() as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        drop(st);
        for id in &ids {
            self.db.execute("UPDATE jobs SET state = 'aborted', finished = ?2, message = 'no document arrived in time' WHERE id = ?1", params![id, t])?;
        }
        Ok(ids)
    }

    pub fn get(&self, id: i64) -> Result<Job> {
        let row = self.db.query_row(&format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"), [id], row_to_job).optional()?.ok_or(Error::NoSuchJob(id))?;
        finish_row(row)
    }

    /// Newest first.
    pub fn list(&self, limit: usize) -> Result<Vec<Job>> {
        let mut st = self.db.prepare(&format!("SELECT {COLUMNS} FROM jobs ORDER BY id DESC LIMIT ?1"))?;
        let rows = st.query_map([limit as i64], row_to_job)?;
        rows.map(|r| finish_row(r?)).collect()
    }

    pub fn cancel(&mut self, id: i64, reason: &str) -> Result<CancelResult> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: String = tx.query_row("SELECT state FROM jobs WHERE id = ?1", [id], |r| r.get(0)).optional()?.ok_or(Error::NoSuchJob(id))?;
        let result = match State::parse(&state)? {
            State::Pending => {
                tx.execute("UPDATE jobs SET state = 'canceled', cancel_requested = 1, finished = ?2, message = ?3 WHERE id = ?1", params![id, now(), reason])?;
                CancelResult::Canceled
            }
            State::Processing => {
                tx.execute("UPDATE jobs SET cancel_requested = 1, message = ?2 WHERE id = ?1", params![id, reason])?;
                CancelResult::Requested
            }
            s => CancelResult::AlreadyEnded(s),
        };
        tx.commit()?;
        if result == CancelResult::Canceled {
            let _ = std::fs::remove_file(self.document(id));
        }
        Ok(result)
    }

    /// Takes the oldest pending job for this worker, unless a live job is already processing.
    /// A processing job with a stale heartbeat is aborted first.
    pub fn claim_next(&mut self) -> Result<Option<Job>> {
        let t = now();
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stale: Vec<i64> = {
            let mut st = tx.prepare("SELECT id FROM jobs WHERE state = 'processing' AND COALESCE(heartbeat, 0) < ?1")?;
            st.query_map([t - STALE_AFTER.as_secs() as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for id in &stale {
            tx.execute(
                "UPDATE jobs SET finished = ?2,
                   state = CASE WHEN cancel_requested THEN 'canceled' ELSE 'aborted' END,
                   message = CASE WHEN cancel_requested THEN message ELSE 'the worker stopped while processing it' END
                 WHERE id = ?1",
                params![id, t],
            )?;
        }
        let busy: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM jobs WHERE state = 'processing')", [], |r| r.get(0))?;
        let id: Option<i64> = if busy {
            None
        } else {
            tx.query_row("SELECT id FROM jobs WHERE state = 'pending' AND incoming = 0 ORDER BY id LIMIT 1", [], |r| r.get(0)).optional()?
        };
        if let Some(id) = id {
            tx.execute("UPDATE jobs SET state = 'processing', started = ?2, heartbeat = ?2 WHERE id = ?1", params![id, t])?;
        }
        tx.commit()?;
        for id in stale {
            let _ = std::fs::remove_file(self.document(id));
        }
        id.map(|id| self.get(id)).transpose()
    }

    /// The worker's keep-alive; also answers whether someone asked to cancel the job.
    pub fn heartbeat(&self, id: i64) -> Result<bool> {
        self.db.execute("UPDATE jobs SET heartbeat = ?2 WHERE id = ?1 AND state = 'processing'", params![id, now()])?;
        self.cancel_requested(id)
    }

    /// What a processing job is doing now, for clients and the web app; None clears it.
    pub fn set_progress(&self, id: i64, progress: Option<&str>) -> Result<()> {
        self.db.execute("UPDATE jobs SET progress = ?2 WHERE id = ?1 AND state = 'processing'", params![id, progress])?;
        Ok(())
    }

    /// The processing job now waits for a person (`Some(what to do)`), or no longer (`None`).
    /// Holding clears any earlier release.
    pub fn set_held(&self, id: i64, held: Option<&str>) -> Result<()> {
        self.db.execute("UPDATE jobs SET held = ?2, release_requested = 0 WHERE id = ?1 AND state = 'processing'", params![id, held])?;
        Ok(())
    }

    /// Asks a held job to go on; false when the job is not held.
    pub fn release(&self, id: i64) -> Result<bool> {
        let n = self.db.execute("UPDATE jobs SET release_requested = 1 WHERE id = ?1 AND state = 'processing' AND held IS NOT NULL", [id])?;
        if n == 0 {
            self.get(id)?; // NoSuchJob when it does not exist
        }
        Ok(n > 0)
    }

    pub fn release_requested(&self, id: i64) -> Result<bool> {
        Ok(self.db.query_row("SELECT release_requested FROM jobs WHERE id = ?1", [id], |r| r.get::<_, i64>(0))? != 0)
    }

    pub fn cancel_requested(&self, id: i64) -> Result<bool> {
        Ok(self.db.query_row("SELECT cancel_requested FROM jobs WHERE id = ?1", [id], |r| r.get::<_, i64>(0))? != 0)
    }

    /// Ends a processing job and drops its document.
    pub fn finish(&mut self, id: i64, outcome: &Outcome) -> Result<()> {
        let (state, pages, bytes, message, reason) = match outcome {
            Outcome::Completed { pages, bytes, message } => ("completed", Some(*pages), Some(*bytes), message.clone(), None),
            Outcome::Canceled { message } => ("canceled", None, None, Some(message.clone()), None),
            Outcome::Aborted { message, reason } => ("aborted", None, None, Some(message.clone()), reason.clone()),
        };
        let n = self.db.execute(
            "UPDATE jobs SET state = ?2, finished = ?3, pages = ?4, bytes = ?5, progress = NULL, held = NULL, reason = ?7,
                 message = CASE WHEN ?2 = 'completed' AND cancel_requested
                                THEN TRIM(COALESCE(?6, '') || '; cancel came after it was sent', '; ')
                                ELSE COALESCE(?6, message) END
             WHERE id = ?1 AND state = 'processing'",
            params![id, state, now(), pages, bytes, message, reason],
        )?;
        let _ = std::fs::remove_file(self.document(id));
        if n == 0 {
            return Err(Error::Corrupt(format!("job {id} was not processing when it finished")));
        }
        Ok(())
    }
}

/// One person's printing, from the jobs table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub user: String,
    /// Jobs sent (any end).
    pub jobs: i64,
    /// Pages the printer was sent, copies included, by completed jobs.
    pub pages: i64,
    pub completed: i64,
    pub aborted: i64,
    pub canceled: i64,
    /// The newest job's creation time.
    pub last: i64,
}

impl Spool {
    /// Printing per person since `since` (Unix seconds), most pages first.
    pub fn usage(&self, since: i64) -> Result<Vec<Usage>> {
        let mut st = self.db.prepare(
            "SELECT user, COUNT(*), COALESCE(SUM(CASE WHEN state = 'completed' THEN pages END), 0),
                    SUM(state = 'completed'), SUM(state = 'aborted'), SUM(state = 'canceled'), MAX(created)
             FROM jobs WHERE created >= ?1 AND incoming = 0 GROUP BY user ORDER BY 3 DESC, 2 DESC, user",
        )?;
        let rows = st.query_map([since], |r| {
            Ok(Usage { user: r.get(0)?, jobs: r.get(1)?, pages: r.get(2)?, completed: r.get(3)?, aborted: r.get(4)?, canceled: r.get(5)?, last: r.get(6)? })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

/// One line of the printer log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub at: i64,
    pub kind: String,
    pub state: String,
    pub reasons: Vec<String>,
    pub message: String,
    pub detail: serde_json::Value,
}

impl Spool {
    /// Adds a line to the printer log (and drops the oldest past [`KEEP_EVENTS`]).
    pub fn log_event(&self, kind: &str, state: &str, reasons: &[String], message: &str, detail: &serde_json::Value) -> Result<i64> {
        self.db.execute(
            "INSERT INTO events (at, kind, state, reasons, message, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now(), kind, state, reasons.join(" "), message, detail.to_string()],
        )?;
        let id = self.db.last_insert_rowid();
        self.db.execute("DELETE FROM events WHERE id <= ?1", [id - KEEP_EVENTS])?;
        Ok(id)
    }

    /// The printer log, newest first; `before` an id to page back.
    pub fn events(&self, limit: usize, before: Option<i64>) -> Result<Vec<Event>> {
        let mut st = self.db.prepare("SELECT id, at, kind, state, reasons, message, detail FROM events WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?;
        let rows = st.query_map(params![before.unwrap_or(i64::MAX), limit as i64], |r| {
            let reasons: String = r.get(4)?;
            let detail: String = r.get(6)?;
            Ok(Event {
                id: r.get(0)?,
                at: r.get(1)?,
                kind: r.get(2)?,
                state: r.get(3)?,
                reasons: reasons.split_whitespace().map(str::to_string).collect(),
                message: r.get(5)?,
                detail: serde_json::from_str(&detail).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

/// The marker that pauses printing: while it is in the spool directory, jobs are taken in and
/// kept but none starts. A file, so a pause holds across restarts and for every process that
/// works the queue.
pub const PAUSED_FILE: &str = "paused";

/// Who paused printing and when (Unix seconds), if it is paused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub by: String,
    pub since: i64,
}

pub fn paused(dir: &Path) -> Option<Paused> {
    let b = std::fs::read(dir.join(PAUSED_FILE)).ok()?;
    // A marker someone wrote by hand still pauses.
    Some(serde_json::from_slice(&b).unwrap_or(Paused { by: String::new(), since: 0 }))
}

/// Pauses (`Some(who)`) or resumes (`None`) printing.
pub fn set_paused(dir: &Path, by: Option<&str>) -> std::io::Result<()> {
    let f = dir.join(PAUSED_FILE);
    match by {
        None => match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Some(by) => {
            let tmp = dir.join(format!("{PAUSED_FILE}.partial"));
            std::fs::write(&tmp, serde_json::to_vec(&Paused { by: by.into(), since: now() })?)?;
            std::fs::rename(tmp, f)
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn many_open_a_fresh_spool_at_once() {
        for _ in 0..20 {
            let t = tempfile::tempdir().unwrap();
            let threads: Vec<_> = (0..6)
                .map(|_| {
                    let d = t.path().to_path_buf();
                    std::thread::spawn(move || Spool::open(&d).map(|_| ()).map_err(|e| e.to_string()))
                })
                .collect();
            for th in threads {
                th.join().unwrap().unwrap();
            }
        }
    }

    use super::*;

    fn spool() -> (tempfile::TempDir, Spool, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let s = Spool::open(&d.path().join("spool")).unwrap();
        let doc = d.path().join("in.pdf");
        std::fs::write(&doc, b"%PDF-1.4 test").unwrap();
        (d, s, doc)
    }

    fn job(title: &str) -> NewJob {
        NewJob { user: "u".into(), title: title.into(), options: vec![("OutputMode".into(), "Best".into())], copies: 2, attrs: Default::default() }
    }

    #[test]
    fn usage_per_person() {
        let (_d, mut s, doc) = spool();
        let mut ana = job("a");
        ana.user = "ana".into();
        let a1 = s.submit(&ana, &doc).unwrap();
        let a2 = s.submit(&ana, &doc).unwrap();
        let b1 = s.submit(&job("b"), &doc).unwrap();
        for (id, outcome) in [
            (a1, Outcome::Completed { pages: 3, bytes: 1, message: None }),
            (a2, Outcome::Aborted { message: "x".into(), reason: None }),
            (b1, Outcome::Completed { pages: 5, bytes: 1, message: None }),
        ] {
            assert_eq!(s.claim_next().unwrap().unwrap().id, id);
            s.finish(id, &outcome).unwrap();
        }
        s.submit(&ana, &doc).unwrap(); // still waiting
        let u = s.usage(0).unwrap();
        assert_eq!(u.iter().map(|u| (u.user.as_str(), u.jobs, u.pages, u.completed, u.aborted)).collect::<Vec<_>>(), [("u", 1, 5, 1, 0), ("ana", 3, 3, 1, 1)]);
        assert!(s.usage(now() + 10).unwrap().is_empty());
    }

    #[test]
    fn the_printer_log() {
        let (_d, s, _) = spool();
        let r = vec!["media-jam-error".to_string()];
        let a = s.log_event("state", "stopped", &r, "paper jam", &serde_json::json!({})).unwrap();
        let b = s.log_event("ink", "idle", &[], "", &serde_json::json!({ "Black ink": 70 })).unwrap();
        let e = s.events(10, None).unwrap();
        assert_eq!(e.iter().map(|e| e.id).collect::<Vec<_>>(), [b, a]);
        assert_eq!((e[1].reasons.clone(), e[1].message.as_str()), (r, "paper jam"));
        assert_eq!(e[0].detail["Black ink"], 70);
        assert!(e[0].reasons.is_empty());
        assert_eq!(s.events(10, Some(b)).unwrap().len(), 1, "pages back");
    }

    #[test]
    fn pause_marker() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(paused(d.path()), None);
        set_paused(d.path(), Some("ana")).unwrap();
        assert_eq!(paused(d.path()).map(|p| p.by), Some("ana".into()));
        set_paused(d.path(), None).unwrap();
        set_paused(d.path(), None).unwrap(); // twice is fine
        assert_eq!(paused(d.path()), None);
        std::fs::write(d.path().join(PAUSED_FILE), "by hand").unwrap();
        assert!(paused(d.path()).is_some());
    }

    #[test]
    fn submit_claim_finish() {
        let (_d, mut s, doc) = spool();
        let a = s.submit(&job("a"), &doc).unwrap();
        let b = s.submit(&job("b"), &doc).unwrap();
        assert_eq!(std::fs::read(s.document(a)).unwrap(), b"%PDF-1.4 test");

        let j = s.claim_next().unwrap().unwrap();
        assert_eq!((j.id, j.state, j.copies), (a, State::Processing, 2));
        assert_eq!(j.options, vec![("OutputMode".to_string(), "Best".to_string())]);
        assert!(s.claim_next().unwrap().is_none(), "one job at a time");

        s.finish(a, &Outcome::Completed { pages: 1, bytes: 10, message: None }).unwrap();
        assert!(!s.document(a).exists());
        let j = s.get(a).unwrap();
        assert_eq!((j.state, j.pages, j.bytes), (State::Completed, Some(1), Some(10)));
        assert!(j.finished.is_some());

        assert_eq!(s.claim_next().unwrap().unwrap().id, b);
        assert_eq!(s.list(10).unwrap().iter().map(|j| j.id).collect::<Vec<_>>(), vec![b, a]);
    }

    #[test]
    fn cancel_pending_and_processing() {
        let (_d, mut s, doc) = spool();
        let a = s.submit(&job("a"), &doc).unwrap();
        let b = s.submit(&job("b"), &doc).unwrap();
        assert_eq!(s.cancel(b, "by u").unwrap(), CancelResult::Canceled);
        assert!(!s.document(b).exists());

        let j = s.claim_next().unwrap().unwrap();
        assert_eq!(j.id, a);
        assert!(!s.heartbeat(a).unwrap());
        // Another process asks.
        let mut other = Spool::open(&s.dir).unwrap();
        assert_eq!(other.cancel(a, "by u").unwrap(), CancelResult::Requested);
        assert!(s.heartbeat(a).unwrap());
        s.finish(a, &Outcome::Canceled { message: "canceled while rendering".into() }).unwrap();
        assert_eq!(s.get(a).unwrap().state, State::Canceled);
        assert_eq!(other.cancel(a, "again").unwrap(), CancelResult::AlreadyEnded(State::Canceled));
        assert!(s.claim_next().unwrap().is_none(), "b was canceled, never claimed");
        assert!(matches!(s.cancel(99, "x"), Err(Error::NoSuchJob(99))));
    }

    #[test]
    fn late_cancel_is_noted_on_a_completed_job() {
        let (_d, mut s, doc) = spool();
        let a = s.submit(&job("a"), &doc).unwrap();
        s.claim_next().unwrap();
        s.cancel(a, "by u").unwrap();
        s.finish(a, &Outcome::Completed { pages: 1, bytes: 1, message: None }).unwrap();
        let j = s.get(a).unwrap();
        assert_eq!((j.state, j.message.as_deref()), (State::Completed, Some("cancel came after it was sent")));
    }

    #[test]
    fn stale_processing_job_is_aborted() {
        let (_d, mut s, doc) = spool();
        let a = s.submit(&job("a"), &doc).unwrap();
        let b = s.submit(&job("b"), &doc).unwrap();
        s.claim_next().unwrap();
        s.db.execute("UPDATE jobs SET heartbeat = 0 WHERE id = ?1", [a]).unwrap();
        assert_eq!(s.claim_next().unwrap().unwrap().id, b);
        let j = s.get(a).unwrap();
        assert_eq!(j.state, State::Aborted);
        assert!(!s.document(a).exists());
        assert!(s.finish(a, &Outcome::Completed { pages: 1, bytes: 1, message: None }).is_err(), "a dead worker's late finish is refused");
    }

    #[test]
    fn failed_copy_leaves_no_job() {
        let (d, mut s, _doc) = spool();
        assert!(s.submit(&job("x"), &d.path().join("missing.pdf")).is_err());
        assert!(s.list(10).unwrap().is_empty());
    }

    #[test]
    fn created_job_waits_for_its_document() {
        let (_d, mut s, doc) = spool();
        let mut nj = job("a");
        nj.attrs.insert("job-name".into(), "a".into());
        let a = s.create(&nj).unwrap();
        let b = s.submit(&job("b"), &doc).unwrap();
        assert!(s.get(a).unwrap().incoming);
        assert_eq!(s.claim_next().unwrap().unwrap().id, b, "the incoming job is skipped");
        s.finish(b, &Outcome::Completed { pages: 1, bytes: 1, message: None }).unwrap();
        assert!(s.claim_next().unwrap().is_none());

        let mut more = serde_json::Map::new();
        more.insert("document-format".into(), "application/pdf".into());
        s.attach(a, &doc, &more).unwrap();
        let j = s.get(a).unwrap();
        assert!(!j.incoming);
        assert_eq!(j.attrs.get("job-name").unwrap(), "a");
        assert_eq!(j.attrs.get("document-format").unwrap(), "application/pdf");
        assert!(matches!(s.attach(a, &doc, &more), Err(Error::NotIncoming(..))), "one document per job");
        assert_eq!(s.claim_next().unwrap().unwrap().id, a);
    }

    #[test]
    fn incoming_job_expires() {
        let (_d, mut s, _doc) = spool();
        let a = s.create(&job("a")).unwrap();
        assert!(s.expire_incoming(Duration::from_secs(300)).unwrap().is_empty());
        s.db.execute("UPDATE jobs SET created = created - 400 WHERE id = ?1", [a]).unwrap();
        assert_eq!(s.expire_incoming(Duration::from_secs(300)).unwrap(), vec![a]);
        assert_eq!(s.get(a).unwrap().state, State::Aborted);
    }

    #[test]
    fn hold_and_release() {
        let (_d, mut s, doc) = spool();
        let a = s.submit(&job("a"), &doc).unwrap();
        assert!(!s.release(a).unwrap()); // pending, not held
        s.claim_next().unwrap();
        s.set_held(a, Some("turn the stack over")).unwrap();
        assert_eq!(s.get(a).unwrap().held.as_deref(), Some("turn the stack over"));
        assert!(!s.release_requested(a).unwrap());
        assert!(s.release(a).unwrap());
        assert!(s.release_requested(a).unwrap());
        s.set_held(a, None).unwrap();
        assert!(!s.release_requested(a).unwrap() && s.get(a).unwrap().held.is_none());
        assert!(matches!(s.release(99), Err(Error::NoSuchJob(99))));
    }

    #[test]
    fn old_spool_is_migrated() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("docs")).unwrap();
        let db = Connection::open(d.path().join("spool.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, user TEXT NOT NULL, title TEXT NOT NULL, options TEXT NOT NULL, copies INTEGER NOT NULL, state TEXT NOT NULL, cancel_requested INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL, started INTEGER, finished INTEGER, heartbeat INTEGER, pages INTEGER, bytes INTEGER, message TEXT);
            INSERT INTO jobs (user, title, options, copies, state, created) VALUES ('u', 'old', '[]', 1, 'completed', 1);").unwrap();
        drop(db);
        let s = Spool::open(d.path()).unwrap();
        let j = s.get(1).unwrap();
        assert!(!j.incoming && j.attrs.is_empty());
    }
}

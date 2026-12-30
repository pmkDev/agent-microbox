//! Lifecycle on the host: track running boxes, bound parallelism, enforce setup, wall-clock and
//! idle limits, stop every box, and clean up on every exit path and at startup (INV-23, INV-40..42).
//!
//! State lives in a small host-side state directory:
//!
//! - `boxes/<run_id>.box`: one record per started box, holding its [`BoxId`] and, after a line
//!   break, where its runtime keeps it ([`SandboxRuntime::box_home`]). The run that owns it keeps
//!   an exclusive file lock on it while it lives. A record nobody holds a lock on is a leftover
//!   of a run that ended without destroying its box (crash, kill, failed destroy). A box of
//!   another runtime is left to that one: destroying it here would do nothing and succeed.
//!   `stop --all` renames a record to `<run_id>.stopping` while it destroys the box, so the
//!   owning run can tell a stop from a crash.
//! - `slots/<n>.lock`: one lock file per parallel box allowed on this host. A run holds one
//!   slot from before it starts its box until the box is gone.
//!
//! The kernel drops file locks when a process dies, so a killed CLI leaves an unlocked record
//! and a free slot behind.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::events::{EVENT_SCHEMA_VERSION, RunId};
use crate::limits::{LimitKind, Limits};
use crate::runtime::{Activity, AgentCommand, BoxId, ExecResult, RuntimeError, SandboxRuntime};

const BOXES: &str = "boxes";
const SLOTS: &str = "slots";
const RECORD: &str = "box";
const STOPPING: &str = "stopping";

/// How often a waiting run retries for a free slot, and how often a supervised run checks
/// whether it was stopped.
const TICK: Duration = Duration::from_millis(25);

/// A failure of the host-side lifecycle state.
#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("cannot use the state directory {path}: {source}")]
    State { path: PathBuf, source: io::Error },
    #[error("cannot destroy box {box_id} left over from an earlier run: {reason}")]
    LeftoverNotDestroyed { box_id: String, reason: String },
    #[error("cannot list the runtime's boxes left over from earlier runs: {reason}")]
    LeftoversUnknown { reason: String },
    #[error("cannot tell where the runtime keeps box {box_id}: {reason}")]
    HomeUnknown { box_id: String, reason: String },
}

fn state_err(path: &Path) -> impl FnOnce(io::Error) -> LifecycleError + '_ {
    move |source| LifecycleError::State {
        path: path.to_path_buf(),
        source,
    }
}

/// One box record in the state directory.
struct Record {
    path: PathBuf,
    box_id: BoxId,
    /// Where its runtime keeps the box. Versions up to 0.4.0 did not say it.
    home: Option<PathBuf>,
}

/// Whose box a record is about, seen from one runtime.
enum Owner {
    /// This runtime's.
    This,
    /// That of the runtime which keeps it in this directory.
    Another(PathBuf),
    /// The record does not say, and this runtime does not have the box.
    Unknown,
}

impl Record {
    fn read(path: PathBuf) -> io::Result<Self> {
        let content = std::fs::read(&path)?;
        let (id, home) = match content.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&content[..end], &content[end + 1..]),
            None => (&content[..], &[][..]),
        };
        Ok(Self {
            path,
            box_id: BoxId::new(String::from_utf8_lossy(id)),
            home: (!home.is_empty()).then(|| OsString::from_vec(home.to_vec()).into()),
        })
    }

    fn content(box_id: &BoxId, home: &Path) -> Vec<u8> {
        [box_id.as_str().as_bytes(), home.as_os_str().as_bytes()].join(&b'\n')
    }

    fn owner(&self, runtime: &dyn SandboxRuntime) -> Result<Owner, RuntimeError> {
        let here = runtime.box_home(&self.box_id)?;
        Ok(match &self.home {
            Some(home) if *home == here => Owner::This,
            Some(home) => Owner::Another(home.clone()),
            None if here.exists() => Owner::This,
            None => Owner::Unknown,
        })
    }
}

/// Every box record, in a stable order. A missing state directory means no boxes.
fn records(state_dir: &Path) -> io::Result<Vec<Record>> {
    let dir = state_dir.join(BOXES);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some(RECORD) && ext != Some(STOPPING) {
            continue;
        }
        match Record::read(path) {
            Ok(record) => records.push(record),
            // Gone in between: its run or a stop removed it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    records.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(records)
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The boxes this host knows to be running or left over, in a stable order.
pub fn running_boxes(state_dir: &Path) -> io::Result<Vec<BoxId>> {
    Ok(records(state_dir)?.into_iter().map(|r| r.box_id).collect())
}

/// Destroys every box left over from earlier runs: records whose run no longer holds them, then
/// the boxes the runtime itself reports as abandoned ([`SandboxRuntime::leftovers`]), which
/// covers a CLI killed before it could record its box. Boxes of runs that are still running are
/// left alone, and so are those of another runtime. Returns the destroyed boxes.
///
/// Fails closed: a leftover that cannot be destroyed stays tracked and is reported, and the run
/// calling this starts no box.
pub fn cleanup_leftovers(
    state_dir: &Path,
    runtime: &dyn SandboxRuntime,
) -> Result<Vec<BoxId>, LifecycleError> {
    let mut cleaned = cleanup_recorded(state_dir, runtime)?;
    let abandoned = runtime
        .leftovers()
        .map_err(|e| LifecycleError::LeftoversUnknown {
            reason: e.to_string(),
        })?;
    for box_id in abandoned {
        if cleaned.contains(&box_id) {
            continue;
        }
        runtime
            .destroy(&box_id)
            .map_err(|e| LifecycleError::LeftoverNotDestroyed {
                box_id: box_id.as_str().to_owned(),
                reason: e.to_string(),
            })?;
        cleaned.push(box_id);
    }
    Ok(cleaned)
}

/// Destroys this runtime's boxes of records whose run no longer holds them.
fn cleanup_recorded(
    state_dir: &Path,
    runtime: &dyn SandboxRuntime,
) -> Result<Vec<BoxId>, LifecycleError> {
    let mut cleaned = Vec::new();
    for record in records(state_dir).map_err(state_err(state_dir))? {
        let file = match File::open(&record.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(state_err(&record.path)(e)),
        };
        if file.try_lock().is_err() {
            // Its run is alive (or a stop holds it for a moment).
            continue;
        }
        let not_destroyed = |e: RuntimeError| LifecycleError::LeftoverNotDestroyed {
            box_id: record.box_id.as_str().to_owned(),
            reason: e.to_string(),
        };
        if !matches!(record.owner(runtime).map_err(not_destroyed)?, Owner::This) {
            continue;
        }
        runtime.destroy(&record.box_id).map_err(not_destroyed)?;
        remove_if_present(&record.path).map_err(state_err(&record.path))?;
        cleaned.push(record.box_id);
    }
    Ok(cleaned)
}

/// What [`stop_all`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopReport {
    /// Boxes destroyed.
    pub stopped: Vec<BoxId>,
    /// Boxes that were not destroyed, with the reason. They stay tracked.
    pub failed: Vec<(BoxId, String)>,
}

impl StopReport {
    /// True when every known box was destroyed.
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty()
    }

    /// One-line JSON summary for machine callers (`microbox stop --all --json`).
    pub fn summary_json(&self) -> String {
        #[derive(Serialize)]
        struct Failed<'a> {
            box_id: &'a str,
            error: &'a str,
        }
        #[derive(Serialize)]
        struct Summary<'a> {
            schema_version: u32,
            stopped: Vec<&'a str>,
            failed: Vec<Failed<'a>>,
        }
        let summary = Summary {
            schema_version: EVENT_SCHEMA_VERSION,
            stopped: self.stopped.iter().map(BoxId::as_str).collect(),
            failed: self
                .failed
                .iter()
                .map(|(id, error)| Failed {
                    box_id: id.as_str(),
                    error,
                })
                .collect(),
        };
        // Plain strings and integers always serialize; keep the output machine-readable anyway.
        serde_json::to_string(&summary).unwrap_or_else(|e| {
            serde_json::json!({ "schema_version": EVENT_SCHEMA_VERSION, "error": e.to_string() })
                .to_string()
        })
    }
}

/// Destroys every box this host knows about, running or left over (INV-41). Runs whose box is
/// stopped end with an internal error. A box that cannot be destroyed stays tracked, and one of
/// another runtime does too: it is reported as failed, because it may be running.
pub fn stop_all(state_dir: &Path, runtime: &dyn SandboxRuntime) -> StopReport {
    let mut report = StopReport::default();
    let records = match records(state_dir) {
        Ok(records) => records,
        Err(e) => {
            report.failed.push((
                BoxId::new("*"),
                format!("cannot read {}: {e}", state_dir.display()),
            ));
            return report;
        }
    };
    for record in records {
        // Before the record is touched: a run whose record is gone believes that it was stopped.
        let reason = match record.owner(runtime) {
            Ok(Owner::This) => None,
            Ok(Owner::Another(home)) => Some(format!(
                "it belongs to another microbox on this machine, which keeps it in {}; run `stop \
                 --all` with that one. If that microbox is gone and none of its boxes runs any \
                 more, delete {}",
                home.display(),
                record.path.display()
            )),
            Ok(Owner::Unknown) => Some(format!(
                "an older or another microbox started it, and this one does not have it; run `stop \
                 --all` with that one. If no such box runs any more, delete {}",
                record.path.display()
            )),
            Err(e) => Some(e.to_string()),
        };
        if let Some(reason) = reason {
            report.failed.push((record.box_id, reason));
            continue;
        }
        // Mark the record first, so its run sees a stop and not a crash once the box is gone.
        let stopping = record.path.with_extension(STOPPING);
        if record.path != stopping {
            match std::fs::rename(&record.path, &stopping) {
                Ok(()) => {}
                // Its run ended in between and removed it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report.failed.push((record.box_id, e.to_string()));
                    continue;
                }
            }
        }
        match runtime.destroy(&record.box_id) {
            Ok(()) => {
                let _ = remove_if_present(&stopping);
                report.stopped.push(record.box_id);
            }
            Err(e) => {
                // Keep it tracked as an ordinary record; startup cleanup retries it.
                let _ = std::fs::rename(&stopping, record.path.with_extension(RECORD));
                report.failed.push((record.box_id, e.to_string()));
            }
        }
    }
    report
}

/// One of the host's parallel box slots, held until dropped.
#[derive(Debug)]
pub(crate) struct Slot {
    _lock: File,
}

impl Slot {
    /// Waits until fewer than `parallel_boxes` boxes run on this host, then takes a slot.
    pub(crate) fn acquire(state_dir: &Path, parallel_boxes: u32) -> Result<Self, LifecycleError> {
        let dir = state_dir.join(SLOTS);
        std::fs::create_dir_all(&dir).map_err(state_err(&dir))?;
        loop {
            for n in 0..parallel_boxes.max(1) {
                let path = dir.join(format!("{n}.lock"));
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)
                    .map_err(state_err(&path))?;
                if file.try_lock().is_ok() {
                    return Ok(Self { _lock: file });
                }
            }
            std::thread::sleep(TICK);
        }
    }
}

/// How the agent's execution ended.
pub(crate) enum Ended {
    /// The runtime returned from `exec`.
    Exited(Result<ExecResult, RuntimeError>),
    /// The runtime panicked inside `exec`.
    Panicked(String),
    /// A host-enforced limit was hit. The box has been torn down already.
    Limit(LimitKind),
    /// `stop --all` destroyed the box.
    Stopped,
}

/// A started box, tracked in the state directory. Dropping it tears the box down, so every
/// exit path, a panic included, destroys the box (INV-23). Use [`RunningBox::finish`] to learn
/// whether that worked.
pub(crate) struct RunningBox<'r> {
    runtime: &'r dyn SandboxRuntime,
    id: BoxId,
    record: PathBuf,
    /// Held while the run lives; marks the record as not a leftover.
    _lock: File,
    teardown: Option<Result<(), RuntimeError>>,
}

impl<'r> RunningBox<'r> {
    /// Records the box `id` of `run_id`. On failure the box is destroyed before returning.
    pub(crate) fn track(
        state_dir: &Path,
        run_id: &RunId,
        id: BoxId,
        runtime: &'r dyn SandboxRuntime,
    ) -> Result<Self, LifecycleError> {
        let recorded = runtime
            .box_home(&id)
            .map_err(|e| LifecycleError::HomeUnknown {
                box_id: id.as_str().to_owned(),
                reason: e.to_string(),
            })
            .and_then(|home| Self::write_record(state_dir, run_id, &id, &home));
        match recorded {
            Ok((record, lock)) => Ok(Self {
                runtime,
                id,
                record,
                _lock: lock,
                teardown: None,
            }),
            Err(e) => {
                let _ = runtime.destroy(&id);
                Err(e)
            }
        }
    }

    /// Writes the record under a temporary name, locks it, then moves it into place, so no
    /// cleanup ever sees an unlocked record of a live run.
    fn write_record(
        state_dir: &Path,
        run_id: &RunId,
        id: &BoxId,
        home: &Path,
    ) -> Result<(PathBuf, File), LifecycleError> {
        let dir = state_dir.join(BOXES);
        std::fs::create_dir_all(&dir).map_err(state_err(&dir))?;
        let tmp = dir.join(format!("{run_id}.tmp"));
        let record = dir.join(format!("{run_id}.{RECORD}"));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(state_err(&tmp))?;
        let written = file
            .try_lock()
            .map_err(io::Error::from)
            .and_then(|()| file.write_all(&Record::content(id, home)))
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&tmp, &record));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(state_err(&tmp)(e));
        }
        Ok((record, file))
    }

    /// `stop --all` has taken this box over (renamed or removed its record).
    fn stopped(&self) -> bool {
        !self.record.exists()
    }

    /// Runs one setup step of the box (image scan, copy-in) against the setup `deadline`. When
    /// the deadline passes first, `before_limit_teardown` runs while the box still exists, then
    /// the box is torn down, which makes the step return (the runtime's contract for every call
    /// on a box), and the result is `Err(Ended::Limit(LimitKind::Setup))`. A panic in the step
    /// is `Err(Ended::Panicked)`.
    pub(crate) fn within_setup<T: Send>(
        &mut self,
        deadline: Instant,
        step: impl FnOnce() -> T + Send,
        before_limit_teardown: impl FnOnce(),
    ) -> Result<T, Ended> {
        if Instant::now() >= deadline {
            before_limit_teardown();
            self.tear_down();
            return Err(Ended::Limit(LimitKind::Setup));
        }
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let worker = scope.spawn(move || {
                let _ = tx.send(step());
            });
            let received = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            let ended = match received {
                Ok(value) => Ok(value),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    before_limit_teardown();
                    // Destroying the box makes the step return; the thread is joined below.
                    self.tear_down();
                    Err(Ended::Limit(LimitKind::Setup))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(Ended::Panicked(String::new())),
            };
            match (ended, worker.join()) {
                (Err(Ended::Panicked(_)), Err(payload)) => {
                    Err(Ended::Panicked(panic_message(&payload)))
                }
                (ended, _) => ended,
            }
        })
    }

    /// Runs `task` in the box and watches it: hitting the wall-clock or idle limit tears the box
    /// down at once (INV-40), and a `stop --all` ends the supervision. `before_limit_teardown`
    /// runs only when a limit was hit, while the box still exists.
    pub(crate) fn supervise(
        &mut self,
        task: &AgentCommand,
        limits: &Limits,
        before_limit_teardown: impl FnOnce(),
    ) -> Ended {
        let runtime = self.runtime;
        let id = self.id.clone();
        let activity = Activity::new();
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let watched = activity.clone();
            let exec = scope.spawn(move || {
                let _ = tx.send(runtime.exec(&id, task, &watched));
            });
            let started = Instant::now();
            let ended = loop {
                let now = Instant::now();
                let wall_left = limits.wall_clock.saturating_sub(now - started);
                let idle_left = limits
                    .idle
                    .saturating_sub(now.saturating_duration_since(activity.last()));
                if wall_left.is_zero() {
                    break Ended::Limit(LimitKind::WallClock);
                }
                if idle_left.is_zero() {
                    break Ended::Limit(LimitKind::Idle);
                }
                if self.stopped() {
                    break Ended::Stopped;
                }
                match rx.recv_timeout(wall_left.min(idle_left).min(TICK)) {
                    Ok(result) if self.stopped() => {
                        drop(result);
                        break Ended::Stopped;
                    }
                    Ok(result) => break Ended::Exited(result),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break Ended::Panicked(String::new());
                    }
                }
            };
            if matches!(ended, Ended::Limit(_)) {
                before_limit_teardown();
                // Destroying the box makes `exec` return; the thread is joined below.
                self.tear_down();
            }
            match (ended, exec.join()) {
                (Ended::Panicked(_), Err(payload)) => Ended::Panicked(panic_message(&payload)),
                (ended, _) => ended,
            }
        })
    }

    /// Destroys the box and forgets it, once. A box `stop --all` took over is left to it. A box
    /// that cannot be destroyed stays recorded, so the next startup retries (INV-42).
    fn tear_down(&mut self) -> &Result<(), RuntimeError> {
        let (runtime, id, record) = (self.runtime, &self.id, &self.record);
        self.teardown.get_or_insert_with(|| {
            if !record.exists() {
                return Ok(());
            }
            runtime.destroy(id).map(|()| {
                let _ = remove_if_present(record);
            })
        })
    }

    /// Tears the box down (if not done already) and reports whether it is gone.
    pub(crate) fn finish(mut self) -> Result<(), RuntimeError> {
        self.tear_down().clone()
    }
}

impl Drop for RunningBox<'_> {
    fn drop(&mut self) {
        self.tear_down();
    }
}

fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Mutex;

    use super::*;
    use crate::runtime::BoxSpec;

    #[derive(Default)]
    struct Destroys(Mutex<Vec<BoxId>>);

    impl SandboxRuntime for Destroys {
        fn version(&self) -> Result<String, RuntimeError> {
            Ok(String::new())
        }
        fn start(&self, _spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
            Ok(BoxId::new("b"))
        }
        fn exec(
            &self,
            _id: &BoxId,
            _command: &AgentCommand,
            _activity: &Activity,
        ) -> Result<ExecResult, RuntimeError> {
            Ok(ExecResult { exit_code: 0 })
        }
        fn copy_in(
            &self,
            _id: &BoxId,
            _what: crate::runtime::CopyIn<'_>,
            _archive: &mut dyn std::io::Read,
        ) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn collect_patch(
            &self,
            _id: &BoxId,
            _limit_bytes: u64,
        ) -> Result<crate::patch::UntrustedPatch, RuntimeError> {
            Ok(crate::patch::UntrustedPatch::new(Vec::new()))
        }
        fn runtime_log(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
            Ok(Vec::new())
        }
        fn login_state(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
            Ok(Vec::new())
        }
        fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
            Ok(Vec::new())
        }
        fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
            Ok(Path::new("/fake").join(id.as_str()))
        }
        fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
            self.0.lock().unwrap().push(id.clone());
            Ok(())
        }
    }

    #[test]
    fn a_panic_while_a_box_is_tracked_destroys_the_box_and_forgets_it() {
        let state =
            std::env::temp_dir().join(format!("microbox-unit-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let runtime = Destroys::default();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard =
                RunningBox::track(&state, &RunId::generate(), BoxId::new("b-1"), &runtime).unwrap();
            panic!("bug in the run");
        }));

        assert!(result.is_err());
        assert_eq!(*runtime.0.lock().unwrap(), [BoxId::new("b-1")]);
        assert!(running_boxes(&state).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&state);
    }
}

//! Shared helpers for L1 tests that drive `microbox::run` through a scripted fake runtime.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use microbox::{
    Activity, AgentCommand, BoxId, BoxSpec, ExecResult, KvmProbe, Limits, PINNED_RUNTIME_VERSION,
    PolicyRequest, RunRequest, RuntimeError, SandboxRuntime,
};

/// How the fake agent behaves once `exec` is called.
#[derive(Debug, Clone, Default)]
pub enum ExecMode {
    /// Returns `Script::exec_exit_code` at once.
    #[default]
    Return,
    /// A stuck agent: never returns until the box is destroyed, then reports an error.
    HangUntilDestroyed,
    /// Reports activity every `every` for `total`, then returns `Script::exec_exit_code`.
    BusyFor { every: Duration, total: Duration },
    /// The runtime crashes the run with a panic.
    Panic,
}

/// What the fake runtime does when the run reaches each step.
#[derive(Debug, Clone)]
pub struct Script {
    pub version: Result<String, String>,
    pub start: Result<(), String>,
    pub exec_exit_code: Result<i32, String>,
    pub exec_mode: ExecMode,
    /// Lines of the box's host-side runtime log, verbatim (see
    /// `tests/fixtures/runtime-log/` for real ones), or the error reading it fails with.
    pub runtime_log: Result<Vec<String>, String>,
    pub destroy: Result<(), String>,
    /// Box id handed out by `start`.
    pub box_id: String,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            version: Ok(PINNED_RUNTIME_VERSION.to_owned()),
            start: Ok(()),
            exec_exit_code: Ok(0),
            exec_mode: ExecMode::Return,
            runtime_log: Ok(Vec::new()),
            destroy: Ok(()),
            box_id: "fake-box-1".to_owned(),
        }
    }
}

/// One observable call the run made against the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Start(BoxSpec),
    Exec(AgentCommand),
    RuntimeLog,
    Destroy(BoxId),
}

/// A scriptable in-memory `SandboxRuntime`. Records what the run asked of it, and when.
/// Thread-safe, so a test can drive several runs, or `stop_all`, at once.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    script: Script,
    calls: Mutex<Vec<(Instant, Call)>>,
    changed: Condvar,
}

impl FakeRuntime {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            calls: Mutex::new(Vec::new()),
            changed: Condvar::new(),
        }
    }

    fn log(&self) -> MutexGuard<'_, Vec<(Instant, Call)>> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, call: Call) {
        self.log().push((Instant::now(), call));
        self.changed.notify_all();
    }

    pub fn calls(&self) -> Vec<Call> {
        self.log().iter().map(|(_, c)| c.clone()).collect()
    }

    /// When the first call matching `pred` happened.
    pub fn time_of(&self, pred: impl Fn(&Call) -> bool) -> Option<Instant> {
        self.log().iter().find(|(_, c)| pred(c)).map(|(t, _)| *t)
    }

    /// Blocks until the agent has been started in a box; panics after `timeout`.
    pub fn wait_until_exec(&self, timeout: Duration) {
        self.wait_until_execs(1, timeout);
    }

    /// Blocks until `n` agents have been started; panics after `timeout`.
    pub fn wait_until_execs(&self, n: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut log = self.log();
        while log
            .iter()
            .filter(|(_, c)| matches!(c, Call::Exec(_)))
            .count()
            < n
        {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "fake runtime: no exec within {timeout:?}");
            log = self
                .changed
                .wait_timeout(log, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub fn started(&self) -> bool {
        self.calls().iter().any(|c| matches!(c, Call::Start(_)))
    }

    pub fn destroyed(&self) -> bool {
        self.calls().iter().any(|c| matches!(c, Call::Destroy(_)))
    }

    pub fn destroyed_ids(&self) -> Vec<BoxId> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Destroy(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    fn exit_code(&self) -> Result<ExecResult, RuntimeError> {
        self.script
            .exec_exit_code
            .clone()
            .map(|exit_code| ExecResult { exit_code })
            .map_err(RuntimeError::new)
    }
}

impl SandboxRuntime for FakeRuntime {
    fn version(&self) -> Result<String, RuntimeError> {
        self.script.version.clone().map_err(RuntimeError::new)
    }

    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        let n = {
            let mut log = self.log();
            log.push((Instant::now(), Call::Start(spec.clone())));
            log.iter()
                .filter(|(_, c)| matches!(c, Call::Start(_)))
                .count()
        };
        self.changed.notify_all();
        let id = match n {
            1 => self.script.box_id.clone(),
            n => format!("{}-{n}", self.script.box_id),
        };
        self.script
            .start
            .clone()
            .map(|()| BoxId::new(id))
            .map_err(RuntimeError::new)
    }

    fn exec(
        &self,
        id: &BoxId,
        command: &AgentCommand,
        activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        self.record(Call::Exec(command.clone()));
        match &self.script.exec_mode {
            ExecMode::Return => self.exit_code(),
            ExecMode::Panic => panic!("fake runtime crashed during exec"),
            ExecMode::BusyFor { every, total } => {
                let end = Instant::now() + *total;
                while Instant::now() < end {
                    activity.touch();
                    std::thread::sleep(*every);
                }
                self.exit_code()
            }
            ExecMode::HangUntilDestroyed => {
                let mut log = self.log();
                while !log.iter().any(|(_, c)| *c == Call::Destroy(id.clone())) {
                    log = self.changed.wait(log).unwrap_or_else(|e| e.into_inner());
                }
                Err(RuntimeError::new(
                    "box destroyed while the agent was running",
                ))
            }
        }
    }

    fn runtime_log(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.record(Call::RuntimeLog);
        self.script.runtime_log.clone().map_err(RuntimeError::new)
    }

    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
        self.record(Call::Destroy(id.clone()));
        self.script.destroy.clone().map_err(RuntimeError::new)
    }
}

/// A temporary directory removed on drop. Uses only std to keep dev-dependencies at zero.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("microbox-test-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A host where the KVM probe succeeds: the probed device is a file the test can open read-write.
pub fn kvm_present(dir: &TempDir) -> KvmProbe {
    let device = dir.path().join("kvm");
    std::fs::write(&device, b"").unwrap();
    KvmProbe::at(device)
}

/// A host without KVM: the probed device does not exist.
pub fn kvm_missing(dir: &TempDir) -> KvmProbe {
    KvmProbe::at(dir.path().join("no-such-kvm"))
}

/// A request for the default (offline) profile with the default limits, writing events into
/// `dir/events` and tracking boxes in `dir/state`.
pub fn request(dir: &TempDir, kvm: KvmProbe) -> RunRequest {
    RunRequest {
        task: AgentCommand::new("echo hello"),
        policy: PolicyRequest::default(),
        events_dir: dir.path().join("events"),
        kvm,
        state_dir: dir.path().join("state"),
        limits: Limits::default(),
    }
}

/// Reads a JSONL event file into one JSON value per line.
pub fn read_events(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

//! Shared helpers for L1 tests that drive `microbox::run` through a scripted fake runtime.

#![allow(dead_code)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use microbox::{
    AgentCommand, BoxId, BoxSpec, ExecResult, KvmProbe, PINNED_RUNTIME_VERSION, PolicyRequest,
    RunRequest, RuntimeError, SandboxRuntime,
};

/// What the fake runtime does when the run reaches each step.
#[derive(Debug, Clone)]
pub struct Script {
    pub version: Result<String, String>,
    pub start: Result<(), String>,
    pub exec_exit_code: Result<i32, String>,
    /// Lines of the box's host-side runtime log, verbatim (see
    /// `tests/fixtures/runtime-log/` for real ones), or the error reading it fails with.
    pub runtime_log: Result<Vec<String>, String>,
    pub destroy: Result<(), String>,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            version: Ok(PINNED_RUNTIME_VERSION.to_owned()),
            start: Ok(()),
            exec_exit_code: Ok(0),
            runtime_log: Ok(Vec::new()),
            destroy: Ok(()),
        }
    }
}

/// One observable call the run made against the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Start(BoxSpec),
    Exec(AgentCommand),
    RuntimeLog,
    Destroy,
}

/// A scriptable in-memory `SandboxRuntime`. Records what the run asked of it.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    script: Script,
    calls: RefCell<Vec<Call>>,
}

impl FakeRuntime {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            calls: RefCell::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.borrow().clone()
    }

    pub fn started(&self) -> bool {
        self.calls().iter().any(|c| matches!(c, Call::Start(_)))
    }

    pub fn destroyed(&self) -> bool {
        self.calls().contains(&Call::Destroy)
    }
}

impl SandboxRuntime for FakeRuntime {
    fn version(&self) -> Result<String, RuntimeError> {
        self.script.version.clone().map_err(RuntimeError::new)
    }

    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        self.calls.borrow_mut().push(Call::Start(spec.clone()));
        self.script
            .start
            .clone()
            .map(|()| BoxId::new("fake-box-1"))
            .map_err(RuntimeError::new)
    }

    fn exec(&self, _id: &BoxId, command: &AgentCommand) -> Result<ExecResult, RuntimeError> {
        self.calls.borrow_mut().push(Call::Exec(command.clone()));
        self.script
            .exec_exit_code
            .clone()
            .map(|exit_code| ExecResult { exit_code })
            .map_err(RuntimeError::new)
    }

    fn runtime_log(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.calls.borrow_mut().push(Call::RuntimeLog);
        self.script.runtime_log.clone().map_err(RuntimeError::new)
    }

    fn destroy(&self, _id: &BoxId) -> Result<(), RuntimeError> {
        self.calls.borrow_mut().push(Call::Destroy);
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

/// A request for the default (offline) profile, writing events into `dir`.
pub fn request(dir: &TempDir, kvm: KvmProbe) -> RunRequest {
    RunRequest {
        task: AgentCommand::new("echo hello"),
        policy: PolicyRequest::default(),
        events_dir: dir.path().join("events"),
        kvm,
        hook_timeout: microbox::DEFAULT_HOOK_TIMEOUT,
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

/// Writes an executable shell script `name` into `dir` and returns its absolute path.
pub fn script(dir: &TempDir, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.path().join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A git repository in `dir/repo` whose only commit holds `.microbox.toml` with `policy`.
pub fn base_commit_with_policy(dir: &TempDir, policy: &str) -> microbox::BaseCommit {
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join(microbox::PROJECT_POLICY_FILE), policy).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "--all"],
        &["commit", "--quiet", "-m", "base"],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=microbox-test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    microbox::BaseCommit {
        repo,
        rev: "HEAD".to_owned(),
    }
}

//! Shared helpers for L1 tests that drive `microbox::run` through a scripted fake runtime.

#![allow(dead_code)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use microbox::{
    AgentCommand, BaseCommit, BoxId, BoxSpec, ExecResult, KvmProbe, PINNED_RUNTIME_VERSION,
    PolicyRequest, RunRequest, RuntimeError, SandboxRuntime, UntrustedPatch, WorkspaceRequest,
};

/// What the fake runtime does when the run reaches each step.
#[derive(Debug, Clone)]
pub struct Script {
    pub version: Result<String, String>,
    pub start: Result<(), String>,
    pub copy_in: Result<(), String>,
    pub exec_exit_code: Result<i32, String>,
    /// The patch the box hands back (untrusted bytes).
    pub patch: Result<Vec<u8>, String>,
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
            copy_in: Ok(()),
            exec_exit_code: Ok(0),
            patch: Ok(Vec::new()),
            runtime_log: Ok(Vec::new()),
            destroy: Ok(()),
        }
    }
}

/// One observable call the run made against the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Start(BoxSpec),
    CopyIn,
    Exec(AgentCommand),
    CollectPatch { limit_bytes: u64 },
    RuntimeLog,
    Destroy,
}

/// A scriptable in-memory `SandboxRuntime`. Records what the run asked of it.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    script: Script,
    calls: RefCell<Vec<Call>>,
    archive: RefCell<Vec<u8>>,
}

impl FakeRuntime {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            calls: RefCell::new(Vec::new()),
            archive: RefCell::new(Vec::new()),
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

    /// The workspace archive the run streamed into the box.
    pub fn archive(&self) -> Vec<u8> {
        self.archive.borrow().clone()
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

    fn copy_in(&self, _id: &BoxId, archive: &mut dyn std::io::Read) -> Result<(), RuntimeError> {
        self.calls.borrow_mut().push(Call::CopyIn);
        let mut bytes = Vec::new();
        archive
            .read_to_end(&mut bytes)
            .map_err(|e| RuntimeError::new(e.to_string()))?;
        *self.archive.borrow_mut() = bytes;
        self.script.copy_in.clone().map_err(RuntimeError::new)
    }

    fn collect_patch(&self, _id: &BoxId, limit_bytes: u64) -> Result<UntrustedPatch, RuntimeError> {
        self.calls
            .borrow_mut()
            .push(Call::CollectPatch { limit_bytes });
        let mut bytes = self.script.patch.clone().map_err(RuntimeError::new)?;
        // Like a real adapter: never read more than one byte past the limit.
        bytes.truncate(usize::try_from(limit_bytes.saturating_add(1)).unwrap());
        Ok(UntrustedPatch::new(bytes))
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
        workspace: WorkspaceRequest {
            base: BaseCommit {
                repo: fixture_repo(dir),
                rev: "HEAD".to_owned(),
            },
            worktrees_dir: dir.path().join("worktrees"),
        },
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

/// The fixture repository with `.microbox.toml` holding `policy` committed on top; its HEAD is
/// the base commit.
pub fn base_commit_with_policy(dir: &TempDir, policy: &str) -> BaseCommit {
    let repo = fixture_repo(dir);
    std::fs::write(repo.join(microbox::PROJECT_POLICY_FILE), policy).unwrap();
    git(&repo, &["add", microbox::PROJECT_POLICY_FILE]);
    git(&repo, &["commit", "-q", "-m", "project policy"]);
    BaseCommit {
        repo,
        rev: "HEAD".to_owned(),
    }
}

/// Runs git for a test fixture, isolated from the user's global and system configuration.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=microbox-test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// A path longer than the 100 bytes a plain tar header holds.
pub const LONG_PATH: &str = "deep/directory/with/a/rather/long/name/that/keeps/going/and/going/beyond/one/hundred/bytes/file.txt";

/// A repository with one commit (the base) plus an untracked `.env` and an uncommitted edit, as a
/// developer's checkout typically has. Returns the repository path.
pub fn fixture_repo(dir: &TempDir) -> PathBuf {
    let repo = dir.path().join("repo");
    if repo.exists() {
        return repo;
    }
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("README.md"), "base readme\n").unwrap();
    std::fs::write(repo.join("src/lib.rs"), "a\nb\n").unwrap();
    std::fs::write(repo.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    set_executable(&repo.join("run.sh"));
    std::os::unix::fs::symlink("README.md", repo.join("link")).unwrap();
    let long = repo.join(LONG_PATH);
    std::fs::create_dir_all(long.parent().unwrap()).unwrap();
    std::fs::write(&long, "long\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    // Developer state that must never reach the box.
    std::fs::write(repo.join(".env"), "TOKEN=dummy-secret-0000\n").unwrap();
    std::fs::write(repo.join("README.md"), "uncommitted edit\n").unwrap();
    repo
}

pub fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

/// Installs a hook that leaves a marker file when git runs it.
pub fn install_hook(repo: &Path, name: &str, marker: &Path) {
    let hook = repo.join(".git/hooks").join(name);
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    set_executable(&hook);
}

/// Extracts a tar archive with the system `tar` into `into` and returns it.
pub fn extract_tar(archive: &[u8], into: &Path) -> PathBuf {
    std::fs::create_dir_all(into).unwrap();
    let file = into.with_extension("tar");
    std::fs::write(&file, archive).unwrap();
    let out = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&file)
        .arg("-C")
        .arg(into)
        .output()
        .unwrap();
    assert!(out.status.success(), "tar: {out:?}");
    into.to_path_buf()
}

/// Every path below `root`, relative and sorted, directories included.
pub fn list_tree(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
            );
            if path.symlink_metadata().unwrap().is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Number of worktrees git knows for `repo`, the main checkout included.
pub fn worktree_count(repo: &Path) -> usize {
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

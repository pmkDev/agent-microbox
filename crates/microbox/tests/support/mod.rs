//! Shared helpers for L1 tests that drive `microbox::run` through a scripted fake runtime.

#![allow(dead_code)]

pub mod claude;
pub mod demo_box;
pub mod pty;
pub mod quiet_git;
pub mod secret_tool;
pub mod traps;

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use std::sync::Arc;

use microbox::{
    Activity, AgentBundle, AgentCommand, AgentFetcher, AgentRecipe, BaseCommit, BoxId, BoxSpec,
    BundleFetcher, CopyIn, DownloadError, ExecResult, HostEnv, ImageChoice, ImageRef, ImageRequest,
    ImageVerifier, KvmProbe, Limits, PINNED_RUNTIME_VERSION, PinnedImages, PinnedToolchains,
    PolicyRequest, RecipeFields, RootFile, RunRequest, RuntimeError, SandboxRuntime,
    SecretProviders, SignatureIdentity, Toolchain, ToolchainSupply, UntrustedPatch, VerifyError,
    WorkspaceRequest,
};
use quiet_git::quiet_git;
use sha2::{Digest, Sha256};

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

/// A setup step of the box that never returns until the box is destroyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupHang {
    CopyInToolchain,
    CopyInPackages,
    CopyInAgent,
    LoginState,
    CopyIn,
}

/// What the fake runtime does when the run reaches each step.
#[derive(Debug, Clone)]
pub struct Script {
    pub version: Result<String, String>,
    pub check_host: Result<(), String>,
    pub start: Result<(), String>,
    pub copy_in: Result<(), String>,
    pub exec_exit_code: Result<i32, String>,
    pub exec_mode: ExecMode,
    /// The patch the box hands back (untrusted bytes).
    pub patch: Result<Vec<u8>, String>,
    /// Lines of the box's host-side runtime log, verbatim (see
    /// `tests/fixtures/runtime-log/` for real ones), or the error reading it fails with.
    pub runtime_log: Result<Vec<String>, String>,
    /// Secret violations the runtime reports for the box.
    pub secret_violations: Vec<microbox::SecretViolation>,
    pub destroy: Result<(), String>,
    /// The directory this runtime keeps its boxes in, each in one with its id as the name.
    pub home: PathBuf,
    /// Boxes the runtime holds host-side state for without a live owner (crashed runs).
    pub leftovers: Result<Vec<String>, String>,
    /// Agent login state the runtime finds in the box's image (INV-24).
    pub login_state: Result<Vec<String>, String>,
    /// Box id handed out by `start`.
    pub box_id: String,
    /// How long `start` takes (a slow boot).
    pub start_delay: Duration,
    /// A setup step that hangs until the box is destroyed.
    pub setup_hang: Option<SetupHang>,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            version: Ok(PINNED_RUNTIME_VERSION.to_owned()),
            check_host: Ok(()),
            start: Ok(()),
            copy_in: Ok(()),
            exec_exit_code: Ok(0),
            exec_mode: ExecMode::Return,
            patch: Ok(Vec::new()),
            runtime_log: Ok(Vec::new()),
            secret_violations: Vec::new(),
            destroy: Ok(()),
            home: "/fake-runtime".into(),
            leftovers: Ok(Vec::new()),
            login_state: Ok(Vec::new()),
            box_id: "fake-box-1".to_owned(),
            start_delay: Duration::ZERO,
            setup_hang: None,
        }
    }
}

/// One observable call the run made against the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
// Test-only call log; boxing the spec would only make the assertions noisier.
#[allow(clippy::large_enum_variant)]
pub enum Call {
    Start(BoxSpec),
    LoginState,
    CopyIn,
    /// A toolchain bundle, `<name>@<version>`, with the bytes of its archive.
    CopyInToolchain(String, Vec<u8>),
    /// An agent bundle, `<name>@<version>`, with the bytes of its archive.
    CopyInAgent(String, Vec<u8>),
    /// The prepared packages, with the bytes of their archive.
    CopyInPackages(Vec<u8>),
    Exec(AgentCommand),
    CollectPatch {
        limit_bytes: u64,
    },
    RuntimeLog,
    Destroy(BoxId),
}

impl Call {
    /// The call without its arguments (a `BoxSpec` is too long for a failure message).
    pub fn short(&self) -> String {
        match self {
            Self::Start(_) => "start".to_owned(),
            Self::LoginState => "login_state".to_owned(),
            Self::CopyIn => "copy_in".to_owned(),
            Self::CopyInToolchain(toolchain, _) => format!("copy_in {toolchain}"),
            Self::CopyInAgent(agent, _) => format!("copy_in {agent}"),
            Self::CopyInPackages(_) => "copy_in packages".to_owned(),
            Self::Exec(_) => "exec".to_owned(),
            Self::CollectPatch { .. } => "collect_patch".to_owned(),
            Self::RuntimeLog => "runtime_log".to_owned(),
            Self::Destroy(id) => format!("destroy {}", id.as_str()),
        }
    }
}

/// A scriptable in-memory `SandboxRuntime`. Records what the run asked of it, and when.
/// Thread-safe, so a test can drive several runs, or `stop_all`, at once.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    script: Script,
    calls: Mutex<Vec<(Instant, Call)>>,
    changed: Condvar,
    archive: Mutex<Vec<u8>>,
}

impl FakeRuntime {
    pub fn new(script: Script) -> Self {
        Self {
            script,
            calls: Mutex::new(Vec::new()),
            changed: Condvar::new(),
            archive: Mutex::new(Vec::new()),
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
        if let Err(e) = self.try_wait_until_execs(n, timeout) {
            panic!("{e}");
        }
    }

    /// Blocks until `n` agents have been started. After `timeout`, the error lists the calls
    /// the runs made so far, so a failure shows where a run stopped.
    pub fn try_wait_until_execs(&self, n: usize, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut log = self.log();
        loop {
            let execs = log
                .iter()
                .filter(|(_, c)| matches!(c, Call::Exec(_)))
                .count();
            if execs >= n {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let calls: Vec<String> = log.iter().map(|(_, c)| c.short()).collect();
                return Err(format!(
                    "fake runtime: {execs} of {n} execs within {timeout:?}; calls: {calls:?}"
                ));
            }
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

    /// Blocks until `id` is destroyed.
    fn hang_until_destroyed(&self, id: &BoxId) {
        let mut log = self.log();
        while !log.iter().any(|(_, c)| *c == Call::Destroy(id.clone())) {
            log = self.changed.wait(log).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn exit_code(&self) -> Result<ExecResult, RuntimeError> {
        self.script
            .exec_exit_code
            .clone()
            .map(|exit_code| ExecResult { exit_code })
            .map_err(RuntimeError::new)
    }

    /// The workspace archive the run streamed into the box.
    pub fn archive(&self) -> Vec<u8> {
        self.archive
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl SandboxRuntime for FakeRuntime {
    fn version(&self) -> Result<String, RuntimeError> {
        self.script.version.clone().map_err(RuntimeError::new)
    }

    fn check_host(&self) -> Result<(), RuntimeError> {
        self.script.check_host.clone().map_err(RuntimeError::new)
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
        std::thread::sleep(self.script.start_delay);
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
                self.hang_until_destroyed(id);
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

    fn secret_violations(
        &self,
        _id: &BoxId,
    ) -> Result<Vec<microbox::SecretViolation>, RuntimeError> {
        Ok(self.script.secret_violations.clone())
    }

    fn copy_in(
        &self,
        id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn std::io::Read,
    ) -> Result<(), RuntimeError> {
        if let CopyIn::Toolchain(toolchain) = what {
            let mut bytes = Vec::new();
            archive.read_to_end(&mut bytes).unwrap();
            self.record(Call::CopyInToolchain(toolchain.to_string(), bytes));
            if self.script.setup_hang == Some(SetupHang::CopyInToolchain) {
                self.hang_until_destroyed(id);
                return Err(RuntimeError::new("box destroyed during copy-in"));
            }
            return Ok(());
        }
        if let CopyIn::Agent(recipe) = what {
            // Goes on with what it got when the archive cannot be read further, unlike the real
            // adapter: the run itself has to notice.
            let mut bytes = Vec::new();
            let _ = archive.read_to_end(&mut bytes);
            self.record(Call::CopyInAgent(recipe.to_string(), bytes));
            if self.script.setup_hang == Some(SetupHang::CopyInAgent) {
                self.hang_until_destroyed(id);
                return Err(RuntimeError::new("box destroyed during copy-in"));
            }
            return Ok(());
        }
        if what == CopyIn::Packages {
            let mut bytes = Vec::new();
            archive.read_to_end(&mut bytes).unwrap();
            self.record(Call::CopyInPackages(bytes));
            if self.script.setup_hang == Some(SetupHang::CopyInPackages) {
                self.hang_until_destroyed(id);
                return Err(RuntimeError::new("box destroyed during copy-in"));
            }
            return Ok(());
        }
        self.record(Call::CopyIn);
        if self.script.setup_hang == Some(SetupHang::CopyIn) {
            self.hang_until_destroyed(id);
            return Err(RuntimeError::new("box destroyed during copy-in"));
        }
        let mut bytes = Vec::new();
        archive
            .read_to_end(&mut bytes)
            .map_err(|e| RuntimeError::new(e.to_string()))?;
        *self.archive.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
        self.script.copy_in.clone().map_err(RuntimeError::new)
    }

    fn collect_patch(&self, _id: &BoxId, limit_bytes: u64) -> Result<UntrustedPatch, RuntimeError> {
        self.record(Call::CollectPatch { limit_bytes });
        let mut bytes = self.script.patch.clone().map_err(RuntimeError::new)?;
        // Like a real adapter: never read more than one byte past the limit.
        bytes.truncate(usize::try_from(limit_bytes.saturating_add(1)).unwrap());
        Ok(UntrustedPatch::new(bytes))
    }

    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
        self.script
            .leftovers
            .clone()
            .map(|ids| ids.into_iter().map(BoxId::new).collect())
            .map_err(RuntimeError::new)
    }

    fn login_state(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.record(Call::LoginState);
        if self.script.setup_hang == Some(SetupHang::LoginState) {
            self.hang_until_destroyed(id);
            return Err(RuntimeError::new(
                "box destroyed during the login state scan",
            ));
        }
        self.script.login_state.clone().map_err(RuntimeError::new)
    }

    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
        Ok(self.script.home.join(id.as_str()))
    }

    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
        self.record(Call::Destroy(id.clone()));
        self.script.destroy.clone().map_err(RuntimeError::new)
    }
}

/// A temporary directory removed on drop. Uses only std to keep dev-dependencies at zero.
#[derive(Debug)]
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
/// `dir/events` and tracking boxes in `dir/state`. The CLI environment holds a dummy
/// `CLAUDE_CODE_OAUTH_TOKEN`, so runs selecting `llm-anthropic` can load it.
pub fn request(dir: &TempDir, kvm: KvmProbe) -> RunRequest {
    RunRequest {
        task: AgentCommand::new("echo hello"),
        policy: PolicyRequest::default(),
        events_dir: dir.path().join("events"),
        kvm,
        secrets: SecretProviders {
            env: HostEnv::from_vars([("CLAUDE_CODE_OAUTH_TOKEN", "dummy-secret-0000")]),
            ..SecretProviders::default()
        },
        hook_timeout: microbox::DEFAULT_HOOK_TIMEOUT,
        state_dir: dir.path().join("state"),
        limits: Limits::default(),
        workspace: WorkspaceRequest {
            base: BaseCommit {
                repo: fixture_repo(dir),
                rev: "HEAD".to_owned(),
            },
            worktrees_dir: dir.path().join("worktrees"),
        },
        image: image_request(Arc::new(FakeVerifier::accepting())),
        toolchains: no_toolchains(),
        packages: None,
        agent: None,
    }
}

/// The one toolchain [`toolchain_supply`] pins.
pub const PYTHON: &str = "python@3.13.18";

pub fn toolchain(text: &str) -> Toolchain {
    Toolchain::parse(text).unwrap()
}

/// A build that pins no toolchain.
pub fn no_toolchains() -> ToolchainSupply {
    ToolchainSupply {
        pinned: PinnedToolchains::default(),
        verifier: Arc::new(FakeVerifier::accepting()),
        fetcher: Arc::new(FakeFetcher::default()),
    }
}

/// `sha256:<hex>` of `bytes`.
pub fn sha256(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A bundle as a registry holds it: a manifest and the blobs it names.
#[derive(Debug, Clone)]
pub struct Bundle {
    pub manifest: Vec<u8>,
    pub blobs: Vec<Vec<u8>>,
}

impl Bundle {
    /// A manifest that lists `layers` (media type, content), and those layers.
    pub fn new(layers: &[(&str, &[u8])]) -> Self {
        let listed: Vec<serde_json::Value> = layers
            .iter()
            .map(|(media_type, blob)| {
                serde_json::json!({
                    "mediaType": media_type, "digest": sha256(blob), "size": blob.len(),
                })
            })
            .collect();
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": sha256(b"{}"), "size": 2,
            },
            "layers": listed,
        });
        Self {
            manifest: manifest.to_string().into_bytes(),
            blobs: layers.iter().map(|(_, blob)| blob.to_vec()).collect(),
        }
    }

    pub fn reference(&self) -> String {
        format!(
            "ghcr.io/pmkdev/microbox-toolchain-python@{}",
            sha256(&self.manifest)
        )
    }
}

pub const GZIP_LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
/// Stands for the bundle's gzip tar archive; the fake runtime does not unpack it.
pub const ARCHIVE: &[u8] = b"the archive of the python bundle";

pub fn python_bundle() -> Bundle {
    Bundle::new(&[(GZIP_LAYER, ARCHIVE)])
}

/// Writes each blob under the digest it was published with, whatever its content is now.
#[derive(Debug, Default)]
pub struct FakeFetcher {
    /// Digest and content of every blob.
    pub served: Vec<(String, Vec<u8>)>,
    pub error: Option<String>,
    /// The directories the run fetched into.
    pub dirs: Mutex<Vec<PathBuf>>,
}

impl BundleFetcher for FakeFetcher {
    fn fetch(&self, _bundle: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        self.dirs.lock().unwrap().push(dir.to_path_buf());
        let blobs = dir.join("blobs/sha256");
        std::fs::create_dir_all(&blobs).unwrap();
        for (digest, content) in &self.served {
            std::fs::write(blobs.join(digest.strip_prefix("sha256:").unwrap()), content).unwrap();
        }
        match &self.error {
            Some(error) => Err(VerifyError::new(error.clone())),
            None => Ok(()),
        }
    }
}

/// A [`ToolchainSupply`] with [`PYTHON`] pinned to `bundle`, and its parts to look at.
pub struct Supply {
    pub bundle: Bundle,
    pub verifier: Arc<FakeVerifier>,
    pub fetcher: Arc<FakeFetcher>,
}

pub fn toolchain_supply(bundle: Bundle, verifier: Arc<FakeVerifier>) -> Supply {
    let served = std::iter::once(&bundle.manifest)
        .chain(&bundle.blobs)
        .map(|content| (sha256(content), content.clone()))
        .collect();
    Supply {
        bundle,
        verifier,
        fetcher: Arc::new(FakeFetcher {
            served,
            ..FakeFetcher::default()
        }),
    }
}

impl Supply {
    pub fn request(&self) -> ToolchainSupply {
        ToolchainSupply {
            pinned: PinnedToolchains::from_json(&format!(
                r#"{{"commit":"0000000","toolchains":{{"python":{{"3.13.18":"{}"}}}}}}"#,
                self.bundle.reference()
            ))
            .unwrap(),
            verifier: self.verifier.clone(),
            fetcher: self.fetcher.clone(),
        }
    }

    /// How often the run fetched a bundle.
    pub fn fetched(&self) -> usize {
        self.fetcher.dirs.lock().unwrap().len()
    }
}

/// Stands for the gzip tar archive of [`TEST_AGENT`]; the fake runtime does not unpack it.
pub const AGENT_ARCHIVE: &[u8] = b"the archive of the test agent";
/// The agent of the L1 tests. `sha256sum` made its checksum of [`AGENT_ARCHIVE`].
pub const TEST_AGENT: AgentRecipe = AgentRecipe::for_tests(RecipeFields {
    name: "test-agent",
    version: "1.2.3",
    address: "https://agents.example.org/test-agent-{version}.tgz",
    sha256: "45666be77a5f59ae19a7ce6007d0fc79991f68c0428f791b5066f6766cbdd090",
    size: 29,
    program: "package/agent",
    command: "test-agent",
    args: &["--print"],
    env: &[("NO_UPDATE", "1")],
    settings: RootFile {
        path: "/etc/test-agent/settings.json",
        content: "{}",
    },
    profile: "llm-anthropic",
});

/// Serves the same bytes for every address and notes who asked.
#[derive(Debug)]
pub struct FakeDownload {
    pub served: Vec<u8>,
    pub error: Option<String>,
    pub urls: Mutex<Vec<String>>,
}

impl FakeDownload {
    pub fn of(served: &[u8]) -> Arc<Self> {
        Arc::new(Self {
            served: served.to_vec(),
            error: None,
            urls: Mutex::new(Vec::new()),
        })
    }

    pub fn failing(served: &[u8], error: &str) -> Arc<Self> {
        Arc::new(Self {
            served: served.to_vec(),
            error: Some(error.to_owned()),
            urls: Mutex::new(Vec::new()),
        })
    }

    pub fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

impl AgentFetcher for FakeDownload {
    fn fetch(&self, url: &str, _size: u64, mut out: std::fs::File) -> Result<(), DownloadError> {
        use std::io::Write;
        self.urls.lock().unwrap().push(url.to_owned());
        out.write_all(&self.served).unwrap();
        self.error
            .clone()
            .map_or(Ok(()), |e| Err(DownloadError::new(e)))
    }
}

/// [`TEST_AGENT`], downloaded with `fetcher`.
pub fn test_agent(fetcher: Arc<FakeDownload>) -> AgentBundle {
    AgentBundle {
        recipe: TEST_AGENT,
        fetcher,
    }
}

/// A dummy digest; never a real image.
pub const DUMMY_DIGEST: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000001";

/// The pinned reference of `microbox-claude` in [`pinned_images`].
pub fn pinned_claude() -> String {
    format!("ghcr.io/pmkdev/microbox-claude@{DUMMY_DIGEST}")
}

/// A pinned-digests file in the format `images.yml` records, with one dummy image.
pub fn pinned_images() -> PinnedImages {
    PinnedImages::from_json(&format!(
        r#"{{"commit":"0000000","images":{{"microbox-claude":"{}"}}}}"#,
        pinned_claude()
    ))
    .unwrap()
}

/// The pinned `microbox-claude`, checked by `verifier`, outside CI.
pub fn image_request(verifier: Arc<dyn ImageVerifier>) -> ImageRequest {
    ImageRequest {
        choice: ImageChoice::Pinned("microbox-claude".to_owned()),
        pinned: pinned_images(),
        verifier,
        store: None,
        ci: false,
    }
}

/// An `ImageVerifier` with a scripted verdict. Records every image it was asked about.
#[derive(Debug)]
pub struct FakeVerifier {
    verdict: Result<(), String>,
    calls: Mutex<Vec<(ImageRef, SignatureIdentity)>>,
}

impl FakeVerifier {
    pub fn accepting() -> Self {
        Self::with(Ok(()))
    }

    pub fn rejecting(reason: &str) -> Self {
        Self::with(Err(reason.to_owned()))
    }

    fn with(verdict: Result<(), String>) -> Self {
        Self {
            verdict,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<(ImageRef, SignatureIdentity)> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl ImageVerifier for FakeVerifier {
    fn verify(&self, image: &ImageRef, identity: &SignatureIdentity) -> Result<(), VerifyError> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((image.clone(), *identity));
        self.verdict.clone().map_err(VerifyError::new)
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
    let path = dir.path().join(name);
    write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
    path
}

/// Writes `contents` to `path` and makes it executable, without this test process
/// ever holding a writable descriptor to the file.
///
/// Tests run in parallel threads. If this process wrote the file itself, a child
/// forked by another test thread at that moment would inherit the write descriptor
/// until its own exec, and executing the script would fail with ETXTBSY
/// ("Text file busy"). A short-lived `sh` does the write instead, so only that
/// process ever has the file open for writing, and it has exited before we return.
pub fn write_executable(path: &Path, contents: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh to write an executable");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(contents.as_bytes())
        .expect("write script");
    let status = child.wait().expect("wait for sh");
    assert!(
        status.success(),
        "writing {} failed: {status}",
        path.display()
    );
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
    let out = quiet_git()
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
    write_executable(&hook, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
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

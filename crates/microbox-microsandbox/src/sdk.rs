//! The adapter module: the only code that uses microsandbox SDK types (ADR-0002). The
//! architecture test (`tests/architecture.rs`) fails if they appear anywhere else.
//!
//! Every operation goes through the Rust SDK; the adapter starts no process of its own (the SDK
//! starts the runtime process `msb` itself, see docs/limits.md). The SDK is async; one tokio
//! runtime per adapter drives it from the synchronous [`SandboxRuntime`] calls, which may come
//! from several threads at once (`exec` on one, `destroy` on the limit watcher).
//!
//! Each box runs in its own runtime home ([`box_home`]): its own catalog database, sandbox
//! directory, secret store and TLS CA, sharing only the image cache (not even that with an image
//! from the image store, ADR-0015). The runtime persists secret values: in files below the box's
//! home, never in the host's credential store, which outlives a box ([`check_secret_store`]). So
//! `destroy` removes the whole home and with it every copy that has a name (INV-23); the SDK's
//! nameless temporary file goes with the processes that hold it (docs/limits.md).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use microbox::{
    Activity, AgentCommand, BoxId, BoxSpec, CopyIn, ExecResult, ImageArchive, OwnerLock,
    RuntimeError, SandboxRuntime, SecretViolation, UntrustedPatch,
};
use microsandbox::config::GlobalConfig;
use microsandbox::sandbox::{DestroyOptions, PullPolicy};
use microsandbox::setup::{ResolvedRuntime, resolve_runtime};
use microsandbox::{
    Context, ExecEvent, ExecHandle, Image, ImageHandle, LocalContext, LogLevel, MicrosandboxError,
    NetworkPolicy, Sandbox, SecretStoreMode, SecretStoreStatus,
};
use microsandbox_image::ImageError;
use oci_client::errors::OciDistributionError;
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tokio::sync::watch;

use crate::guest::{
    self, GuestCommand, LONGEST_BOXES_DIR, RUNTIME_LOG_LEVEL, abandoned_boxes, agent_command,
    agent_command_with_toolchains, box_home, box_lock, box_name, collect_patch_command,
    copy_in_command, login_state_command, new_box_name, parse_login_state, runtime_log_path,
};
use crate::plan::{BoxPlan, HostServicePlan};
use crate::retry::{DestroyError, ENDING, StartError, destroy_once_ended, start_with_retries};
use crate::secret_log::{SecretRef, parse_secret_violations};

/// How long a graceful stop may take before destroy gives up on it (destroy forces anyway).
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Copy-in chunk size.
const CHUNK: usize = 256 * 1024;
/// How much guest stderr a failed adapter command quotes in its error.
const STDERR_QUOTE: usize = 512;
/// How much output of the image's login state scan is read.
const LOGIN_STATE_OUTPUT: usize = 64 * 1024;

/// The microsandbox runtime behind [`SandboxRuntime`].
pub struct MicrosandboxRuntime {
    tokio: tokio::runtime::Runtime,
    installation: RuntimeInstallation,
    boxes: Mutex<HashMap<String, Arc<LiveBox>>>,
    /// Only for the adapter contract test; exists only with the `l2` feature.
    #[cfg(feature = "l2")]
    host_upstream: Option<HostUpstream>,
}

/// The name under which a box reaches its host (microsandbox's host alias). The policy calls it
/// [`microbox::HOST_SERVICE_NAME`]; an L1 test checks that both agree.
pub const HOST_ALIAS: &str = "host.microsandbox.internal";

/// A TLS server on the host's loopback that boxes may reach as [`HOST_ALIAS`]`:<port>`, with
/// interception on that port and `ca_cert` (PEM) trusted for the upstream connection.
///
/// **For the adapter contract test only**, which needs an endpoint it owns to see what the
/// runtime substitutes, with a secret bound to it. It opens the same runtime rules as the
/// policy's host service ([`crate::HostServicePlan`], ADR-0012), but bypasses the policy loader,
/// which never binds a secret to the host. It exists only with the `l2` feature, which only the
/// L2 test targets enable: a production build, the CLI included, reaches the host only through
/// the policy (INV-10). The architecture test fails if another crate enables `l2` on this one.
#[cfg(feature = "l2")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUpstream {
    pub port: u16,
    pub ca_cert: PathBuf,
}

/// A box this adapter started and has not destroyed yet.
struct LiveBox {
    sandbox: Sandbox,
    guest_env: Vec<(String, String)>,
    secrets: Vec<SecretRef>,
    /// Whether a toolchain was copied in: the agent's `PATH` then names it.
    has_toolchains: AtomicBool,
    /// The policy's host service: where the box's process recorder reports to (ADR-0014).
    host_service: Option<HostServicePlan>,
    /// Set to `true` by `destroy`, so that a running `exec` returns.
    destroyed: watch::Sender<bool>,
    /// Held while the box lives in this process: its runtime home is not a leftover.
    _home_lock: OwnerLock,
}

/// Output of [`MicrosandboxRuntime::probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn err(context: &str) -> impl FnOnce(MicrosandboxError) -> RuntimeError + '_ {
    move |e| RuntimeError::new(format!("{context}: {e}"))
}

/// Whether the failed box creation `e` may be tried again: only when the connection broke during
/// the image download.
fn creation_failed(e: MicrosandboxError) -> StartError {
    let cause = match &e {
        MicrosandboxError::Image(image) => broken_download(image),
        _ => None,
    };
    match cause {
        Some(cause) => StartError::DownloadBrokeOff(RuntimeError::new(format!(
            "cannot create the box: {e}: {cause}"
        ))),
        None => StartError::Final(err("cannot create the box")(e)),
    }
}

/// The underlying cause if `e` is a connection that could not be made or broke. Every answer of
/// the registry (a refusal, a server error), a wrong digest and a certificate that does not
/// verify are none. Of several layers that fail, the SDK reports the first in the image's order.
fn broken_download(e: &ImageError) -> Option<String> {
    let request: &reqwest::Error = match e {
        // A request for a manifest, a config or the start of a layer.
        ImageError::Registry(OciDistributionError::RequestError(request)) => request,
        // Inside a layer. A wrong digest arrives here too, but as another type.
        ImageError::Io(io) => io.get_ref()?.downcast_ref()?,
        _ => return None,
    };
    if request.is_builder() || request.is_redirect() || request.is_status() {
        return None;
    }
    let mut cause: &(dyn std::error::Error + 'static) = request;
    loop {
        let io = cause.downcast_ref::<std::io::Error>();
        // How the TLS layer reports a certificate or a peer it does not accept.
        if io.is_some_and(|io| io.kind() == std::io::ErrorKind::InvalidData) {
            return None;
        }
        // The `source` of an I/O error skips the error it wraps.
        let source = match io.and_then(std::io::Error::get_ref) {
            Some(wrapped) => Some(wrapped as &(dyn std::error::Error + 'static)),
            None => cause.source(),
        };
        match source {
            Some(source) => cause = source,
            None => return Some(cause.to_string()),
        }
    }
}

impl MicrosandboxRuntime {
    /// An adapter with its own async runtime. Starts no box and touches no runtime state.
    ///
    /// It uses the microsandbox of the host, found by the SDK's own rules: `MSB_PATH`, the
    /// settings in `~/.microsandbox/config.json`, then `~/.microsandbox` itself.
    pub fn new() -> Result<Self, RuntimeError> {
        Self::using(RuntimeSource::Host)
    }

    /// As [`MicrosandboxRuntime::new`], but with microbox's own copy of the runtime (ADR-0018):
    /// the program `msb` with its library beside it, and everything that belongs to boxes in
    /// `home`: each box in a directory of its own, the image cache and the runtime's settings.
    /// Another microsandbox on the host is neither used nor changed.
    ///
    /// `msb` is an absolute path without links. One process can use only one copy.
    pub fn with_private_copy(msb: PathBuf, home: PathBuf) -> Result<Self, RuntimeError> {
        Self::using(RuntimeSource::Private { msb, home })
    }

    fn using(source: RuntimeSource) -> Result<Self, RuntimeError> {
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("microbox-microsandbox")
            .enable_all()
            .build()
            .map_err(|e| RuntimeError::new(format!("cannot start the async runtime: {e}")))?;
        Ok(Self {
            tokio,
            installation: RuntimeInstallation::new(source),
            boxes: Mutex::new(HashMap::new()),
            #[cfg(feature = "l2")]
            host_upstream: None,
        })
    }

    /// An adapter whose boxes may also reach `upstream` on the host. For the adapter contract
    /// test only, and only with the `l2` feature; see [`HostUpstream`].
    #[cfg(feature = "l2")]
    pub fn with_host_upstream(upstream: HostUpstream) -> Result<Self, RuntimeError> {
        Ok(Self {
            host_upstream: Some(upstream),
            ..Self::new()?
        })
    }

    fn live(&self, id: &BoxId) -> Result<Arc<LiveBox>, RuntimeError> {
        let name = box_name(id)?;
        self.boxes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
            .ok_or_else(|| RuntimeError::new(format!("box {name} is not running in this process")))
    }

    /// The runtime home of box `name`.
    fn home_of(&self, name: &str) -> Result<PathBuf, RuntimeError> {
        Ok(box_home(&self.installation.boxes()?, name))
    }

    /// Runs `script` with `/bin/sh -c` as the image's start user (root), **without** the
    /// microbox entrypoint, with the box's guest environment, in the workspace, and returns its
    /// output.
    ///
    /// For the adapter contract test only: it pins runtime behaviour with a plain public image
    /// that has no entrypoint and no `agent` user. `run()` never calls it; agent commands go
    /// through [`SandboxRuntime::exec`], which always uses the entrypoint.
    pub fn probe(&self, id: &BoxId, script: &str) -> Result<ProbeOutput, RuntimeError> {
        let live = self.live(id)?;
        let command = GuestCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), script.to_owned()],
            cwd: guest::WORKSPACE.to_owned(),
        };
        self.tokio.block_on(async {
            let mut handle = spawn(&live, &command, false).await?;
            let mut out = ProbeOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
            };
            while let Some(event) = handle.recv().await {
                match event {
                    ExecEvent::Stdout(data) => out.stdout.push_str(&String::from_utf8_lossy(&data)),
                    ExecEvent::Stderr(data) => out.stderr.push_str(&String::from_utf8_lossy(&data)),
                    ExecEvent::Exited { code } => {
                        out.exit_code = code;
                        return Ok(out);
                    }
                    ExecEvent::Failed(e) => {
                        return Err(RuntimeError::new(format!("probe failed: {e:?}")));
                    }
                    _ => {}
                }
            }
            Err(RuntimeError::new(
                "probe output ended without an exit status",
            ))
        })
    }
}

/// Starts `command` in the box with its guest environment. With `stdin`, the caller writes the
/// command's input through the handle.
async fn spawn(
    live: &LiveBox,
    command: &GuestCommand,
    stdin: bool,
) -> Result<ExecHandle, RuntimeError> {
    let env = live.guest_env.clone();
    let args = command.args.clone();
    let cwd = command.cwd.clone();
    live.sandbox
        .exec_stream_with(command.program.clone(), move |e| {
            let e = e.args(args).cwd(cwd).envs(env);
            if stdin {
                e.stdin_pipe()
            } else {
                e.stdin_null()
            }
        })
        .await
        .map_err(err("cannot start a command in the box"))
}

/// Where the runtime keeps the images it unpacked.
#[derive(Debug, Clone, Copy)]
enum ImageCache {
    /// Every box of this user shares it.
    Shared,
    /// In the box's own home, and gone with it.
    OfTheBox,
}

fn own_image_cache(home: &Path) -> PathBuf {
    home.join("image-cache")
}

/// Which microsandbox the adapter uses.
#[derive(Debug)]
enum RuntimeSource {
    /// The host's, found by the SDK's rules.
    Host,
    /// microbox's own, see [`MicrosandboxRuntime::with_private_copy`].
    Private { msb: PathBuf, home: PathBuf },
}

/// The microsandbox of this adapter, looked up when it is first needed.
#[derive(Debug)]
struct RuntimeInstallation {
    source: RuntimeSource,
    /// The first program and library found. They stay the ones of this adapter: when they
    /// disappear during a run, its box still has to go, with the secret values in it (INV-23).
    first: OnceLock<ResolvedRuntime>,
}

impl RuntimeInstallation {
    fn new(source: RuntimeSource) -> Self {
        Self {
            source,
            first: OnceLock::new(),
        }
    }

    /// The directory of all box homes.
    fn boxes(&self) -> Result<PathBuf, RuntimeError> {
        match &self.source {
            // Away from what belongs to microsandbox itself.
            RuntimeSource::Host => Ok(host_config()?.home().join("mb")),
            RuntimeSource::Private { home, .. } => Ok(home.clone()),
        }
    }

    /// Refuses a directory whose boxes could not start. The runtime would refuse each of them,
    /// but only when everything is downloaded, and with advice that is wrong for private copies.
    fn check_length(&self) -> Result<(), RuntimeError> {
        let boxes = self.boxes()?;
        let too_much = boxes.as_os_str().len().saturating_sub(LONGEST_BOXES_DIR);
        if too_much == 0 {
            return Ok(());
        }
        let (what, place) = match &self.source {
            RuntimeSource::Host => (
                "the home of microsandbox (MSB_HOME, or else ~/.microsandbox)",
                host_config()?.home(),
            ),
            RuntimeSource::Private { home, .. } => (
                "the home directory",
                home.parent().unwrap_or(home).to_path_buf(),
            ),
        };
        let has = place.as_os_str().len();
        Err(RuntimeError::new(format!(
            "microbox cannot start a box in {}, because the runtime makes sockets below it and \
             Linux allows only short paths for them: the path of {what} may have at most {} \
             bytes, but {} has {has}",
            boxes.display(),
            has.saturating_sub(too_much),
            place.display(),
        )))
    }

    /// The program and its library.
    fn runtime(&self) -> Result<&ResolvedRuntime, RuntimeError> {
        if let Some(first) = self.first.get() {
            return Ok(first);
        }
        let found = self.resolve()?;
        Ok(self.first.get_or_init(|| found))
    }

    /// Looks the program and its library up. Changes nothing on disk.
    fn resolve(&self) -> Result<ResolvedRuntime, RuntimeError> {
        let not_found = "microsandbox runtime not found";
        let (msb, home) = match &self.source {
            RuntimeSource::Host => {
                return resolve_runtime(&*host_config()?).map_err(err(not_found));
            }
            RuntimeSource::Private { msb, home } => (msb, home),
        };
        // The SDK takes the path of the program only for the whole process, and only once.
        microsandbox::config::set_sdk_msb_path(msb);
        let context = self.context_at(home, None)?;
        let runtime = resolve_runtime(context.config()).map_err(err(not_found))?;
        // Environment variables and an administrator's `managed.json` win over what the SDK was
        // given. They must not bring another program into this installation.
        let agentd = &context.config().paths.agentd;
        if runtime.msb_path != *msb
            || runtime.libkrunfw_path.parent() != msb.parent()
            || agentd.is_some()
        {
            return Err(RuntimeError::new(format!(
                "this installation of microbox uses only its own copy of the runtime, {}, but \
                 microsandbox is told to use {}, {}{}. Unset MSB_PATH, MSB_LIBKRUNFW_PATH and \
                 MSB_AGENTD_PATH, and look for `paths` in microsandbox's managed.json and in {}",
                msb.display(),
                runtime.msb_path.display(),
                runtime.libkrunfw_path.display(),
                agentd
                    .as_ref()
                    .map(|path| format!(" and {}", path.display()))
                    .unwrap_or_default(),
                private_settings(home).display(),
            )));
        }
        Ok(runtime)
    }

    /// The runtime context of the box home `home`: its own catalog and sandbox directory, the
    /// image cache, and this installation's programs (a box home has none of its own). Creates
    /// nothing on disk.
    fn box_context(
        &self,
        home: &Path,
        image_cache: ImageCache,
    ) -> Result<LocalContext, RuntimeError> {
        let runtime = self.runtime()?;
        // Set once for the whole process; it only names the installed runtime.
        microsandbox::config::set_sdk_msb_path(&runtime.msb_path);
        microsandbox::set_libkrunfw_path(&runtime.libkrunfw_path);
        let cache = match (image_cache, &self.source) {
            (ImageCache::OfTheBox, _) => own_image_cache(home),
            (ImageCache::Shared, RuntimeSource::Host) => host_config()?.cache_dir(),
            (ImageCache::Shared, RuntimeSource::Private { home, .. }) => {
                self.context_at(home, None)?.config().cache_dir()
            }
        };
        self.context_at(home, Some(&cache))
    }

    /// The context of the runtime home `home`, with secrets in files below it.
    fn context_at(&self, home: &Path, cache: Option<&Path>) -> Result<LocalContext, RuntimeError> {
        let mut context = LocalContext::builder()
            .home(home)
            .secret_store(SecretStoreMode::File)
            // By default the runtime counts in a file in `/dev/shm`, one for each home, and never
            // removes it: with a home per box, one file would stay behind per box. This puts it
            // into the home. The SDK hides the method from its documentation, so a new version
            // may drop it; that fails to compile, and nothing worse. When the file cannot be
            // made, the runtime goes on without metrics, which microbox does not read.
            .private_metrics(true);
        if let Some(cache) = cache {
            context = context.cache_dir(cache);
        }
        if let RuntimeSource::Private { home, .. } = &self.source {
            // Not `MSB_CONFIG_PATH` or the other microsandbox's file.
            context = context.config_path(private_settings(home));
        }
        context
            .build()
            .map_err(err("cannot set up the box's runtime home"))
    }
}

/// The runtime's settings for a private copy with this home. microbox writes none.
fn private_settings(home: &Path) -> PathBuf {
    home.join("config.json")
}

/// The settings of the host's microsandbox.
fn host_config() -> Result<Arc<GlobalConfig>, RuntimeError> {
    microsandbox::config::config().map_err(err("cannot read the runtime config"))
}

/// Loads `archive` into the image cache of `context` as `image`, which names its digest. The
/// cache must be the box's own: what lies unpacked in a shared one cannot be compared with the
/// pinned digest any more (ADR-0015).
async fn load_archive(
    context: &LocalContext,
    archive: &ImageArchive,
    image: &str,
) -> Result<(), RuntimeError> {
    let loaded = Image::load_local(context, &archive.path(), vec![image.to_owned()])
        .await
        .map_err(err("cannot load the image from the image store"))?;
    let pinned = image.split_once('@').map(|(_, digest)| digest);
    let is_pinned = |handle: &ImageHandle| {
        handle.reference() == image && pinned.is_some() && handle.manifest_digest() == pinned
    };
    if loaded.iter().any(is_pinned) {
        Ok(())
    } else {
        Err(RuntimeError::new(format!(
            "the runtime loaded another image than {image} from the image store"
        )))
    }
}

/// Refuses a secret store outside the box's own runtime home `home`: only what is in there is
/// sure to be gone after `destroy` (INV-23). `MSB_SECRET_STORE` and an administrator's
/// `managed.json` win over what [`RuntimeInstallation::context_at`] asks for.
fn check_secret_store(status: &SecretStoreStatus, home: &Path) -> Result<(), RuntimeError> {
    let in_home = status.file_dir.as_deref() == Some(home.join("secrets").as_path());
    if status.mode == SecretStoreMode::File && in_home {
        return Ok(());
    }
    Err(RuntimeError::new(format!(
        "the runtime is configured to keep secrets outside the box's own directory ({:?}, set by \
         {:?}); microbox needs `MSB_SECRET_STORE` unset or `file`, and no other store in \
         microsandbox's managed.json (INV-23)",
        status.mode, status.source
    )))
}

impl MicrosandboxRuntime {
    /// Builds the SDK sandbox for `plan` in its own runtime home.
    async fn create(&self, plan: &BoxPlan, home: &Path) -> Result<Sandbox, StartError> {
        // Contract test only (feature `l2`): host access without the policy, see `HostUpstream`.
        #[cfg(feature = "l2")]
        let test_upstream = self.host_upstream.as_ref().map(|u| HostServicePlan {
            port: u.port,
            ca_cert: u.ca_cert.clone(),
        });
        #[cfg(not(feature = "l2"))]
        let test_upstream: Option<HostServicePlan> = None;
        let host_service = match (&plan.host_service, test_upstream) {
            (Some(_), Some(_)) => {
                return Err(StartError::Final(RuntimeError::new(
                    "a box has at most one host service, and the policy already opens one",
                )));
            }
            (Some(service), None) => Some(service.clone()),
            (None, upstream) => upstream,
        };
        create(&self.installation, plan, home, host_service).await
    }

    /// One attempt to start a box. If it fails, nothing of the box stays behind.
    fn start_once(&self, spec: &BoxSpec) -> Result<BoxId, StartError> {
        let name = new_box_name();
        let plan = BoxPlan::new(spec, &name)?;
        let boxes = self.installation.boxes()?;
        let home = box_home(&boxes, &name);
        if let Some(parent) = home.parent() {
            create_private_dir(parent)?;
        }
        // Locked before the home exists, so no other run ever takes it for a leftover.
        let lock_path = box_lock(&boxes, &name);
        let home_lock = OwnerLock::create(&lock_path)
            .map_err(|e| RuntimeError::new(format!("cannot lock {}: {e}", lock_path.display())))?;
        if let Err(e) = create_private_dir(&home) {
            let _ = home_lock.release();
            return Err(e.into());
        }
        let sandbox = match self.tokio.block_on(self.create(&plan, &home)) {
            Ok(sandbox) => sandbox,
            Err(e) => {
                // Nothing of a box that never started may stay behind (INV-23).
                let destroyed = self.destroy(&BoxId::new(name));
                return Err(e.after_cleanup(destroyed));
            }
        };
        let (destroyed, _) = watch::channel(false);
        let live = LiveBox {
            sandbox,
            guest_env: plan.guest_env.clone(),
            host_service: plan.host_service.clone(),
            secrets: plan
                .secrets
                .iter()
                .map(|s| SecretRef {
                    name: s.name.clone(),
                    placeholder: s.placeholder.clone(),
                })
                .collect(),
            has_toolchains: AtomicBool::new(false),
            destroyed,
            _home_lock: home_lock,
        };
        self.boxes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), Arc::new(live));
        Ok(BoxId::new(name))
    }
}

/// Builds the SDK sandbox for `plan` in its own runtime home. `host_service` opens one port on
/// the host's loopback: the runtime's host group for that TCP port only, TLS interception on
/// it, and its CA trusted for [`HOST_ALIAS`] only (ADR-0012).
async fn create(
    installation: &RuntimeInstallation,
    plan: &BoxPlan,
    home: &Path,
    host_service: Option<HostServicePlan>,
) -> Result<Sandbox, StartError> {
    let mut policy = NetworkPolicy::builder()
        .default_deny()
        .egress(|rule| rule.allow_domains(plan.allowed_hosts.iter().cloned()));
    if let Some(service) = &host_service {
        service.check_ca_file()?;
        let port = service.port;
        policy = policy.egress(|rule| rule.tcp().port(port).allow_host());
    }
    let policy = policy
        .build()
        .map_err(|e| RuntimeError::new(format!("cannot build the network policy: {e}")))?;
    let log_level = match RUNTIME_LOG_LEVEL {
        "debug" => LogLevel::Debug,
        other => {
            let error = RuntimeError::new(format!("unsupported log level {other}"));
            return Err(StartError::Final(error));
        }
    };
    // Once more, because `managed.json` may name another program than when preflight checked it.
    installation.resolve()?;
    let tls = plan.tls_intercept || host_service.is_some();
    let egress_bytes = plan.egress_bytes_per_sec;
    let (context, pull_policy) = match &plan.image_archive {
        None => (
            installation.box_context(home, ImageCache::Shared)?,
            PullPolicy::default(),
        ),
        Some(archive) => {
            let context = installation.box_context(home, ImageCache::OfTheBox)?;
            load_archive(&context, archive, &plan.image).await?;
            (context, PullPolicy::Never)
        }
    };
    let mut builder = context
        .sandboxes()
        .builder(plan.name.clone())
        .image(plan.image.as_str())
        .pull_policy(pull_policy)
        .cpus(plan.cpus)
        .memory(plan.memory_mib)
        .root_disk(plan.disk_mib)
        .log_level(log_level)
        // Persisted state goes away with the box, also when the CLI dies (INV-23).
        .ephemeral(true)
        .max_duration(plan.max_duration)
        .network(move |n| {
            n.policy(policy)
                .tls(|t| {
                    let t = t.enabled(tls);
                    match host_service {
                        Some(service) => t
                            .intercepted_ports(vec![443, service.port])
                            .upstream_ca_cert_for(HOST_ALIAS, service.ca_cert),
                        None => t,
                    }
                })
                .rate_limiter(|r| r.egress(|b| b.bandwidth(egress_bytes, Duration::from_secs(1))))
        });
    if !plan.secrets.is_empty() {
        let status = context
            .secret_store_status()
            .map_err(err("cannot read where the runtime keeps secrets"))?;
        check_secret_store(&status, home)?;
    }
    for secret in &plan.secrets {
        let secret = secret.clone();
        builder = builder.secret(move |s| {
            let mut s = s
                .env(secret.name.clone())
                .value(secret.value.expose().to_owned())
                .placeholder(secret.placeholder.clone())
                .substitute_in_header_fields(secret.headers.clone());
            for host in &secret.hosts {
                s = s.allow(host);
            }
            s
        });
    }
    let _limit = RaisedOpenFilesLimit::new();
    builder.create().await.map_err(creation_failed)
}

/// This process's limit of open files, raised while the runtime starts, which inherits it, as far
/// as the runtime would raise its own. Dropping it puts the limit back for what starts later.
///
/// microsandbox 0.8.7 raises it before its log goes to `runtime.log`, and says so on the stderr it
/// shares with microbox. That line is a debug one, and the events need this log level
/// ([`RUNTIME_LOG_LEVEL`]). With nothing left to raise it says nothing, and its errors still reach
/// the user. Without success here, the line is all that is different.
struct RaisedOpenFilesLimit(Option<Rlimit>);

impl RaisedOpenFilesLimit {
    fn new() -> Self {
        /// The runtime's own target.
        const TARGET: u64 = 1_048_576;
        let limit = getrlimit(Resource::Nofile);
        // `None` is no limit.
        let want = limit.maximum.map_or(TARGET, |most| most.min(TARGET));
        let low = limit.current.is_some_and(|now| now < want);
        let raised = Rlimit {
            current: Some(want),
            ..limit
        };
        Self((low && setrlimit(Resource::Nofile, raised).is_ok()).then_some(limit))
    }
}

impl Drop for RaisedOpenFilesLimit {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            let _ = setrlimit(Resource::Nofile, before);
        }
    }
}

impl SandboxRuntime for MicrosandboxRuntime {
    /// The version of the installed `msb` runtime, read from the binary without running it.
    fn version(&self) -> Result<String, RuntimeError> {
        let runtime = self.installation.runtime()?;
        let version = microsandbox::setup::resolve_runtime_version(&runtime.msb_path)
            .map_err(err("cannot read the runtime version"))?
            .ok_or_else(|| {
                RuntimeError::new(format!("{} carries no version", runtime.msb_path.display()))
            })?;
        Ok(version.to_string())
    }

    fn check_host(&self) -> Result<(), RuntimeError> {
        self.installation.check_length()
    }

    /// Tries again when the image download breaks off, each time with a new box: what the failed
    /// one left behind is gone by then (INV-23). The setup limit counts from this call.
    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        let deadline = Instant::now().checked_add(spec.limits.setup);
        start_with_retries(deadline, std::thread::sleep, || self.start_once(spec))
    }

    fn copy_in(
        &self,
        id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn Read,
    ) -> Result<(), RuntimeError> {
        let live = self.live(id)?;
        self.tokio.block_on(until_destroyed(&live, async {
            let mut handle = spawn(&live, &copy_in_command(what), true).await?;
            let stdin = handle
                .take_stdin()
                .ok_or_else(|| RuntimeError::new("copy-in has no stdin"))?;
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = archive
                    .read(&mut buf)
                    .map_err(|e| RuntimeError::new(format!("cannot read the archive: {e}")))?;
                if n == 0 {
                    break;
                }
                stdin
                    .write(&buf[..n])
                    .await
                    .map_err(err("cannot stream the archive into the box"))?;
            }
            stdin
                .close()
                .await
                .map_err(err("cannot finish the copy-in"))?;
            let (code, _, stderr) = collect(&mut handle, 0).await?;
            check("copy-in", code, &stderr)?;
            if matches!(what, CopyIn::Toolchain(_)) {
                live.has_toolchains.store(true, Ordering::Release);
            }
            Ok(())
        }))
    }

    fn exec(
        &self,
        id: &BoxId,
        command: &AgentCommand,
        activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        let live = self.live(id)?;
        let mut destroyed = live.destroyed.subscribe();
        self.tokio.block_on(async {
            if *destroyed.borrow_and_update() {
                return Err(RuntimeError::new("the box was destroyed"));
            }
            let service = live.host_service.as_ref();
            let command = if live.has_toolchains.load(Ordering::Acquire) {
                agent_command_with_toolchains(command, service)
            } else {
                agent_command(command, service)
            };
            let mut handle = spawn(&live, &command, false).await?;
            loop {
                tokio::select! {
                    event = handle.recv() => match event {
                        // Agent output is not kept (it is guest-controlled); it only counts as
                        // a sign of life for the idle limit.
                        Some(ExecEvent::Stdout(_) | ExecEvent::Stderr(_)) => activity.touch(),
                        Some(ExecEvent::Exited { code }) => return Ok(ExecResult { exit_code: code }),
                        Some(ExecEvent::Failed(e)) => {
                            return Err(RuntimeError::new(format!("the agent command failed to run: {e:?}")));
                        }
                        Some(_) => {}
                        None => return Err(RuntimeError::new("the agent command ended without an exit status")),
                    },
                    _ = destroyed.changed() => {
                        let _ = handle.kill().await;
                        return Err(RuntimeError::new("the box was destroyed"));
                    }
                }
            }
        })
    }

    fn collect_patch(&self, id: &BoxId, limit_bytes: u64) -> Result<UntrustedPatch, RuntimeError> {
        let live = self.live(id)?;
        let max = usize::try_from(limit_bytes.saturating_add(1)).unwrap_or(usize::MAX);
        self.tokio.block_on(async {
            let mut handle = spawn(&live, &collect_patch_command(), false).await?;
            let (code, stdout, stderr) = collect(&mut handle, max).await?;
            if stdout.len() >= max {
                // Oversize: the validator rejects it by its length; the rest is never read.
                return Ok(UntrustedPatch::new(stdout));
            }
            check("patch collection", code, &stderr)?;
            Ok(UntrustedPatch::new(stdout))
        })
    }

    fn runtime_log(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        let name = box_name(id)?;
        let path = runtime_log_path(&self.home_of(name)?, name);
        let bytes = std::fs::read(&path).map_err(|e| {
            RuntimeError::new(format!(
                "cannot read the runtime log {}: {e}",
                path.display()
            ))
        })?;
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn secret_violations(&self, id: &BoxId) -> Result<Vec<SecretViolation>, RuntimeError> {
        let live = self.live(id)?;
        if live.secrets.is_empty() {
            return Ok(Vec::new());
        }
        let lines = self.runtime_log(id)?;
        Ok(parse_secret_violations(&lines, &live.secrets))
    }

    fn login_state(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        let live = self.live(id)?;
        self.tokio.block_on(until_destroyed(&live, async {
            let mut handle = spawn(&live, &login_state_command(), false).await?;
            let (code, stdout, stderr) = collect(&mut handle, LOGIN_STATE_OUTPUT).await?;
            if stdout.len() >= LOGIN_STATE_OUTPUT {
                // More hits than fit: still login state; report what was read.
                return Ok(parse_login_state(&stdout));
            }
            check("login state scan", code, &stderr)?;
            Ok(parse_login_state(&stdout))
        }))
    }

    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
        let boxes = self.installation.boxes()?;
        let abandoned = abandoned_boxes(&boxes).map_err(|e| {
            RuntimeError::new(format!(
                "cannot list the box homes in {}: {e}",
                boxes.display()
            ))
        })?;
        let live = self.boxes.lock().unwrap_or_else(|e| e.into_inner());
        Ok(abandoned
            .into_iter()
            .filter(|id| !live.contains_key(id.as_str()))
            .collect())
    }

    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
        let name = box_name(id)?;
        let boxes = self.installation.boxes()?;
        // The same for every process, however it was told the way to it.
        let boxes = boxes
            .canonicalize()
            .or_else(|_| std::path::absolute(&boxes))
            .map_err(|e| RuntimeError::new(format!("cannot resolve {}: {e}", boxes.display())))?;
        Ok(box_home(&boxes, name))
    }

    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
        let name = box_name(id)?.to_owned();
        if let Some(live) = self
            .boxes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name)
        {
            live.destroyed.send_replace(true);
        }
        let boxes = self.installation.boxes()?;
        let home = box_home(&boxes, &name);
        if home.exists() {
            destroy_home(&self.tokio, &self.installation, &name, &home)?;
        }
        // Last: until the home is gone, the lock file marks it for the next startup cleanup.
        let lock = box_lock(&boxes, &name);
        match std::fs::remove_file(&lock) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(RuntimeError::new(format!(
                "cannot remove {}: {e}",
                lock.display()
            ))),
        }
    }
}

/// Runs `step` on the box `live` until it finishes or the box is destroyed from another thread,
/// so that a host-side limit can always end a setup step (#24). `exec` follows the same rule.
async fn until_destroyed<T>(
    live: &LiveBox,
    step: impl std::future::Future<Output = Result<T, RuntimeError>>,
) -> Result<T, RuntimeError> {
    let mut destroyed = live.destroyed.subscribe();
    if *destroyed.borrow_and_update() {
        return Err(RuntimeError::new("the box was destroyed"));
    }
    tokio::select! {
        result = step => result,
        _ = destroyed.changed() => Err(RuntimeError::new("the box was destroyed")),
    }
}

/// Destroys the sandbox `name` in its runtime home `home` and removes the home. Waits for a box
/// that is just ending.
fn destroy_home(
    tokio: &tokio::runtime::Runtime,
    installation: &RuntimeInstallation,
    name: &str,
    home: &Path,
) -> Result<(), RuntimeError> {
    // As it was created: a leftover home shows it.
    let image_cache = if own_image_cache(home).exists() {
        ImageCache::OfTheBox
    } else {
        ImageCache::Shared
    };
    let context = installation.box_context(home, image_cache)?;
    destroy_once_ended(ENDING, || {
        tokio.block_on(async {
            let sandbox = match context.sandboxes().get(name).await {
                Ok(sandbox) => sandbox,
                Err(MicrosandboxError::SandboxNotFound(_)) => return Ok(()),
                Err(e) => {
                    return Err(destroy_failure(&format!("cannot look up box {name}"), e));
                }
            };
            let options = DestroyOptions {
                force: true,
                timeout: STOP_TIMEOUT,
            };
            match sandbox.destroy_with(options).await {
                Ok(()) | Err(MicrosandboxError::SandboxNotFound(_)) => Ok(()),
                Err(e) => Err(destroy_failure(&format!("cannot destroy box {name}"), e)),
            }
        })
    })?;
    drop(context);
    // The whole runtime home goes: catalog (with its WAL and free pages), secret store, logs,
    // sandbox directory, TLS CA (INV-23).
    match std::fs::remove_dir_all(home) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RuntimeError::new(format!(
            "cannot remove {}: {e}",
            home.display()
        ))),
    }
}

/// The failure of one attempt to destroy a box, in the words of `context`.
fn destroy_failure(context: &str, error: MicrosandboxError) -> DestroyError {
    let unclear = may_be_ending(&error);
    let error = err(context)(error);
    if unclear {
        DestroyError::MayBeEnding(error)
    } else {
        DestroyError::Final(error)
    }
}

/// Whether the failure to destroy a box may only mean that the box's process is ending.
fn may_be_ending(error: &MicrosandboxError) -> bool {
    match error {
        // `Runtime` is the SDK's general error, so its text has to tell. `binary_l2` fails when a
        // new version words it differently.
        MicrosandboxError::Runtime(reason) => [
            "cannot prove runtime ownership",
            "has not finished releasing resources after kill",
            "runtime is still exiting",
        ]
        .iter()
        .any(|sign| reason.contains(sign)),
        // A runtime that goes away resets a connection to its endpoint that it never accepted.
        MicrosandboxError::Io(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
        _ => false,
    }
}

/// Creates `dir` (and missing parents), readable by the CLI user only.
fn create_private_dir(dir: &Path) -> Result<(), RuntimeError> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| RuntimeError::new(format!("cannot create {}: {e}", dir.display())))
}

/// Waits for `handle` to exit, keeping at most `max_stdout` bytes of stdout (killing the command
/// once it wrote more) and the start of stderr.
async fn collect(
    handle: &mut ExecHandle,
    max_stdout: usize,
) -> Result<(i32, Vec<u8>, String), RuntimeError> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    while let Some(event) = handle.recv().await {
        match event {
            ExecEvent::Stdout(data) => {
                let room = max_stdout.saturating_sub(stdout.len());
                stdout.extend_from_slice(&data[..data.len().min(room)]);
                if stdout.len() >= max_stdout && max_stdout > 0 {
                    let _ = handle.kill().await;
                    return Ok((-1, stdout, String::new()));
                }
            }
            ExecEvent::Stderr(data) => {
                let room = STDERR_QUOTE.saturating_sub(stderr.len());
                stderr.extend_from_slice(&data[..data.len().min(room)]);
            }
            ExecEvent::Exited { code } => return Ok((code, stdout, quote(&stderr))),
            ExecEvent::Failed(e) => {
                return Err(RuntimeError::new(format!("command failed to run: {e:?}")));
            }
            _ => {}
        }
    }
    Err(RuntimeError::new("command ended without an exit status"))
}

/// Guest-written text, safe to put into an error message: printable characters only.
fn quote(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| if c.is_control() && c != '\n' { '?' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn check(what: &str, code: i32, stderr: &str) -> Result<(), RuntimeError> {
    if code == 0 {
        Ok(())
    } else {
        Err(RuntimeError::new(format!(
            "{what} exited with {code} in the box: {stderr}"
        )))
    }
}

#[cfg(test)]
mod ending_tests {
    use std::io;

    use super::*;

    fn io_error(kind: io::ErrorKind) -> MicrosandboxError {
        MicrosandboxError::Io(io::Error::new(
            kind,
            "connect to runtime endpoint agent.sock",
        ))
    }

    /// The listener of a runtime that is going away resets a connection it has not accepted
    /// (#161).
    #[test]
    fn a_box_whose_endpoint_resets_the_connection_may_be_ending() {
        assert!(may_be_ending(&io_error(io::ErrorKind::ConnectionReset)));
    }

    /// The runtime's own waits for a killed box can run out before the box is gone.
    #[test]
    fn a_box_that_outlasts_the_runtimes_own_wait_may_be_ending() {
        for reason in [
            r#"sandbox "x" runtime has not finished releasing resources after kill"#,
            r#"sandbox "x" runtime is still exiting"#,
        ] {
            assert!(
                may_be_ending(&MicrosandboxError::Runtime(reason.into())),
                "{reason}"
            );
        }
    }

    #[test]
    fn any_other_failure_to_destroy_is_final() {
        assert!(!may_be_ending(&io_error(io::ErrorKind::PermissionDenied)));
        assert!(!may_be_ending(&MicrosandboxError::Runtime(
            "refused".into()
        )));
    }
}

#[cfg(test)]
mod secret_store_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use microsandbox::SecretStoreSource;

    use super::*;

    #[test]
    fn a_box_keeps_its_secrets_below_its_own_home() {
        // It wins over the choice this test is about, and a test cannot unset it (`unsafe`).
        assert!(
            std::env::var_os("MSB_SECRET_STORE").is_none(),
            "run this test without MSB_SECRET_STORE in the environment"
        );
        let home = std::env::temp_dir().join(format!("microbox-store-{}", std::process::id()));
        let context = RuntimeInstallation::new(RuntimeSource::Host)
            .context_at(&home, Some(&home.join("cache")))
            .unwrap();
        let status = context.secret_store_status().unwrap();
        assert_eq!(status.mode, SecretStoreMode::File);
        assert_eq!(status.file_dir, Some(home.join("secrets")));
        check_secret_store(&status, &home).unwrap();
        assert!(!home.exists(), "setting up the context wrote to the disk");
    }

    /// Otherwise each box leaves a file in `/dev/shm`, because each has a home of its own.
    /// `binary_l2` looks for it after a real box.
    #[test]
    fn a_box_keeps_its_metrics_below_its_own_home() {
        let context = RuntimeInstallation::new(RuntimeSource::Host)
            .context_at(Path::new("/msb/mb/01234567"), None)
            .unwrap();
        assert!(context.config().runtime.private_metrics);
    }

    #[test]
    fn a_secret_store_outside_the_home_of_the_box_is_refused() {
        let home = Path::new("/msb/mb/0123456789abcdef");
        let status = |mode, file_dir: Option<&str>| SecretStoreStatus {
            mode,
            source: SecretStoreSource::Env,
            source_path: None,
            file_dir: file_dir.map(PathBuf::from),
        };
        for elsewhere in [
            status(SecretStoreMode::Keyring, None),
            status(SecretStoreMode::File, None),
            status(SecretStoreMode::File, Some("/msb/secrets")),
        ] {
            let error = check_secret_store(&elsewhere, home).unwrap_err();
            assert!(error.to_string().contains("MSB_SECRET_STORE"), "{error}");
        }
    }
}

/// How the SDK's real image cache gets an image: which failures of a download are tried again,
/// against a registry on the loopback, and that an image from the image store needs none.
/// Here and not under `tests/`, because only this module may name the SDK (ADR-0002).
/// The start of a box itself needs KVM: `binary_l2` breaks off the download of a real run.
#[cfg(test)]
mod download_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicUsize;

    use microsandbox_image::{GlobalCache, Platform, PullOptions, Reference, Registry};

    use super::*;

    /// How the registry answers a request for the layer.
    #[derive(Debug, Clone, Copy)]
    enum Layer {
        Whole,
        /// Only what the request asks for with `Range`.
        Rest,
        /// Half of it, then the connection ends.
        Half,
        /// Another content of the same length.
        Changed,
        /// This HTTP status.
        Status(u16),
    }

    /// An image of one layer in a registry that speaks plain HTTP. The answers to the first
    /// requests for the layer are `script`; every later one is the last of them.
    struct TestRegistry {
        dir: PathBuf,
        port: u16,
        manifest: String,
        layer_requests: Arc<AtomicUsize>,
    }

    fn sha256(bytes: &[u8]) -> String {
        let mut child = Command::new("sha256sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        let hex = String::from_utf8(output.stdout).unwrap();
        format!("sha256:{}", hex.split(' ').next().unwrap())
    }

    /// The layer, the config and the manifest of an image with one file. Works below `dir`.
    fn test_image(dir: &Path) -> (Vec<u8>, String, String) {
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::write(dir.join("root/file"), vec![b'x'; 256 * 1024]).unwrap();
        let tar = Command::new("tar")
            .arg("-C")
            .arg(dir.join("root"))
            .args(["-cf", "-", "file"])
            .output()
            .unwrap();
        assert!(tar.status.success(), "{tar:?}");
        let layer = tar.stdout;
        let platform = Platform::host_linux();
        let config = serde_json::json!({
            "architecture": platform.arch.to_string(),
            "os": "linux",
            "config": {},
            "rootfs": { "type": "layers", "diff_ids": [sha256(&layer)] },
        })
        .to_string();
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": sha256(config.as_bytes()),
                "size": config.len(),
            },
            "layers": [{
                "mediaType": "application/vnd.oci.image.layer.v1.tar",
                "digest": sha256(&layer),
                "size": layer.len(),
            }],
        })
        .to_string();
        (layer, config, manifest)
    }

    /// The head of the next request, in lower case.
    fn request_head(stream: &mut TcpStream) -> Option<String> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            head.push(byte[0]);
        }
        Some(String::from_utf8(head).ok()?.to_lowercase())
    }

    impl TestRegistry {
        fn start(label: &str, script: &[Layer]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("microbox-pull-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let (layer, config, manifest) = test_image(&dir);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let layer_requests = Arc::new(AtomicUsize::new(0));
            let registry = Self {
                dir,
                port,
                manifest: sha256(manifest.as_bytes()),
                layer_requests: Arc::clone(&layer_requests),
            };
            let layer_path = format!("/blobs/{}", sha256(&layer));
            let script = script.to_vec();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let Some(head) = request_head(&mut stream) else {
                        continue;
                    };
                    let path = head.split(' ').nth(1).unwrap();
                    let json = "application/vnd.oci.image.manifest.v1+json";
                    let mut status = 200;
                    let (kind, whole, sent) = if path.contains("/manifests/") {
                        let body = manifest.as_bytes().to_vec();
                        (json, body.len(), body)
                    } else if path.ends_with(&layer_path) {
                        let n = layer_requests.fetch_add(1, Ordering::SeqCst);
                        let mut body = layer.clone();
                        match script[n.min(script.len() - 1)] {
                            Layer::Whole => {}
                            Layer::Rest => {
                                let (_, range) = head.split_once("range: bytes=").unwrap();
                                let from: usize = range.split('-').next().unwrap().parse().unwrap();
                                assert!(from > 0, "nothing to resume");
                                status = 206;
                                body.drain(..from);
                            }
                            Layer::Half => body.truncate(layer.len() / 2),
                            Layer::Changed => body[1000] ^= 1,
                            Layer::Status(code) => {
                                status = code;
                                body = vec![b'-'; layer.len()];
                            }
                        }
                        let whole = if status == 206 {
                            body.len()
                        } else {
                            layer.len()
                        };
                        ("application/octet-stream", whole, body)
                    } else if path.contains("/blobs/") {
                        let body = config.as_bytes().to_vec();
                        ("application/octet-stream", body.len(), body)
                    } else {
                        ("text/plain", 0, Vec::new())
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Answer\r\nContent-Type: {kind}\r\n\
                         Content-Length: {whole}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(&sent);
                }
            });
            registry
        }

        /// Downloads the image the way the SDK does when it creates a sandbox.
        fn pull(&self, insecure: bool) -> Result<(), StartError> {
            let host = format!("127.0.0.1:{}", self.port);
            let reference: Reference = format!("{host}/test/image@{}", self.manifest)
                .parse()
                .unwrap();
            let cache = GlobalCache::new(&self.dir.join("cache")).unwrap();
            let mut registry = Registry::builder(Platform::host_linux(), cache);
            if insecure {
                registry = registry.add_insecure_registries(vec![host]);
            }
            let registry = registry.build().unwrap();
            let tokio = tokio::runtime::Runtime::new().unwrap();
            tokio
                .block_on(registry.pull(&reference, &PullOptions::default()))
                .map(|_| ())
                .map_err(|e| creation_failed(e.into()))
        }

        /// [`Self::pull`] under the rules of a box start, without the pauses.
        fn start_box(&self) -> Result<(), RuntimeError> {
            start_with_retries(None, |_| (), || self.pull(true))
        }

        fn layer_requests(&self) -> usize {
            self.layer_requests.load(Ordering::SeqCst)
        }
    }

    impl Drop for TestRegistry {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_layer_that_breaks_off_once_is_downloaded_again() {
        let registry = TestRegistry::start("once", &[Layer::Half, Layer::Whole]);
        assert_eq!(registry.start_box(), Ok(()));
        assert_eq!(registry.layer_requests(), 2);
    }

    #[test]
    fn the_next_attempt_goes_on_where_the_layer_broke_off() {
        let registry = TestRegistry::start("resume", &[Layer::Half, Layer::Rest]);
        assert_eq!(registry.start_box(), Ok(()));
        assert_eq!(registry.layer_requests(), 2);
    }

    #[test]
    fn a_layer_that_always_breaks_off_is_tried_three_times() {
        let registry = TestRegistry::start("always", &[Layer::Half]);
        let error = registry.start_box().unwrap_err().to_string();
        // The message of issue 101, now with its cause and the number of attempts.
        assert!(
            error.starts_with("cannot create the box: image error: error decoding response body: "),
            "{error}"
        );
        assert!(error.contains("3 attempts"), "{error}");
        assert_eq!(registry.layer_requests(), 3);
    }

    #[test]
    fn a_layer_with_a_wrong_digest_is_never_tried_again() {
        let registry = TestRegistry::start("digest", &[Layer::Changed, Layer::Whole]);
        let error = registry.start_box().unwrap_err().to_string();
        assert!(error.to_lowercase().contains("digest"), "{error}");
        assert_eq!(registry.layer_requests(), 1);
    }

    #[test]
    fn a_wrong_digest_after_a_broken_download_ends_the_start() {
        let registry =
            TestRegistry::start("then-digest", &[Layer::Half, Layer::Changed, Layer::Whole]);
        let error = registry.start_box().unwrap_err().to_string();
        assert!(error.to_lowercase().contains("digest"), "{error}");
        assert_eq!(registry.layer_requests(), 2);
    }

    #[test]
    fn a_refusal_of_the_registry_is_never_tried_again() {
        for status in [401, 403, 404] {
            let registry =
                TestRegistry::start(&status.to_string(), &[Layer::Status(status), Layer::Whole]);
            let error = registry.start_box().unwrap_err().to_string();
            assert!(!error.contains("attempt"), "{status}: {error}");
            assert_eq!(registry.layer_requests(), 1, "{status}: {error}");
        }
    }

    #[test]
    fn a_passing_error_of_the_registry_is_tried_again_by_the_runtime() {
        for status in [429, 500, 503] {
            let registry =
                TestRegistry::start(&status.to_string(), &[Layer::Status(status), Layer::Whole]);
            assert_eq!(registry.start_box(), Ok(()), "{status}");
            assert_eq!(registry.layer_requests(), 2, "{status}");
        }
    }

    #[test]
    fn an_error_of_the_registry_that_stays_ends_the_start() {
        let registry = TestRegistry::start("stays", &[Layer::Status(503)]);
        let error = registry.start_box().unwrap_err().to_string();
        // The runtime's own six requests, and no new box for them.
        assert!(!error.contains("attempt"), "{error}");
        assert_eq!(registry.layer_requests(), 6, "{error}");
    }

    #[test]
    fn a_registry_that_hangs_up_may_be_tried_again() {
        let mut registry = TestRegistry::start("hangs-up", &[Layer::Whole]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        registry.port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || listener.incoming().for_each(drop));
        let error = registry.pull(true).unwrap_err();
        assert!(
            matches!(error, StartError::DownloadBrokeOff(_)),
            "{error:?}"
        );
    }

    #[test]
    fn a_certificate_that_does_not_verify_starts_no_new_box() {
        let mut registry = TestRegistry::start("certificate", &[Layer::Whole]);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        // The tests enable no other provider, and this server only has to be refused.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        registry.port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                let conn = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let _ = tls.read(&mut [0u8; 1024]);
            }
        });
        let error = registry.pull(false).unwrap_err();
        assert!(matches!(error, StartError::Final(_)), "{error:?}");
        // The runtime takes it for a connection that cannot be made and repeats it itself: six
        // times for the login and six for the manifest. No connection ever gets through.
        assert_eq!(connections.load(Ordering::SeqCst), 12, "{error:?}");
    }

    /// A box home whose own image cache holds the archive of [`test_image`] from an image store.
    struct StoredImage {
        dir: PathBuf,
        reference: String,
        archive: ImageArchive,
        context: LocalContext,
    }

    impl StoredImage {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("microbox-stored-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (layer, config, manifest) = test_image(&dir);
            // A host that answers nothing: only the store can serve the image.
            let reference = format!("127.0.0.1:1/test/image@{}", sha256(manifest.as_bytes()));
            let image = microbox::ImageRef::parse(&reference).unwrap();
            let store = microbox::ImageStore::new(dir.join("store"));
            let blobs = store.entry(&image).join("blobs/sha256");
            std::fs::create_dir_all(&blobs).unwrap();
            for content in [&layer[..], config.as_bytes(), manifest.as_bytes()] {
                let digest = sha256(content);
                std::fs::write(blobs.join(digest.strip_prefix("sha256:").unwrap()), content)
                    .unwrap();
            }
            let archive = store
                .archive(&image, &dir.join("state"), &microbox::RunId::generate())
                .unwrap();
            let home = dir.join("home");
            // As `box_context`, without the runtime's binaries, which L1 does not have.
            let context = LocalContext::builder()
                .home(&home)
                .cache_dir(own_image_cache(&home))
                .build()
                .unwrap();
            Self {
                dir,
                reference,
                archive,
                context,
            }
        }

        fn load(&self, reference: &str) -> Result<(), RuntimeError> {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(load_archive(&self.context, &self.archive, reference))
        }

        /// What the SDK does with the image when it creates a sandbox under `PullPolicy::Never`.
        fn is_cached(&self) -> bool {
            let cache = GlobalCache::new(&self.context.cache_dir()).unwrap();
            let registry = Registry::builder(Platform::host_linux(), cache)
                .build()
                .unwrap();
            let options = PullOptions {
                pull_policy: microsandbox_image::PullPolicy::Never,
                ..PullOptions::default()
            };
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(registry.pull(&self.reference.parse().unwrap(), &options))
                .is_ok()
        }
    }

    impl Drop for StoredImage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_stored_image_is_ready_in_the_box_home_without_a_registry() {
        let stored = StoredImage::new("load");
        assert!(!stored.is_cached());
        assert_eq!(stored.load(&stored.reference), Ok(()));
        assert!(stored.is_cached());
    }

    #[test]
    fn a_stored_image_with_another_digest_than_the_pinned_one_does_not_load() {
        let stored = StoredImage::new("other");
        let other = format!("127.0.0.1:1/test/image@sha256:{:064}", 1);
        assert!(stored.load(&other).is_err());
    }

    /// What `msb` 0.8.7 does first, before its log goes to a file: it raises the limit of open
    /// files and says so, at the log level that the events need. Then it fails, as without KVM.
    const TALKATIVE_MSB: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "msb 0.8.7"; exit ;;
  __launch-protocol) echo '{"protocols":[2,1],"header_fields":true,"nested_virt":false,"protected_guest_state":true}'; exit ;;
esac
want=$(ulimit -Hn)
if [ "$want" = unlimited ] || [ "$want" -gt 1048576 ]; then want=1048576; fi
if [ "$(ulimit -Sn)" -lt "$want" ]; then
  echo "DEBUG microsandbox_runtime::runner::vm: raised RLIMIT_NOFILE from=$(ulimit -Sn) to=$want" >&2
fi
echo "sandbox error: what the user has to see" >&2
exit 1
"#;

    /// Set for the process that starts a box: the directory of the stand-in runtime.
    const TALKS: &str = "MICROBOX_TEST_TALKS";

    /// What the other test runs, in a process of its own: its stderr is the user's terminal.
    #[test]
    fn starts_a_box_with_a_runtime_that_talks() {
        let Some(dir) = std::env::var_os(TALKS).map(PathBuf::from) else {
            return;
        };
        let stored = StoredImage::new("talks");
        let adapter =
            MicrosandboxRuntime::with_private_copy(dir.join("msb"), dir.join("home")).unwrap();
        let spec = BoxSpec {
            image: microbox::BootImage::Stored {
                image: microbox::ImageRef::parse(&stored.reference).unwrap(),
                archive: stored.archive.clone(),
            },
            policy: microbox::EffectivePolicy::build(&[], None).unwrap(),
            secrets: Vec::new(),
            limits: microbox::Limits::default(),
        };
        println!("refused: {}", adapter.start(&spec).unwrap_err());
        let left = rustix::process::getrlimit(rustix::process::Resource::Nofile).current;
        assert_eq!(
            left,
            Some(1024),
            "what microbox starts later inherits this limit"
        );
    }

    /// The runtime shares stderr with microbox until its log goes to a file.
    #[test]
    fn a_start_shows_errors_of_the_runtime_but_not_its_debug_output() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("mb-talks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let msb = dir.join("msb");
        std::fs::write(&msb, TALKATIVE_MSB).unwrap();
        std::fs::set_permissions(&msb, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("libkrunfw.so.5.6.1"), "dummy").unwrap();

        // A usual shell: the limit is lower than it may be.
        let output = Command::new("sh")
            .args(["-c", "ulimit -Sn 1024 && exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("sdk::download_tests::starts_a_box_with_a_runtime_that_talks")
            .env(TALKS, &dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{output:?}");
        assert!(
            shown.contains("what the user has to see"),
            "the runtime did not start: {output:?}"
        );
        assert!(!shown.contains("DEBUG"), "{shown}");
    }
}

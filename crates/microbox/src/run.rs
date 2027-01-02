//! The run lifecycle: events, policy, preflight, cleanup of leftovers, a parallel slot, workspace,
//! `pre-start` hooks, start, copy-in, supervised exec, patch, egress events, destroy,
//! `on-violation` hooks.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::agent::{self, AgentBundle, AgentBundleRejection, VerifiedAgent};
use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::hooks::{self, HookCommand, HookKind, Verdict};
use crate::image::{BootImage, ImageRejection, ImageRequest, ResolveError, SIGNATURE_IDENTITY};
use crate::lifecycle::{self, Ended, RunningBox, Slot};
use crate::limits::{LimitKind, Limits};
use crate::login_state::{self, LoginStateLocation};
use crate::outcome::{RunOutcome, RunStatus};
use crate::owner_lock::OwnerLock;
use crate::packages::{self, PackagesRejection, PrepareError, PreparedPackages};
use crate::patch::{UntrustedPatch, validate_patch};
use crate::policy::{BaseCommit, EffectivePolicy, PolicyRequest};
use crate::preflight::{self, KvmProbe, PINNED_RUNTIME_VERSION};
use crate::runtime::{BoxId, BoxSpec, CopyIn, SandboxRuntime};
use crate::secrets::{Redactor, SecretProviders};
use crate::toolchain::{self, FetchError, ToolchainRejection, ToolchainSupply, VerifiedBundle};
use crate::workspace::{self, Workspace};

/// Everything one run needs from its caller.
#[derive(Debug, Clone)]
pub struct RunRequest {
    /// What the agent runs inside the box.
    pub task: crate::runtime::AgentCommand,
    /// Profiles and base commit the effective policy is built from.
    pub policy: PolicyRequest,
    /// Directory that receives the run's JSONL event file (`<run_id>.jsonl`).
    pub events_dir: PathBuf,
    /// The KVM check. Always `/dev/kvm` in the CLI.
    pub kvm: KvmProbe,
    /// Where the values of the policy's secrets come from on this host.
    pub secrets: SecretProviders,
    /// Host-wide state directory: running boxes and parallel slots. Every run on a host, and
    /// `stop --all`, must use the same one.
    pub state_dir: PathBuf,
    /// Base limits of this run (the spec defaults in the CLI); the effective policy may narrow
    /// them, or raise them with a `reason`.
    pub limits: Limits,
    /// Where the workspace comes from.
    pub workspace: WorkspaceRequest,
    /// How long each hook may run before it is killed and counts as failed. The CLI uses
    /// [`crate::DEFAULT_HOOK_TIMEOUT`].
    pub hook_timeout: Duration,
    /// Which image to boot, the pinned digests and the signature check (INV-02).
    pub image: ImageRequest,
    /// Where the toolchains the policy names come from (INV-04).
    pub toolchains: ToolchainSupply,
    /// A folder of packages the caller has already downloaded and checked, copied into the box
    /// (INV-05). Only the caller of a run names it; a policy has no key for it.
    pub packages: Option<PathBuf>,
    /// The agent the image does not bring itself (INV-06). `None` leaves the box with what is in
    /// its image. Only the caller of a run chooses it; a policy has no key for it.
    pub agent: Option<AgentBundle>,
}

/// The base commit the workspace is built from, and where its worktree lives during the run.
#[derive(Debug, Clone)]
pub struct WorkspaceRequest {
    /// Repository and revision of the base commit. Only the committed tree is used, never the
    /// developer's working tree (INV-30).
    pub base: BaseCommit,
    /// Directory that holds per-run worktrees (`<worktrees_dir>/<run_id>`), removed after the run.
    pub worktrees_dir: PathBuf,
}

/// Executes one run against `runtime`.
///
/// Order: open the event file (tagged throughout for a `--dev-image`), refuse a dev image in CI,
/// load the effective policy, record `run_started`, look up the pinned toolchains, preflight,
/// load the secrets, destroy leftovers of earlier runs, resolve the pinned image digest and check
/// its signature identity, take the run's own copy of the packages, scanned for login state,
/// fetch and check the toolchain bundles and the agent bundle, wait for a parallel slot, create
/// and record the workspace and scan it, run the `pre-start` hooks, start the box, copy the
/// toolchains, the agent bundle, the packages and the workspace in, run the agent under the wall-clock and idle
/// limits, collect the patch of a successful agent, record egress events, destroy the box, notify
/// the `on-violation` hooks, remove the workspace, validate the patch against the patch size
/// limit, record `run_finished`. From the secrets on, every event, every hook input and the
/// returned outcome pass the redactor (INV-22).
///
/// A run that cannot record events, whose policy is rejected, whose secrets cannot be loaded,
/// whose image, packages, toolchain or agent bundle is refused or whose `pre-start` hook does not
/// continue starts no box. The box and the workspace are removed on every exit path after their
/// creation, a panic included. A run that hits a limit collects no patch.
pub fn run(mut request: RunRequest, runtime: &dyn SandboxRuntime) -> RunOutcome {
    let started = Instant::now();
    let run_id = RunId::generate();

    let mut log = match EventLog::create(&request.events_dir, &run_id) {
        Ok(log) => log,
        Err(e) => return no_event_record(run_id, &request, e),
    };
    if request.image.is_dev() {
        log.tag_dev_image();
    }
    if let Err(rejection) = request.image.admit() {
        let status = record_image_rejection(&mut log, &request.image, rejection);
        return finish(log, run_id, started, status, None);
    }
    let policy = match EffectivePolicy::resolve(&request.policy) {
        Ok(policy) => policy,
        Err(e) => {
            return finish(log, run_id, started, RunStatus::PolicyRejected(e), None);
        }
    };
    let run_started = Event::RunStarted {
        policy: policy.clone(),
        cli_version: env!("CARGO_PKG_VERSION"),
        pinned_runtime_version: PINNED_RUNTIME_VERSION,
    };
    let run_started = match log.write(&run_started) {
        Ok(record) => record,
        Err(e) => {
            return RunOutcome {
                run_id,
                status: RunStatus::InternalError(format!(
                    "cannot write event file {}: {e}",
                    log.path().display()
                )),
                events_file: Some(log.path().to_path_buf()),
                patch_file: None,
                warnings: Vec::new(),
            };
        }
    };
    let hooks = RunHooks {
        timeout: request.hook_timeout,
        pre_start: policy.hooks(HookKind::PreStart).to_vec(),
        on_violation: policy.hooks(HookKind::OnViolation).to_vec(),
        run_started,
    };

    let limits = policy.limits_over(request.limits);
    let patch_limit = limits.patch_bytes;
    let mut patch_file = None;
    let mut warnings = Vec::new();
    let mut redactor = Redactor::default();
    let status = 'status: {
        let toolchains = policy.toolchains().iter().map(|e| &e.toolchain);
        let selected = match request.toolchains.select(toolchains) {
            Ok(selected) => selected,
            Err(rejection) => break 'status record_toolchain_rejection(&mut log, rejection),
        };
        if let Err(e) = preflight::check(&request.kvm, runtime) {
            break 'status RunStatus::PreflightFailed(e);
        }
        let secrets = match request.secrets.load(policy.secrets()) {
            Ok(secrets) => secrets,
            Err(e) => break 'status RunStatus::PolicyRejected(e.into()),
        };
        redactor = Redactor::new(&secrets);
        log.set_redactor(redactor.clone());
        // Before anything of this run needs disk: what a killed run left can be what fills it.
        if let Err(e) = lifecycle::cleanup_leftovers(&request.state_dir, runtime) {
            break 'status RunStatus::InternalError(e.to_string());
        }
        if let Err(e) = toolchain::remove_abandoned(&request.state_dir)
            .and_then(|()| agent::remove_abandoned(&request.state_dir))
        {
            break 'status RunStatus::InternalError(format!(
                "cannot remove what an earlier run fetched: {e}"
            ));
        }
        let image = match verify_image(&request, &run_id, &mut log) {
            Ok(image) => image,
            Err(status) => break 'status status,
        };
        let packages = match prepare_packages(
            &request,
            limits.packages_bytes,
            &run_id,
            &redactor,
            &mut log,
        ) {
            Ok(packages) => packages,
            Err(status) => break 'status status,
        };
        let fetched = request
            .toolchains
            .fetch(selected, &request.state_dir, &run_id);
        let toolchains = match record_toolchains(fetched, &mut log) {
            Ok(toolchains) => toolchains,
            Err(status) => break 'status status,
        };
        let agent = match fetch_agent(&request, &run_id, &mut log) {
            Ok(agent) => agent,
            Err(status) => break 'status status,
        };
        let spec = BoxSpec {
            image,
            policy,
            secrets,
            limits,
        };
        let contents = BoxContents {
            spec,
            filling: Filling {
                toolchains,
                agent,
                packages,
            },
        };
        match with_workspace(
            &request,
            &run_id,
            contents,
            runtime,
            &hooks,
            &mut warnings,
            &mut log,
        ) {
            Err(status) => status,
            Ok(patch) => {
                let target = request.events_dir.join(format!("{run_id}.patch"));
                match accept_patch(patch, patch_limit, &target, &mut log) {
                    Ok(file) => {
                        patch_file = file;
                        RunStatus::Succeeded
                    }
                    Err(status) => status,
                }
            }
        }
    }
    .redacted(&redactor);
    let mut outcome = finish(log, run_id, started, status, patch_file);
    outcome.warnings = warnings.iter().map(|w| redactor.redact(w)).collect();
    outcome
}

/// Resolves the image to boot (INV-02) and records the verdict: `image_verified` for a pinned
/// image whose signature identity checked out, `image_unverified` for a `--dev-image`,
/// `image_rejected` otherwise.
fn verify_image(
    request: &RunRequest,
    run_id: &RunId,
    log: &mut EventLog,
) -> Result<BootImage, RunStatus> {
    let image = &request.image;
    let boot = match image.resolve(&request.state_dir, run_id) {
        Ok(boot) => boot,
        Err(ResolveError::Rejected(rejection)) => {
            return Err(record_image_rejection(log, image, rejection));
        }
        Err(ResolveError::Host(e)) => return Err(RunStatus::InternalError(e)),
    };
    let event = match &boot {
        BootImage::Verified(verified)
        | BootImage::Stored {
            image: verified, ..
        } => Event::ImageVerified {
            image: verified.to_string(),
            identity: SIGNATURE_IDENTITY.identity(),
            issuer: SIGNATURE_IDENTITY.issuer(),
        },
        BootImage::Dev(reference) => Event::ImageUnverified {
            image: reference.clone(),
        },
    };
    log.write(&event).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })?;
    Ok(boot)
}

/// Records `image_rejected` and returns the run's status.
fn record_image_rejection(
    log: &mut EventLog,
    image: &ImageRequest,
    rejection: ImageRejection,
) -> RunStatus {
    let event = Event::ImageRejected {
        image: image.requested(),
        reason: rejection.to_string(),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::ImageRejected(rejection),
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// What one box is started with and filled with, besides the workspace.
struct BoxContents {
    spec: BoxSpec,
    filling: Filling,
}

/// What is copied into a box before the workspace. All of it was checked before the box starts.
struct Filling {
    toolchains: Vec<VerifiedBundle>,
    agent: Option<VerifiedAgent>,
    packages: Option<PreparedPackages>,
}

/// Takes the run's own copy of the packages folder, if the caller names one, or records
/// `packages_rejected` (INV-05).
fn prepare_packages(
    request: &RunRequest,
    limit_bytes: u64,
    run_id: &RunId,
    redactor: &Redactor,
    log: &mut EventLog,
) -> Result<Option<PreparedPackages>, RunStatus> {
    let Some(folder) = &request.packages else {
        return Ok(None);
    };
    match packages::prepare(folder, limit_bytes, &request.state_dir, run_id) {
        Ok(packages) => Ok(Some(packages)),
        // Redacted here, before the message for the event escapes the names.
        Err(PrepareError::Rejected(rejection)) => {
            Err(record_packages_rejection(log, rejection.redacted(redactor)))
        }
        Err(PrepareError::LoginState(paths, below)) => Err(login_state_found(
            LoginStateLocation::Packages,
            paths,
            below,
            log,
        )),
        Err(PrepareError::Host(e)) => Err(RunStatus::InternalError(format!(
            "cannot copy the packages below {}: {e}",
            request.state_dir.display()
        ))),
    }
}

/// Records `packages_rejected` and returns the run's status.
fn record_packages_rejection(log: &mut EventLog, rejection: PackagesRejection) -> RunStatus {
    let event = Event::PackagesRejected {
        reason: rejection.to_string(),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::PackagesRejected(rejection),
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// Records `toolchain_verified` for each fetched bundle, or why the run ends (INV-04).
fn record_toolchains(
    fetched: Result<Vec<VerifiedBundle>, FetchError>,
    log: &mut EventLog,
) -> Result<Vec<VerifiedBundle>, RunStatus> {
    let bundles = match fetched {
        Ok(bundles) => bundles,
        Err(FetchError::Rejected(rejection)) => {
            return Err(record_toolchain_rejection(log, rejection));
        }
        Err(FetchError::Host(e)) => return Err(RunStatus::InternalError(e)),
    };
    for bundle in &bundles {
        let event = Event::ToolchainVerified {
            toolchain: bundle.toolchain.to_string(),
            bundle: bundle.image.to_string(),
            identity: SIGNATURE_IDENTITY.identity(),
            issuer: SIGNATURE_IDENTITY.issuer(),
        };
        log.write(&event).map_err(|e| {
            RunStatus::InternalError(format!(
                "cannot write event file {}: {e}",
                log.path().display()
            ))
        })?;
    }
    Ok(bundles)
}

/// Records `toolchain_rejected` and returns the run's status.
fn record_toolchain_rejection(log: &mut EventLog, rejection: ToolchainRejection) -> RunStatus {
    let event = Event::ToolchainRejected {
        toolchain: rejection.toolchain().to_owned(),
        reason: rejection.to_string(),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::ToolchainRejected(rejection),
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// Takes the run's own copy of the agent bundle, if the caller chose one, and records
/// `agent_bundle_verified`, or why the run ends (INV-06).
fn fetch_agent(
    request: &RunRequest,
    run_id: &RunId,
    log: &mut EventLog,
) -> Result<Option<VerifiedAgent>, RunStatus> {
    let Some(bundle) = &request.agent else {
        return Ok(None);
    };
    let agent = match bundle.fetch(&request.state_dir, run_id) {
        Ok(agent) => agent,
        Err(agent::FetchError::Rejected(rejection)) => {
            return Err(record_agent_rejection(log, rejection));
        }
        Err(agent::FetchError::Host(e)) => return Err(RunStatus::InternalError(e)),
    };
    let event = Event::AgentBundleVerified {
        agent: agent.recipe.to_string(),
        url: agent.recipe.url(),
        sha256: agent.recipe.sha256,
    };
    log.write(&event).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })?;
    Ok(Some(agent))
}

/// Records `agent_bundle_rejected` and returns the run's status.
fn record_agent_rejection(log: &mut EventLog, rejection: AgentBundleRejection) -> RunStatus {
    let event = Event::AgentBundleRejected {
        agent: rejection.agent().to_owned(),
        reason: rejection.to_string(),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::AgentBundleRejected(rejection),
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// Records `run_finished` and builds the outcome.
fn finish(
    mut log: EventLog,
    run_id: RunId,
    started: Instant,
    mut status: RunStatus,
    patch_file: Option<PathBuf>,
) -> RunOutcome {
    let run_finished = Event::RunFinished {
        status: status.as_str(),
        exit_code: status.exit_code().code(),
        error: status.error(),
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        denials: log.denials(),
    };
    if let Err(e) = log.write(&run_finished) {
        status = RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ));
    }
    let patch_file = patch_file.filter(|_| matches!(status, RunStatus::Succeeded));
    RunOutcome {
        run_id,
        status,
        events_file: Some(log.path().to_path_buf()),
        patch_file,
        warnings: Vec::new(),
    }
}

fn no_event_record(run_id: RunId, request: &RunRequest, e: std::io::Error) -> RunOutcome {
    RunOutcome {
        run_id,
        status: RunStatus::InternalError(format!(
            "cannot create event file in {}: {e}",
            request.events_dir.display()
        )),
        events_file: None,
        patch_file: None,
        warnings: Vec::new(),
    }
}

/// The hooks of a run and what they receive.
struct RunHooks {
    timeout: Duration,
    pre_start: Vec<HookCommand>,
    on_violation: Vec<HookCommand>,
    /// The `run_started` record as written, the input of every `pre-start` hook.
    run_started: String,
}

/// Runs the `pre-start` hooks in order with the `run_started` record on stdin. The first hook
/// that does not continue (block, failure, timeout) stops the run before a box exists (INV-13).
fn pre_start(hooks: &RunHooks, log: &mut EventLog) -> Result<(), RunStatus> {
    for hook in &hooks.pre_start {
        let result = run_hook(
            HookKind::PreStart,
            hook,
            "run_started",
            &hooks.run_started,
            hooks.timeout,
            log,
        )?;
        if result.verdict != Verdict::Continue {
            return Err(RunStatus::HookBlocked {
                hook: hook.clone(),
                reason: result.reason.unwrap_or_default(),
            });
        }
    }
    Ok(())
}

/// Notifies the `on-violation` hooks of each violation record. Their results are only recorded
/// and never change the run; only a `hook_result` event that cannot be written is an error.
fn notify_violations(
    hooks: &RunHooks,
    violations: &[Violation],
    log: &mut EventLog,
) -> Result<(), String> {
    for violation in violations {
        for hook in &hooks.on_violation {
            let notified = run_hook(
                HookKind::OnViolation,
                hook,
                violation.trigger,
                &violation.record,
                hooks.timeout,
                log,
            );
            if let Err(RunStatus::InternalError(e)) = notified {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Invokes one hook with `record` on stdin and records its `hook_result` event. An event that
/// cannot be written makes the run an internal error.
fn run_hook(
    kind: HookKind,
    hook: &HookCommand,
    trigger: &'static str,
    record: &str,
    timeout: Duration,
    log: &mut EventLog,
) -> Result<hooks::HookResult, RunStatus> {
    let mut input = record.as_bytes().to_vec();
    input.push(b'\n');
    let result = hooks::invoke(hook.command(), &input, timeout);
    let event = Event::HookResult {
        hook: kind.as_str(),
        command: hook.command().to_vec(),
        origin: hook.origin().to_owned(),
        trigger,
        result: result.verdict.as_str(),
        exit_code: result.exit_code,
        reason: result.reason.clone(),
        duration_ms: u64::try_from(result.duration.as_millis()).unwrap_or(u64::MAX),
    };
    match log.write(&event) {
        Ok(_) => Ok(result),
        Err(e) => Err(RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))),
    }
}

/// Waits for a parallel slot, creates the workspace, runs the `pre-start` hooks, drives the box
/// with the workspace and removes the workspace again, whatever happened in between (a panic is
/// covered by the workspace's drop). Returns the collected (still untrusted) patch of a
/// successful agent.
fn with_workspace(
    request: &RunRequest,
    run_id: &RunId,
    contents: BoxContents,
    runtime: &dyn SandboxRuntime,
    hooks: &RunHooks,
    warnings: &mut Vec<String>,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    // Held until box and workspace are gone: declared first, dropped last.
    let _slot = Slot::acquire(&request.state_dir, contents.spec.limits.parallel_boxes)
        .map_err(|e| RunStatus::InternalError(e.to_string()))?;
    let ws = &request.workspace;
    workspace::remove_abandoned_worktrees(&ws.worktrees_dir).map_err(|e| {
        RunStatus::InternalError(format!("cannot remove a leftover workspace: {e}"))
    })?;
    std::fs::create_dir_all(&ws.worktrees_dir).map_err(|e| {
        RunStatus::InternalError(format!("cannot create {}: {e}", ws.worktrees_dir.display()))
    })?;
    // Held while the worktree exists, so that no other run takes it for a leftover.
    let lock_path = workspace::worktree_lock(&ws.worktrees_dir, run_id.as_str());
    let lock = OwnerLock::create(&lock_path).map_err(|e| {
        RunStatus::InternalError(format!("cannot lock {}: {e}", lock_path.display()))
    })?;
    let path = ws.worktrees_dir.join(run_id.as_str());
    let workspace = match Workspace::create(&ws.base.repo, &ws.base.rev, &path) {
        Ok(workspace) => workspace,
        Err(e) => {
            let _ = lock.release();
            return Err(RunStatus::InternalError(format!(
                "cannot create the workspace: {e}"
            )));
        }
    };
    let result = record_workspace(&workspace, log)
        .and_then(|()| record_filters(&workspace, warnings, log))
        .and_then(|()| refuse_login_state(&workspace, log))
        .and_then(|()| pre_start(hooks, log))
        .and_then(|()| drive_box(request, run_id, contents, &workspace, runtime, hooks, log));
    let removed = workspace
        .remove()
        .map_err(|e| e.to_string())
        .and_then(|()| {
            lock.release()
                .map_err(|e| format!("cannot remove {}: {e}", lock_path.display()))
        });
    match removed {
        Ok(()) => result,
        // A worktree left behind is residue of the run (INV-42).
        Err(e) => Err(RunStatus::InternalError(format!(
            "cannot remove the workspace {}: {e}",
            path.display()
        ))),
    }
}

/// Records `workspace_created`: what the patch of this run belongs to.
fn record_workspace(workspace: &Workspace, log: &mut EventLog) -> Result<(), RunStatus> {
    let repository = workspace
        .repository()
        .map_err(|e| RunStatus::InternalError(format!("cannot name the repository: {e}")))?;
    let event = Event::WorkspaceCreated {
        repository: repository.to_string_lossy().into_owned(),
        base_commit: workspace.base().as_str().to_owned(),
    };
    log.write(&event).map(drop).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })
}

/// Records `filters_not_run` when the base commit switches filters on: the box gets those files
/// as git stores them.
fn record_filters(
    workspace: &Workspace,
    warnings: &mut Vec<String>,
    log: &mut EventLog,
) -> Result<(), RunStatus> {
    let filtered = workspace
        .filtered()
        .map_err(|e| RunStatus::InternalError(format!("cannot look for filters: {e}")))?;
    if filtered.paths.is_empty() {
        return Ok(());
    }
    warnings.push(filter_warning(&filtered));
    let event = Event::FiltersNotRun {
        files: filtered.paths.len(),
        paths: filtered
            .paths
            .into_iter()
            .take(login_state::MAX_REPORTED)
            .collect(),
        filters: filtered.filters,
    };
    log.write(&event).map(drop).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })
}

/// What a person reads about `filtered`.
fn filter_warning(filtered: &workspace::Filtered) -> String {
    let filters: Vec<String> = filtered.filters.iter().map(|f| format!("`{f}`")).collect();
    let first = filtered.paths.first().map_or("", String::as_str);
    let more = match filtered.paths.len() {
        0 | 1 => String::new(),
        n => format!(" and {} more file(s)", n - 1),
    };
    let lfs = if filtered.filters.iter().any(|f| f == "lfs") {
        ": of a file in Git LFS it had the pointer, not the content"
    } else {
        ""
    };
    format!(
        "warning: no git filter is run, not {} either. The box had {first}{more} as git stores \
         it{lfs}",
        filters.join(", ")
    )
}

/// Scans the workspace copy for agent login state before any box starts (INV-24).
fn refuse_login_state(workspace: &Workspace, log: &mut EventLog) -> Result<(), RunStatus> {
    let (paths, below) = workspace
        .repo_roots()
        .map_err(|e| e.to_string())
        .and_then(|roots| {
            let paths =
                login_state::scan_checkout(workspace.path(), &roots).map_err(|e| e.to_string())?;
            let below = roots.iter().find_map(|r| login_state::login_state_dir(r));
            Ok((paths, below))
        })
        .map_err(|e: String| {
            RunStatus::InternalError(format!("cannot scan the workspace for login state: {e}"))
        })?;
    record_login_state(LoginStateLocation::Workspace, paths, below, log)
}

/// Records `login_state_found` and refuses the run when `paths` is not empty.
fn record_login_state(
    location: LoginStateLocation,
    paths: Vec<String>,
    below: Option<&'static str>,
    log: &mut EventLog,
) -> Result<(), RunStatus> {
    if paths.is_empty() {
        return Ok(());
    }
    Err(login_state_found(location, paths, below, log))
}

/// Records `login_state_found` with `paths` and returns the run's status.
fn login_state_found(
    location: LoginStateLocation,
    mut paths: Vec<String>,
    below: Option<&'static str>,
    log: &mut EventLog,
) -> RunStatus {
    if paths.len() > login_state::MAX_REPORTED {
        let more = paths.len() - login_state::MAX_REPORTED;
        paths.truncate(login_state::MAX_REPORTED);
        paths.push(format!("… and {more} more"));
    }
    // Whoever filled the workspace or the folder chose the names. No secret value holds a control
    // character, so the redactor still finds one.
    for path in &mut paths {
        *path = path.replace(char::is_control, "?");
    }
    let event = Event::LoginStateFound {
        location: location.as_str(),
        paths: paths.clone(),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::LoginStateFound {
            location,
            paths,
            below,
        },
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// Validates the patch from the box against `limit_bytes`. A valid non-empty patch is written
/// to `target`; a rejected one is recorded as a `patch_rejected` event and dropped.
fn accept_patch(
    patch: UntrustedPatch,
    limit_bytes: u64,
    target: &Path,
    log: &mut EventLog,
) -> Result<Option<PathBuf>, RunStatus> {
    match validate_patch(patch, limit_bytes) {
        Ok(valid) if valid.is_empty() => Ok(None),
        Ok(valid) => {
            write_new(target, valid.as_bytes()).map_err(|e| {
                RunStatus::InternalError(format!("cannot write patch {}: {e}", target.display()))
            })?;
            Ok(Some(target.to_path_buf()))
        }
        Err(rejection) => {
            let event = Event::PatchRejected {
                violations: rejection.violations().to_vec(),
            };
            log.write(&event).map_err(|e| {
                RunStatus::InternalError(format!(
                    "cannot write event file {}: {e}",
                    log.path().display()
                ))
            })?;
            Err(RunStatus::PatchRejected(rejection))
        }
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

/// Starts and tracks the box, copies the filling and the workspace in (box start,
/// image scan and copy-in under the setup limit), runs the agent under the wall-clock and idle limits, collects
/// the patch of a successful agent, records the egress events from the runtime log and destroys
/// the box again, whatever happened in between. The `on-violation` hooks are notified once the
/// box is gone, so they never delay its teardown.
fn drive_box(
    request: &RunRequest,
    run_id: &RunId,
    contents: BoxContents,
    workspace: &Workspace,
    runtime: &dyn SandboxRuntime,
    hooks: &RunHooks,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    let BoxContents { spec, filling } = contents;
    let limits = spec.limits;
    // The setup limit counts from the start request: a slow boot uses it up too (#24).
    let setup_deadline = Instant::now().checked_add(limits.setup).ok_or_else(|| {
        RunStatus::InternalError(format!("setup limit {:?} is too large", limits.setup))
    })?;
    let id = runtime
        .start(&spec)
        .map_err(|e| RunStatus::InternalError(format!("runtime failed to start the box: {e}")))?;
    let mut running = RunningBox::track(&request.state_dir, run_id, id.clone(), runtime)
        .map_err(|e| RunStatus::InternalError(format!("cannot track the box: {e}")))?;

    // On a limit the host destroys the box while the agent still runs: read its log first.
    let mut egress: Option<Result<Vec<Violation>, String>> = None;
    let mut stopped = false;
    let setup = Setup {
        runtime,
        id: &id,
        deadline: setup_deadline,
        limits: &limits,
    };
    let result = match prepare_box(&setup, &mut running, filling, workspace, log, &mut egress) {
        Err(status) => Err(status),
        Ok(()) => {
            let ended = running.supervise(&request.task, &limits, || {
                egress = Some(record_egress_events(runtime, &id, log));
            });
            stopped = matches!(ended, Ended::Stopped);
            agent_result(ended, runtime, &id, &limits, log)
        }
    };

    let egress = match egress {
        Some(recorded) => recorded,
        // `stop --all` destroyed the box; its log is gone with it.
        None if stopped => Ok(Vec::new()),
        None => record_egress_events(runtime, &id, log),
    };
    let (result, violations) = match egress {
        Ok(violations) => (result, violations),
        Err(error) => (Err(first_error(result.err(), error)), Vec::new()),
    };
    let result = destroy_box(running, &id, result);
    match notify_violations(hooks, &violations, log) {
        Ok(()) => result,
        Err(error) => Err(first_error(result.err(), error)),
    }
}

/// What the setup steps of one box share.
struct Setup<'a> {
    runtime: &'a dyn SandboxRuntime,
    id: &'a BoxId,
    /// When the setup limit is used up, counted from the box start request.
    deadline: Instant,
    limits: &'a Limits,
}

/// Copies the verified toolchain bundles into the box, one after the other, and records how long
/// each took. A step of [`prepare_box`].
fn copy_toolchains(
    setup: &Setup<'_>,
    running: &mut RunningBox<'_>,
    toolchains: Vec<VerifiedBundle>,
    log: &mut EventLog,
    egress: &mut Option<Result<Vec<Violation>, String>>,
) -> Result<(), RunStatus> {
    let (runtime, id) = (setup.runtime, setup.id);
    for mut bundle in toolchains {
        let what = CopyIn::Toolchain(&bundle.toolchain);
        let started = Instant::now();
        running
            .within_setup(
                setup.deadline,
                || runtime.copy_in(id, what, &mut bundle.archive),
                || *egress = Some(record_egress_events(runtime, id, log)),
            )
            .map_err(|ended| setup_failure(ended, setup.limits, log))?
            .map_err(|e| {
                RunStatus::InternalError(format!(
                    "runtime failed to copy toolchain {} in: {e}",
                    bundle.toolchain
                ))
            })?;
        let event = Event::ToolchainCopied {
            toolchain: bundle.toolchain.to_string(),
            bytes: bundle.bytes,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        log.write(&event).map_err(|e| {
            RunStatus::InternalError(format!(
                "cannot write event file {}: {e}",
                log.path().display()
            ))
        })?;
    }
    Ok(())
}

/// Copies the agent bundle into the box and records how long that took, or that the run's copy
/// was changed since the check (INV-06). A step of [`prepare_box`]; the copy is gone when it
/// returns.
fn copy_agent(
    setup: &Setup<'_>,
    running: &mut RunningBox<'_>,
    mut agent: VerifiedAgent,
    log: &mut EventLog,
    egress: &mut Option<Result<Vec<Violation>, String>>,
) -> Result<(), RunStatus> {
    let (runtime, id) = (setup.runtime, setup.id);
    let what = CopyIn::Agent(&agent.recipe);
    let started = Instant::now();
    let copied = running
        .within_setup(
            setup.deadline,
            || runtime.copy_in(id, what, &mut agent.archive),
            || *egress = Some(record_egress_events(runtime, id, log)),
        )
        .map_err(|ended| setup_failure(ended, setup.limits, log))?;
    if let Some(rejection) = agent.changed() {
        return Err(record_agent_rejection(log, rejection));
    }
    copied.map_err(|e| {
        RunStatus::InternalError(format!(
            "runtime failed to copy agent bundle {} in: {e}",
            agent.recipe
        ))
    })?;
    let event = Event::AgentBundleCopied {
        agent: agent.recipe.to_string(),
        bytes: agent.recipe.size,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    log.write(&event).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })?;
    Ok(())
}

/// Copies the packages into the box and records how many files and bytes that were. A step of
/// [`prepare_box`]; the host's copy is gone when it returns.
fn copy_packages(
    setup: &Setup<'_>,
    running: &mut RunningBox<'_>,
    mut packages: PreparedPackages,
    log: &mut EventLog,
    egress: &mut Option<Result<Vec<Violation>, String>>,
) -> Result<(), RunStatus> {
    let (runtime, id) = (setup.runtime, setup.id);
    let started = Instant::now();
    running
        .within_setup(
            setup.deadline,
            || runtime.copy_in(id, CopyIn::Packages, &mut packages.archive),
            || *egress = Some(record_egress_events(runtime, id, log)),
        )
        .map_err(|ended| setup_failure(ended, setup.limits, log))?
        .map_err(|e| {
            RunStatus::InternalError(format!("runtime failed to copy the packages in: {e}"))
        })?;
    let event = Event::PackagesCopied {
        files: packages.files,
        bytes: packages.bytes,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    log.write(&event).map_err(|e| {
        RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        ))
    })?;
    Ok(())
}

/// Gets the started box ready for the agent: refuses an image with agent login state before
/// anything goes in (INV-24), then copies the filling and the workspace in. Every step, and a box start that already used up the time, is held to the setup limit: on expiry the egress events are
/// recorded into `egress`, the box is torn down and the run ends with `limit_reached` (#24).
fn prepare_box(
    setup: &Setup<'_>,
    running: &mut RunningBox<'_>,
    filling: Filling,
    workspace: &Workspace,
    log: &mut EventLog,
    egress: &mut Option<Result<Vec<Violation>, String>>,
) -> Result<(), RunStatus> {
    let (runtime, id) = (setup.runtime, setup.id);
    let paths = running
        .within_setup(
            setup.deadline,
            || runtime.login_state(id),
            || *egress = Some(record_egress_events(runtime, id, log)),
        )
        .map_err(|ended| setup_failure(ended, setup.limits, log))?
        .map_err(|e| {
            RunStatus::InternalError(format!(
                "runtime failed to scan the image for login state: {e}"
            ))
        })?;
    record_login_state(LoginStateLocation::Image, paths, None, log)?;
    copy_toolchains(setup, running, filling.toolchains, log, egress)?;
    if let Some(agent) = filling.agent {
        copy_agent(setup, running, agent, log, egress)?;
    }
    if let Some(packages) = filling.packages {
        copy_packages(setup, running, packages, log, egress)?;
    }
    let mut archive = workspace
        .archive()
        .map_err(|e| RunStatus::InternalError(format!("cannot archive the workspace: {e}")))?;
    running
        .within_setup(
            setup.deadline,
            || runtime.copy_in(id, CopyIn::Workspace, &mut archive),
            || *egress = Some(record_egress_events(runtime, id, log)),
        )
        .map_err(|ended| setup_failure(ended, setup.limits, log))?
        .map_err(|e| {
            RunStatus::InternalError(format!("runtime failed to copy the workspace in: {e}"))
        })
}

/// What a setup step that did not return normally means for the run.
fn setup_failure(ended: Ended, limits: &Limits, log: &mut EventLog) -> RunStatus {
    match ended {
        Ended::Limit(kind) => record_limit(kind, limits, log),
        Ended::Panicked(message) => RunStatus::InternalError(format!(
            "runtime panicked while preparing the box: {message}"
        )),
        Ended::Exited(_) | Ended::Stopped => {
            RunStatus::InternalError("the box setup ended unexpectedly".to_owned())
        }
    }
}

/// What the way the agent ended means for the run: the collected patch of an agent that exited
/// 0, otherwise the status. A limit is recorded as `limit_reached` and yields no patch.
fn agent_result(
    ended: Ended,
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    limits: &Limits,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    match ended {
        Ended::Exited(Ok(r)) if r.exit_code == 0 => {
            runtime.collect_patch(id, limits.patch_bytes).map_err(|e| {
                RunStatus::InternalError(format!("runtime failed to collect the patch: {e}"))
            })
        }
        Ended::Exited(Ok(r)) => Err(RunStatus::AgentFailed {
            exit_code: r.exit_code,
        }),
        Ended::Exited(Err(e)) => Err(RunStatus::InternalError(format!(
            "runtime failed to run the agent: {e}"
        ))),
        Ended::Panicked(message) => Err(RunStatus::InternalError(format!(
            "runtime panicked while running the agent: {message}"
        ))),
        Ended::Stopped => Err(RunStatus::InternalError(
            "the box was stopped by `microbox stop --all`".to_owned(),
        )),
        // No patch: the box is gone and partial work is never a result (INV-40).
        Ended::Limit(kind) => Err(record_limit(kind, limits, log)),
    }
}

/// Records `limit_reached` for `kind` and returns the run's status.
fn record_limit(kind: LimitKind, limits: &Limits, log: &mut EventLog) -> RunStatus {
    let event = Event::LimitReached {
        limit: kind.as_str(),
        limit_ms: u64::try_from(kind.of(limits).as_millis()).unwrap_or(u64::MAX),
    };
    match log.write(&event) {
        Ok(_) => RunStatus::LimitReached(kind),
        Err(e) => RunStatus::InternalError(format!(
            "cannot write event file {}: {e}",
            log.path().display()
        )),
    }
}

/// Destroys the box and stops tracking it. A box that may still exist outweighs whatever the
/// agent did (INV-23).
fn destroy_box(
    running: RunningBox<'_>,
    id: &BoxId,
    result: Result<UntrustedPatch, RunStatus>,
) -> Result<UntrustedPatch, RunStatus> {
    match running.finish() {
        Ok(()) => result,
        Err(e) => Err(RunStatus::InternalError(format!(
            "runtime failed to destroy box {}: {e}",
            id.as_str()
        ))),
    }
}

/// A violation event as written to the event file, for the `on-violation` hooks.
struct Violation {
    trigger: &'static str,
    record: String,
}

/// Turns the denials and allowed connections in the box's runtime log into events of the run
/// (INV-50) and returns the violations among them. If they cannot all be recorded, the run's
/// record is incomplete and the run is an internal error.
fn record_egress_events(
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    log: &mut EventLog,
) -> Result<Vec<Violation>, String> {
    let lines = runtime
        .runtime_log(id)
        .map_err(|e| format!("cannot read the runtime log: {e}"))?;
    let secret_violations = runtime
        .secret_violations(id)
        .map_err(|e| format!("cannot read the secret violations: {e}"))?;
    let mut parser = RuntimeLogParser::new();
    let mut violations = Vec::new();
    let events = parser
        .parse_lines(lines.iter().map(String::as_str))
        .into_iter()
        .map(Event::from)
        .chain(secret_violations.into_iter().map(Event::SecretViolation));
    for event in events {
        let record = log
            .write(&event)
            .map_err(|e| format!("cannot write event file {}: {e}", log.path().display()))?;
        if event.is_violation() {
            violations.push(Violation {
                trigger: event.type_name(),
                record,
            });
        }
    }
    Ok(violations)
}

/// Keeps an earlier internal error; otherwise the run becomes one with `error`.
fn first_error(earlier: Option<RunStatus>, error: String) -> RunStatus {
    match earlier {
        Some(status @ RunStatus::InternalError(_)) => status,
        _ => RunStatus::InternalError(error),
    }
}

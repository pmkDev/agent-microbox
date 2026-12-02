//! The run lifecycle: events, policy, preflight, cleanup of leftovers, a parallel slot, workspace,
//! start, copy-in, supervised exec, patch, egress events, destroy.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::image::{BootImage, ImageRejection, ImageRequest, SIGNATURE_IDENTITY};
use crate::lifecycle::{self, Ended, RunningBox, Slot};
use crate::limits::Limits;
use crate::outcome::{RunOutcome, RunStatus};
use crate::patch::{UntrustedPatch, validate_patch};
use crate::policy::{BaseCommit, EffectivePolicy, PolicyRequest};
use crate::preflight::{self, KvmProbe, PINNED_RUNTIME_VERSION};
use crate::runtime::{BoxId, BoxSpec, SandboxRuntime};
use crate::workspace::Workspace;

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
    /// Host-wide state directory: running boxes and parallel slots. Every run on a host, and
    /// `stop --all`, must use the same one.
    pub state_dir: PathBuf,
    /// Base limits of this run (the spec defaults in the CLI); the effective policy may narrow
    /// them, or raise them with a `reason`.
    pub limits: Limits,
    /// Where the workspace comes from.
    pub workspace: WorkspaceRequest,
    /// Which image to boot, the pinned digests and the signature check (INV-02).
    pub image: ImageRequest,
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
/// load the effective policy, record `run_started`, preflight, resolve the pinned image digest
/// and check its signature identity, destroy leftovers of earlier runs, wait for a parallel slot, create the workspace, start the
/// box, copy the workspace in, run the agent under the wall-clock and idle limits, collect the
/// patch of a successful agent, record egress events, destroy the box, remove the workspace,
/// validate the patch against the patch size limit, record `run_finished`.
///
/// A run that cannot record events, whose policy is rejected or whose image is refused starts no
/// box. The box and the
/// workspace are removed on every exit path after their creation, a panic included. A run that
/// hits a limit collects no patch.
pub fn run(request: RunRequest, runtime: &dyn SandboxRuntime) -> RunOutcome {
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
    if let Err(e) = log.write(&run_started) {
        return RunOutcome {
            run_id,
            status: RunStatus::InternalError(format!(
                "cannot write event file {}: {e}",
                log.path().display()
            )),
            events_file: Some(log.path().to_path_buf()),
            patch_file: None,
        };
    }

    let version = || runtime.version().map_err(|e| e.to_string());
    let limits = policy.limits_over(request.limits);
    let patch_limit = limits.patch_bytes;
    let mut patch_file = None;
    let status = 'status: {
        if let Err(e) = preflight::check(&request.kvm, version) {
            break 'status RunStatus::PreflightFailed(e);
        }
        let image = match verify_image(&request.image, &mut log) {
            Ok(image) => image,
            Err(status) => break 'status status,
        };
        if let Err(e) = lifecycle::cleanup_leftovers(&request.state_dir, runtime) {
            break 'status RunStatus::InternalError(e.to_string());
        }
        let spec = BoxSpec {
            image,
            policy,
            limits,
        };
        match with_workspace(&request, &run_id, spec, runtime, &mut log) {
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
    };
    finish(log, run_id, started, status, patch_file)
}

/// Resolves the image to boot (INV-02) and records the verdict: `image_verified` for a pinned
/// image whose signature identity checked out, `image_unverified` for a `--dev-image`,
/// `image_rejected` otherwise.
fn verify_image(image: &ImageRequest, log: &mut EventLog) -> Result<BootImage, RunStatus> {
    let boot = match image.resolve() {
        Ok(boot) => boot,
        Err(rejection) => return Err(record_image_rejection(log, image, rejection)),
    };
    let event = match &boot {
        BootImage::Verified(verified) => Event::ImageVerified {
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
        Ok(()) => RunStatus::ImageRejected(rejection),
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
    }
}

/// Waits for a parallel slot, creates the workspace, drives the box with it and removes the
/// workspace again, whatever happened in between (a panic is covered by the workspace's drop).
/// Returns the collected (still untrusted) patch of a successful agent.
fn with_workspace(
    request: &RunRequest,
    run_id: &RunId,
    spec: BoxSpec,
    runtime: &dyn SandboxRuntime,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    // Held until box and workspace are gone: declared first, dropped last.
    let _slot = Slot::acquire(&request.state_dir, spec.limits.parallel_boxes)
        .map_err(|e| RunStatus::InternalError(e.to_string()))?;
    let ws = &request.workspace;
    let path = ws.worktrees_dir.join(run_id.as_str());
    let workspace = Workspace::create(&ws.base.repo, &ws.base.rev, &path)
        .map_err(|e| RunStatus::InternalError(format!("cannot create the workspace: {e}")))?;
    let result = drive_box(request, run_id, spec, &workspace, runtime, log);
    match workspace.remove() {
        Ok(()) => result,
        // A worktree left behind is residue of the run (INV-42).
        Err(e) => Err(RunStatus::InternalError(format!(
            "cannot remove the workspace {}: {e}",
            path.display()
        ))),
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

/// Starts and tracks the box, copies the workspace in, runs the agent under the limits, collects
/// the patch of a successful agent, records the egress events from the runtime log and destroys
/// the box again, whatever happened in between.
fn drive_box(
    request: &RunRequest,
    run_id: &RunId,
    spec: BoxSpec,
    workspace: &Workspace,
    runtime: &dyn SandboxRuntime,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    let limits = spec.limits;
    let id = runtime
        .start(&spec)
        .map_err(|e| RunStatus::InternalError(format!("runtime failed to start the box: {e}")))?;
    let mut running = RunningBox::track(&request.state_dir, run_id, id.clone(), runtime)
        .map_err(|e| RunStatus::InternalError(format!("cannot track the box: {e}")))?;

    // On a limit the host destroys the box while the agent still runs: read its log first.
    let mut egress: Option<Result<(), String>> = None;
    let mut stopped = false;
    let result: Result<UntrustedPatch, RunStatus> = 'run: {
        let mut archive = match workspace.archive() {
            Ok(archive) => archive,
            Err(e) => {
                break 'run Err(RunStatus::InternalError(format!(
                    "cannot archive the workspace: {e}"
                )));
            }
        };
        if let Err(e) = runtime.copy_in(&id, &mut archive) {
            break 'run Err(RunStatus::InternalError(format!(
                "runtime failed to copy the workspace in: {e}"
            )));
        }
        let ended = running.supervise(&request.task, &limits, || {
            egress = Some(record_egress_events(runtime, &id, log));
        });
        match ended {
            Ended::Exited(Ok(r)) if r.exit_code == 0 => {
                runtime.collect_patch(&id, limits.patch_bytes).map_err(|e| {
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
            Ended::Stopped => {
                stopped = true;
                Err(RunStatus::InternalError(
                    "the box was stopped by `microbox stop --all`".to_owned(),
                ))
            }
            // No patch: the box is gone and partial work is never a result (INV-40).
            Ended::Limit(kind) => {
                let event = Event::LimitReached {
                    limit: kind.as_str(),
                    limit_ms: u64::try_from(kind.of(&limits).as_millis()).unwrap_or(u64::MAX),
                };
                Err(match log.write(&event) {
                    Ok(()) => RunStatus::LimitReached(kind),
                    Err(e) => RunStatus::InternalError(format!(
                        "cannot write event file {}: {e}",
                        log.path().display()
                    )),
                })
            }
        }
    };

    let egress = match egress {
        Some(recorded) => recorded,
        // `stop --all` destroyed the box; its log is gone with it.
        None if stopped => Ok(()),
        None => record_egress_events(runtime, &id, log),
    };
    let result = match egress {
        Ok(()) => result,
        Err(error) => Err(first_error(result.err(), error)),
    };
    match running.finish() {
        Ok(()) => result,
        // A box that may still exist outweighs whatever the agent did (INV-23).
        Err(e) => Err(RunStatus::InternalError(format!(
            "runtime failed to destroy box {}: {e}",
            id.as_str()
        ))),
    }
}

/// Turns the denials and allowed connections in the box's runtime log into events of the run
/// (INV-50). If they cannot all be recorded, the run's record is incomplete and the run is an
/// internal error.
fn record_egress_events(
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    log: &mut EventLog,
) -> Result<(), String> {
    let lines = runtime
        .runtime_log(id)
        .map_err(|e| format!("cannot read the runtime log: {e}"))?;
    let mut parser = RuntimeLogParser::new();
    for event in parser.parse_lines(lines.iter().map(String::as_str)) {
        log.write(&Event::from(event))
            .map_err(|e| format!("cannot write event file {}: {e}", log.path().display()))?;
    }
    Ok(())
}

/// Keeps an earlier internal error; otherwise the run becomes one with `error`.
fn first_error(earlier: Option<RunStatus>, error: String) -> RunStatus {
    match earlier {
        Some(status @ RunStatus::InternalError(_)) => status,
        _ => RunStatus::InternalError(error),
    }
}

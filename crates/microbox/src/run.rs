//! The run lifecycle: events, policy, preflight, workspace, `pre-start` hooks, start, copy-in,
//! exec, patch, destroy.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::hooks::{self, HookCommand, HookKind, Verdict};
use crate::outcome::{RunOutcome, RunStatus};
use crate::patch::{DEFAULT_PATCH_LIMIT_BYTES, UntrustedPatch, validate_patch};
use crate::policy::{BaseCommit, EffectivePolicy, PolicyRequest};
use crate::preflight::{self, KvmProbe, PINNED_RUNTIME_VERSION};
use crate::runtime::{AgentCommand, BoxId, BoxSpec, SandboxRuntime};
use crate::workspace::Workspace;

/// Everything one run needs from its caller.
#[derive(Debug, Clone)]
pub struct RunRequest {
    /// What the agent runs inside the box.
    pub task: AgentCommand,
    /// Profiles and base commit the effective policy is built from.
    pub policy: PolicyRequest,
    /// Directory that receives the run's JSONL event file (`<run_id>.jsonl`).
    pub events_dir: PathBuf,
    /// The KVM check. Always `/dev/kvm` in the CLI.
    pub kvm: KvmProbe,
    /// Where the workspace comes from.
    pub workspace: WorkspaceRequest,
    /// How long each hook may run before it is killed and counts as failed. The CLI uses
    /// [`crate::DEFAULT_HOOK_TIMEOUT`].
    pub hook_timeout: Duration,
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
/// Order: open the event file, load the effective policy, record `run_started`, preflight, create
/// the workspace, run the `pre-start` hooks, start the box, copy the workspace in, run the agent,
/// collect the patch, record egress events (notifying the `on-violation` hooks), destroy the box,
/// remove the workspace, validate the patch, record `run_finished`. A run that cannot record
/// events, whose policy is rejected or whose `pre-start` hook does not continue starts no box.
pub fn run(request: RunRequest, runtime: &dyn SandboxRuntime) -> RunOutcome {
    let started = Instant::now();
    let run_id = RunId::generate();

    let mut log = match EventLog::create(&request.events_dir, &run_id) {
        Ok(log) => log,
        Err(e) => return no_event_record(run_id, &request, e),
    };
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
            };
        }
    };
    let hooks = RunHooks {
        timeout: request.hook_timeout,
        pre_start: policy.hooks(HookKind::PreStart).to_vec(),
        on_violation: policy.hooks(HookKind::OnViolation).to_vec(),
        run_started,
    };

    let version = || runtime.version().map_err(|e| e.to_string());
    let mut patch_file = None;
    let status = match preflight::check(&request.kvm, version) {
        Err(e) => RunStatus::PreflightFailed(e),
        Ok(()) => match with_workspace(
            &request,
            &run_id,
            BoxSpec { policy },
            runtime,
            &hooks,
            &mut log,
        ) {
            Err(status) => status,
            Ok(patch) => {
                let target = request.events_dir.join(format!("{run_id}.patch"));
                match accept_patch(patch, &target, &mut log) {
                    Ok(file) => {
                        patch_file = file;
                        RunStatus::Succeeded
                    }
                    Err(status) => status,
                }
            }
        },
    };
    finish(log, run_id, started, status, patch_file)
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
                command: hook.command().to_vec(),
                reason: result.reason.unwrap_or_default(),
            });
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

/// Creates the workspace, runs the `pre-start` hooks, drives the box with the workspace and
/// removes the workspace again, whatever happened in between. Returns the collected (still
/// untrusted) patch of a successful agent.
fn with_workspace(
    request: &RunRequest,
    run_id: &RunId,
    spec: BoxSpec,
    runtime: &dyn SandboxRuntime,
    hooks: &RunHooks,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    let ws = &request.workspace;
    let path = ws.worktrees_dir.join(run_id.as_str());
    let workspace = Workspace::create(&ws.base.repo, &ws.base.rev, &path)
        .map_err(|e| RunStatus::InternalError(format!("cannot create the workspace: {e}")))?;
    let result = pre_start(hooks, log)
        .and_then(|()| drive_box(&request.task, spec, &workspace, runtime, hooks, log));
    match workspace.remove() {
        Ok(()) => result,
        // A worktree left behind is residue of the run (INV-42).
        Err(e) => Err(RunStatus::InternalError(format!(
            "cannot remove the workspace {}: {e}",
            path.display()
        ))),
    }
}

/// Validates the patch from the box. A valid non-empty patch is written to `target`; a rejected
/// one is recorded as a `patch_rejected` event and dropped.
fn accept_patch(
    patch: UntrustedPatch,
    target: &Path,
    log: &mut EventLog,
) -> Result<Option<PathBuf>, RunStatus> {
    match validate_patch(patch, DEFAULT_PATCH_LIMIT_BYTES) {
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

/// Starts the box, copies the workspace in, runs the agent, collects the patch of a successful
/// agent, records the egress events from the runtime log and destroys the box again, whatever
/// happened in between.
fn drive_box(
    task: &AgentCommand,
    spec: BoxSpec,
    workspace: &Workspace,
    runtime: &dyn SandboxRuntime,
    hooks: &RunHooks,
    log: &mut EventLog,
) -> Result<UntrustedPatch, RunStatus> {
    let id = runtime
        .start(&spec)
        .map_err(|e| RunStatus::InternalError(format!("runtime failed to start the box: {e}")))?;
    let result = in_box(task, workspace, &id, runtime);
    let result = match record_egress_events(runtime, &id, hooks, log) {
        Ok(()) => result,
        Err(error) => Err(first_error(result.err(), error)),
    };
    match runtime.destroy(&id) {
        Ok(()) => result,
        // A box that may still exist outweighs whatever the agent did (INV-23).
        Err(e) => Err(RunStatus::InternalError(format!(
            "runtime failed to destroy box {}: {e}",
            id.as_str()
        ))),
    }
}

fn in_box(
    task: &AgentCommand,
    workspace: &Workspace,
    id: &BoxId,
    runtime: &dyn SandboxRuntime,
) -> Result<UntrustedPatch, RunStatus> {
    let mut archive = workspace
        .archive()
        .map_err(|e| RunStatus::InternalError(format!("cannot archive the workspace: {e}")))?;
    runtime.copy_in(id, &mut archive).map_err(|e| {
        RunStatus::InternalError(format!("runtime failed to copy the workspace in: {e}"))
    })?;
    match runtime.exec(id, task) {
        Ok(r) if r.exit_code == 0 => {}
        Ok(r) => {
            return Err(RunStatus::AgentFailed {
                exit_code: r.exit_code,
            });
        }
        Err(e) => {
            return Err(RunStatus::InternalError(format!(
                "runtime failed to run the agent: {e}"
            )));
        }
    }
    runtime
        .collect_patch(id, DEFAULT_PATCH_LIMIT_BYTES)
        .map_err(|e| RunStatus::InternalError(format!("runtime failed to collect the patch: {e}")))
}

/// Turns the denials and allowed connections in the box's runtime log into events of the run
/// (INV-50), and notifies the `on-violation` hooks of each violation. A hook never changes the
/// run's status; its result is only recorded. If the events cannot all be recorded, the run's
/// record is incomplete and the run is an internal error.
fn record_egress_events(
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    hooks: &RunHooks,
    log: &mut EventLog,
) -> Result<(), String> {
    let lines = runtime
        .runtime_log(id)
        .map_err(|e| format!("cannot read the runtime log: {e}"))?;
    let mut parser = RuntimeLogParser::new();
    for event in parser.parse_lines(lines.iter().map(String::as_str)) {
        let event = Event::from(event);
        let record = log
            .write(&event)
            .map_err(|e| format!("cannot write event file {}: {e}", log.path().display()))?;
        if !event.is_violation() {
            continue;
        }
        for hook in &hooks.on_violation {
            let trigger = event.type_name();
            if let Err(RunStatus::InternalError(e)) = run_hook(
                HookKind::OnViolation,
                hook,
                trigger,
                &record,
                hooks.timeout,
                log,
            ) {
                return Err(e);
            }
        }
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

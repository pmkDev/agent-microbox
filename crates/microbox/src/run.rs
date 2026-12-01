//! The run lifecycle: events, preflight, `pre-start` hooks, start, exec, destroy.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::hooks::{self, HookCommand, HookKind, Verdict};
use crate::outcome::{RunOutcome, RunStatus};
use crate::policy::{EffectivePolicy, PolicyRequest};
use crate::preflight::{self, KvmProbe, PINNED_RUNTIME_VERSION};
use crate::runtime::{AgentCommand, BoxId, BoxSpec, SandboxRuntime};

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
    /// How long each hook may run before it is killed and counts as failed. The CLI uses
    /// [`crate::DEFAULT_HOOK_TIMEOUT`].
    pub hook_timeout: Duration,
}

/// Executes one run against `runtime`.
///
/// Order: open the event file, load the effective policy, record `run_started`, preflight, run the
/// `pre-start` hooks, start the box, run the agent, record egress events (notifying the
/// `on-violation` hooks), destroy the box, record `run_finished`. A run that cannot record events,
/// whose policy is rejected or whose `pre-start` hook does not continue starts no box.
pub fn run(request: RunRequest, runtime: &dyn SandboxRuntime) -> RunOutcome {
    let started = Instant::now();
    let run_id = RunId::generate();

    let mut log = match EventLog::create(&request.events_dir, &run_id) {
        Ok(log) => log,
        Err(e) => return no_event_record(run_id, &request, e),
    };
    let policy = match EffectivePolicy::resolve(&request.policy) {
        Ok(policy) => policy,
        Err(e) => return finish(log, run_id, started, RunStatus::PolicyRejected(e)),
    };
    let run_started = Event::RunStarted {
        policy: policy.clone(),
        cli_version: env!("CARGO_PKG_VERSION"),
        pinned_runtime_version: PINNED_RUNTIME_VERSION,
    };
    let run_started_record = match log.write(&run_started) {
        Ok(record) => record,
        Err(e) => {
            return RunOutcome {
                run_id,
                status: RunStatus::InternalError(format!(
                    "cannot write event file {}: {e}",
                    log.path().display()
                )),
                events_file: Some(log.path().to_path_buf()),
            };
        }
    };

    let version = || runtime.version().map_err(|e| e.to_string());
    let hooks = ViolationHooks {
        timeout: request.hook_timeout,
        on_violation: policy.hooks(HookKind::OnViolation).to_vec(),
    };
    let status = match preflight::check(&request.kvm, version) {
        Err(e) => RunStatus::PreflightFailed(e),
        Ok(()) => match pre_start(&policy, &run_started_record, request.hook_timeout, &mut log) {
            Err(status) => status,
            Ok(()) => drive_box(&request.task, BoxSpec { policy }, runtime, &hooks, &mut log),
        },
    };
    finish(log, run_id, started, status)
}

/// What the run needs to notify `on-violation` hooks.
struct ViolationHooks {
    timeout: Duration,
    on_violation: Vec<HookCommand>,
}

/// Runs the `pre-start` hooks in order with the `run_started` record on stdin. The first hook
/// that does not continue (block, failure, timeout) stops the run before a box exists (INV-13).
fn pre_start(
    policy: &EffectivePolicy,
    run_started: &str,
    timeout: Duration,
    log: &mut EventLog,
) -> Result<(), RunStatus> {
    for hook in policy.hooks(HookKind::PreStart) {
        let result = run_hook(
            HookKind::PreStart,
            hook,
            "run_started",
            run_started,
            timeout,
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

/// Records `run_finished` and builds the outcome.
fn finish(mut log: EventLog, run_id: RunId, started: Instant, mut status: RunStatus) -> RunOutcome {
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
    RunOutcome {
        run_id,
        status,
        events_file: Some(log.path().to_path_buf()),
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
    }
}

/// Starts the box, runs the agent, records the egress events from the runtime log and destroys
/// the box again, whatever happened in between.
fn drive_box(
    task: &AgentCommand,
    spec: BoxSpec,
    runtime: &dyn SandboxRuntime,
    hooks: &ViolationHooks,
    log: &mut EventLog,
) -> RunStatus {
    let id = match runtime.start(&spec) {
        Ok(id) => id,
        Err(e) => return RunStatus::InternalError(format!("runtime failed to start the box: {e}")),
    };
    let status = match runtime.exec(&id, task) {
        Ok(r) if r.exit_code == 0 => RunStatus::Succeeded,
        Ok(r) => RunStatus::AgentFailed {
            exit_code: r.exit_code,
        },
        Err(e) => RunStatus::InternalError(format!("runtime failed to run the agent: {e}")),
    };
    let status = record_egress_events(runtime, &id, hooks, log, status);
    match runtime.destroy(&id) {
        Ok(()) => status,
        // A box that may still exist outweighs whatever the agent did (INV-23).
        Err(e) => RunStatus::InternalError(format!(
            "runtime failed to destroy box {}: {e}",
            id.as_str()
        )),
    }
}

/// Turns the denials and allowed connections in the box's runtime log into events of the run
/// (INV-50), and notifies the `on-violation` hooks of each violation. A hook never changes the
/// run's status; its result is only recorded. If the events cannot all be recorded, the run's
/// record is incomplete and the run is an internal error.
fn record_egress_events(
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    hooks: &ViolationHooks,
    log: &mut EventLog,
    status: RunStatus,
) -> RunStatus {
    let lines = match runtime.runtime_log(id) {
        Ok(lines) => lines,
        Err(e) => return first_error(status, format!("cannot read the runtime log: {e}")),
    };
    let mut parser = RuntimeLogParser::new();
    for event in parser.parse_lines(lines.iter().map(String::as_str)) {
        let event = Event::from(event);
        let record = match log.write(&event) {
            Ok(record) => record,
            Err(e) => {
                return first_error(
                    status,
                    format!("cannot write event file {}: {e}", log.path().display()),
                );
            }
        };
        if event.is_violation() {
            for hook in &hooks.on_violation {
                let trigger = event.type_name();
                let notified = run_hook(
                    HookKind::OnViolation,
                    hook,
                    trigger,
                    &record,
                    hooks.timeout,
                    log,
                );
                if let Err(RunStatus::InternalError(e)) = notified {
                    return first_error(status, e);
                }
            }
        }
    }
    status
}

/// Keeps an earlier internal error; otherwise the run becomes one with `error`.
fn first_error(status: RunStatus, error: String) -> RunStatus {
    match status {
        RunStatus::InternalError(_) => status,
        _ => RunStatus::InternalError(error),
    }
}

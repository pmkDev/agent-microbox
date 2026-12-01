//! The run lifecycle: events, preflight, cleanup of leftovers, a parallel slot, start, supervised
//! exec, egress events from the runtime log, destroy.

use std::path::PathBuf;
use std::time::Instant;

use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::lifecycle::{self, Ended, RunningBox, Slot};
use crate::limits::Limits;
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
    /// Host-wide state directory: running boxes and parallel slots. Every run on a host, and
    /// `stop --all`, must use the same one.
    pub state_dir: PathBuf,
    /// Base limits of this run (the spec defaults in the CLI); the effective policy may narrow
    /// them, or raise them with a `reason`.
    pub limits: Limits,
}

/// Executes one run against `runtime`.
///
/// Order: open the event file, load the effective policy, record `run_started`, preflight,
/// destroy leftovers of earlier runs, wait for a parallel slot, start the box, run the agent
/// under the wall-clock and idle limits, record egress events, destroy the box, record
/// `run_finished`. A run that cannot record events or whose policy is rejected starts no box.
/// The box is destroyed on every exit path after its start, a panic included.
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
    if let Err(e) = log.write(&run_started) {
        return RunOutcome {
            run_id,
            status: RunStatus::InternalError(format!(
                "cannot write event file {}: {e}",
                log.path().display()
            )),
            events_file: Some(log.path().to_path_buf()),
        };
    }

    let version = || runtime.version().map_err(|e| e.to_string());
    let spec = BoxSpec {
        limits: policy.limits_over(request.limits),
        policy,
    };
    let status = match preflight::check(&request.kvm, version) {
        Err(e) => RunStatus::PreflightFailed(e),
        Ok(()) => match lifecycle::cleanup_leftovers(&request.state_dir, runtime) {
            Err(e) => RunStatus::InternalError(e.to_string()),
            Ok(_) => drive_box(&request, &run_id, spec, runtime, &mut log),
        },
    };
    finish(log, run_id, started, status)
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

/// Waits for a slot, starts the box, runs the agent under the limits, records the egress events
/// from the runtime log and destroys the box again, whatever happened in between.
fn drive_box(
    request: &RunRequest,
    run_id: &RunId,
    spec: BoxSpec,
    runtime: &dyn SandboxRuntime,
    log: &mut EventLog,
) -> RunStatus {
    let limits = spec.limits;
    // Held until the box is gone: declared first, dropped last.
    let _slot = match Slot::acquire(&request.state_dir, limits.parallel_boxes) {
        Ok(slot) => slot,
        Err(e) => return RunStatus::InternalError(e.to_string()),
    };
    let id = match runtime.start(&spec) {
        Ok(id) => id,
        Err(e) => return RunStatus::InternalError(format!("runtime failed to start the box: {e}")),
    };
    let mut running = match RunningBox::track(&request.state_dir, run_id, id.clone(), runtime) {
        Ok(running) => running,
        Err(e) => return RunStatus::InternalError(format!("cannot track the box: {e}")),
    };

    // On a limit the host destroys the box while the agent still runs: read its log first.
    let mut egress = None;
    let ended = running.supervise(&request.task, &limits, || {
        egress = Some(record_egress_events(runtime, &id, log));
    });
    let egress = match (egress, &ended) {
        (Some(recorded), _) => recorded,
        // `stop --all` destroyed the box; its log is gone with it.
        (None, Ended::Stopped) => Ok(()),
        (None, _) => record_egress_events(runtime, &id, log),
    };

    let status = match ended {
        Ended::Exited(Ok(r)) if r.exit_code == 0 => RunStatus::Succeeded,
        Ended::Exited(Ok(r)) => RunStatus::AgentFailed {
            exit_code: r.exit_code,
        },
        Ended::Exited(Err(e)) => {
            RunStatus::InternalError(format!("runtime failed to run the agent: {e}"))
        }
        Ended::Panicked(message) => RunStatus::InternalError(format!(
            "runtime panicked while running the agent: {message}"
        )),
        Ended::Stopped => {
            RunStatus::InternalError("the box was stopped by `microbox stop --all`".to_owned())
        }
        Ended::Limit(kind) => {
            let event = Event::LimitReached {
                limit: kind.as_str(),
                limit_ms: u64::try_from(kind.of(&limits).as_millis()).unwrap_or(u64::MAX),
            };
            match log.write(&event) {
                Ok(()) => RunStatus::LimitReached(kind),
                Err(e) => RunStatus::InternalError(format!(
                    "cannot write event file {}: {e}",
                    log.path().display()
                )),
            }
        }
    };
    let status = match egress {
        Ok(()) => status,
        Err(error) => first_error(status, error),
    };
    match running.finish() {
        Ok(()) => status,
        // A box that may still exist outweighs whatever the agent did (INV-23).
        Err(e) => RunStatus::InternalError(format!(
            "runtime failed to destroy box {}: {e}",
            id.as_str()
        )),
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
fn first_error(status: RunStatus, error: String) -> RunStatus {
    match status {
        RunStatus::InternalError(_) => status,
        _ => RunStatus::InternalError(error),
    }
}

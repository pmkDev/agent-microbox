//! The run lifecycle: events, preflight, start, exec, destroy.

use std::path::PathBuf;
use std::time::Instant;

use crate::events::{Event, EventLog, RunId, RuntimeLogParser};
use crate::outcome::{RunOutcome, RunStatus};
use crate::policy::{EffectivePolicy, PolicyRequest};
use crate::preflight::{self, KvmProbe, PINNED_RUNTIME_VERSION};
use crate::runtime::{AgentCommand, BoxId, BoxSpec, SandboxRuntime};
use crate::secrets::{Redactor, SecretProviders};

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
    /// Where the values of the policy's secrets come from on this host.
    pub secrets: SecretProviders,
}

/// Executes one run against `runtime`.
///
/// Order: open the event file, load the effective policy, record `run_started`, preflight, load
/// the secrets, start the box, run the agent, destroy the box, record `run_finished`. A run that
/// cannot record events, whose policy is rejected or whose secrets cannot be loaded starts no
/// box. Once secrets are loaded, every event and the returned outcome pass the redactor (INV-22).
pub fn run(mut request: RunRequest, runtime: &dyn SandboxRuntime) -> RunOutcome {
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
    let status = match preflight::check(&request.kvm, version) {
        Err(e) => RunStatus::PreflightFailed(e),
        Ok(()) => match request.secrets.load(policy.secrets()) {
            Err(e) => RunStatus::PolicyRejected(e.into()),
            Ok(secrets) => {
                let redactor = Redactor::new(&secrets);
                log.set_redactor(redactor.clone());
                let spec = BoxSpec { policy, secrets };
                drive_box(&request.task, spec, runtime, &mut log).redacted(&redactor)
            }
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

/// Starts the box, runs the agent, records the egress events from the runtime log and destroys
/// the box again, whatever happened in between.
fn drive_box(
    task: &AgentCommand,
    spec: BoxSpec,
    runtime: &dyn SandboxRuntime,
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
    let status = record_egress_events(runtime, &id, log, status);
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
/// (INV-50). If they cannot all be recorded, the run's record is incomplete and the run is an
/// internal error.
fn record_egress_events(
    runtime: &dyn SandboxRuntime,
    id: &BoxId,
    log: &mut EventLog,
    status: RunStatus,
) -> RunStatus {
    let lines = match runtime.runtime_log(id) {
        Ok(lines) => lines,
        Err(e) => return first_error(status, format!("cannot read the runtime log: {e}")),
    };
    let mut parser = RuntimeLogParser::new();
    for event in parser.parse_lines(lines.iter().map(String::as_str)) {
        if let Err(e) = log.write(&Event::from(event)) {
            return first_error(
                status,
                format!("cannot write event file {}: {e}", log.path().display()),
            );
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

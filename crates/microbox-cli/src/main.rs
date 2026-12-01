//! `microbox`: a thin shell over `microbox::run` and `microbox::stop_all`. Parses arguments,
//! picks the runtime, prints the outcome and maps it to a documented exit code.

mod args;
mod runtime;

use std::path::PathBuf;
use std::process::ExitCode as ProcessExitCode;

use microbox::{
    BaseCommit, DEFAULT_HOOK_TIMEOUT, EventsReport, ExitCode, HostEnv, Keepassxc, KvmProbe, Limits,
    RunRequest, SecretProviders, WorkspaceRequest, run, stop_all,
};

use crate::args::{Command, EventsArgs, RunArgs, StopArgs, USAGE};

fn main() -> ProcessExitCode {
    let code = match args::parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{USAGE}");
            ExitCode::Success
        }
        Ok(Command::Run(run_args)) => run_command(run_args),
        Ok(Command::StopAll(stop_args)) => stop_command(stop_args),
        Ok(Command::Events(events_args)) => events_command(events_args),
        Err(e) => {
            eprintln!("microbox: {e}\n\n{USAGE}");
            ExitCode::Usage
        }
    };
    ProcessExitCode::from(code.code())
}

/// The host-wide state directory: `$XDG_STATE_HOME/microbox`, else `~/.local/state/microbox`.
/// Every run on the host and `stop --all` must agree on it.
fn state_dir(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(dir);
    }
    let non_empty = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(state) = non_empty("XDG_STATE_HOME") {
        return Ok(PathBuf::from(state).join("microbox"));
    }
    if let Some(home) = non_empty("HOME") {
        return Ok(PathBuf::from(home).join(".local/state/microbox"));
    }
    Err("cannot find a state directory: set HOME or XDG_STATE_HOME, or pass --state-dir".into())
}

fn run_command(args: RunArgs) -> ExitCode {
    let state_dir = match state_dir(args.state_dir) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("microbox: {e}");
            return ExitCode::Usage;
        }
    };
    // The workspace comes from the same base commit as the project policy; without `--base`,
    // from HEAD of the repository in the current directory.
    let base = args.policy.base.clone().unwrap_or_else(|| BaseCommit {
        repo: ".".into(),
        rev: "HEAD".to_owned(),
    });
    let request = RunRequest {
        task: args.task,
        policy: args.policy,
        events_dir: args.events_dir,
        // Always the real device: there is no way to run without KVM (INV-01).
        kvm: KvmProbe::default(),
        secrets: SecretProviders {
            // The env provider removes what it reads from this snapshot; processes started for
            // secrets get the snapshot, not this process's environment.
            env: HostEnv::from_process(),
            keepassxc: args.keepassxc_db.map(Keepassxc::new),
            source_overrides: args.secret_sources,
        },
        hook_timeout: DEFAULT_HOOK_TIMEOUT,
        state_dir,
        limits: Limits::default(),
        workspace: WorkspaceRequest {
            base,
            worktrees_dir: std::env::temp_dir().join("microbox-worktrees"),
        },
    };
    let outcome = run(request, &runtime::HostRuntime);
    if args.json {
        println!("{}", outcome.summary_json());
    } else {
        match outcome.status.error() {
            None => eprintln!("microbox: run {} succeeded", outcome.run_id),
            Some(error) => eprintln!(
                "microbox: run {} {}: {error}",
                outcome.run_id,
                outcome.exit_code().name().replace('_', " ")
            ),
        }
        if let Some(file) = &outcome.events_file {
            eprintln!("microbox: events in {}", file.display());
        }
        if let Some(file) = &outcome.patch_file {
            eprintln!("microbox: patch in {}", file.display());
        }
    }
    outcome.exit_code()
}

fn stop_command(args: StopArgs) -> ExitCode {
    let state_dir = match state_dir(args.state_dir) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("microbox: {e}");
            return ExitCode::Usage;
        }
    };
    let report = stop_all(&state_dir, &runtime::HostRuntime);
    if args.json {
        println!("{}", report.summary_json());
    } else {
        eprintln!("microbox: stopped {} box(es)", report.stopped.len());
        for (id, error) in &report.failed {
            eprintln!("microbox: cannot stop box {}: {error}", id.as_str());
        }
    }
    if report.is_complete() {
        ExitCode::Success
    } else {
        ExitCode::InternalError
    }
}

fn events_command(args: EventsArgs) -> ExitCode {
    let file = args.event_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "microbox: no event file for run `{}` ({} not found)",
                args.run,
                file.display()
            );
            return ExitCode::Usage;
        }
        Err(e) => {
            eprintln!("microbox: cannot read {}: {e}", file.display());
            return ExitCode::InternalError;
        }
    };
    match EventsReport::from_jsonl(&text, &args.types) {
        Ok(report) if args.json => println!("{}", report.to_json()),
        Ok(report) => print!("{}", report.to_human()),
        Err(e) => {
            eprintln!("microbox: cannot read {}: {e}", file.display());
            return ExitCode::InternalError;
        }
    }
    ExitCode::Success
}

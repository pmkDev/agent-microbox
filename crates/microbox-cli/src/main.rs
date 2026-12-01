//! `microbox`: a thin shell over `microbox::run`. Parses arguments, picks the runtime, prints
//! the outcome and maps it to a documented exit code.

mod args;
mod runtime;

use std::process::ExitCode as ProcessExitCode;

use microbox::{
    BaseCommit, DEFAULT_HOOK_TIMEOUT, EventsReport, ExitCode, KvmProbe, RunRequest,
    WorkspaceRequest, run,
};

use crate::args::{Command, EventsArgs, RunArgs, USAGE};

fn main() -> ProcessExitCode {
    let code = match args::parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{USAGE}");
            ExitCode::Success
        }
        Ok(Command::Run(run_args)) => run_command(run_args),
        Ok(Command::Events(events_args)) => events_command(events_args),
        Err(e) => {
            eprintln!("microbox: {e}\n\n{USAGE}");
            ExitCode::Usage
        }
    };
    ProcessExitCode::from(code.code())
}

fn run_command(args: RunArgs) -> ExitCode {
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
        hook_timeout: DEFAULT_HOOK_TIMEOUT,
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

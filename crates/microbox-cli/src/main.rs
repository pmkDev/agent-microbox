//! `microbox`: a thin shell over `microbox::run`. Parses arguments, picks the runtime, prints
//! the outcome and maps it to a documented exit code.

mod args;
mod runtime;

use std::process::ExitCode as ProcessExitCode;

use microbox::{ExitCode, KvmProbe, RunRequest, WorkspaceRequest, run};

use crate::args::{Command, RunArgs, USAGE};

fn main() -> ProcessExitCode {
    let code = match args::parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{USAGE}");
            ExitCode::Success
        }
        Ok(Command::Run(run_args)) => run_command(run_args),
        Err(e) => {
            eprintln!("microbox: {e}\n\n{USAGE}");
            ExitCode::Usage
        }
    };
    ProcessExitCode::from(code.code())
}

fn run_command(args: RunArgs) -> ExitCode {
    let request = RunRequest {
        task: args.task,
        profile: args.profile,
        events_dir: args.events_dir,
        // Always the real device: there is no way to run without KVM (INV-01).
        kvm: KvmProbe::default(),
        workspace: WorkspaceRequest {
            repo: args.repo,
            base: args.base,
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

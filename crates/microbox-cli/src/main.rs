//! `microbox`: a thin shell over `microbox::run` and `microbox::stop_all`. Parses arguments,
//! picks the runtime (the microsandbox adapter), prints the outcome and maps it to a documented
//! exit code.

mod args;
mod claude;
mod demo;
mod key;
mod setup;
mod update;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode as ProcessExitCode;
use std::sync::Arc;

use microbox::{
    BaseCommit, BranchRequest, BundleFetcher, CosignFetcher, CosignVerifier, DEFAULT_HOOK_TIMEOUT,
    EVENT_SCHEMA_VERSION, EventsReport, ExitCode, FetchReport, HostEnv, ImageChoice, ImageRequest,
    ImageStore, ImageVerifier, Keepassxc, Keyring, KvmProbe, Limits, PinnedImages,
    PinnedToolchains, PrivateCopies, RunRequest, Screen, SecretProviders, StoreError, Terminal,
    ToolchainSupply, WorkspaceRequest, create_branch, for_stdout, run, stop_all,
};
use microbox_microsandbox::MicrosandboxRuntime;

use crate::args::{
    BranchArgs, Command, EventsArgs, FetchArgs, RunArgs, StopArgs, USAGE, VersionArgs,
};

fn main() -> ProcessExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let command = args::parse(argv.iter().cloned());
    if let Ok(command) = &command
        && let Err(code) = update::offer_before(command)
    {
        return ProcessExitCode::from(code.code());
    }
    let code = match command {
        Ok(Command::Help) => {
            print!("{USAGE}");
            ExitCode::Success
        }
        Ok(Command::Version(version_args)) => version_command(version_args),
        Ok(Command::Run(run_args)) => run_command(*run_args),
        Ok(Command::Claude(claude_args)) => claude::run(claude_args),
        Ok(Command::Fetch(fetch_args)) => fetch_command(fetch_args),
        Ok(Command::StopAll(stop_args)) => stop_command(stop_args),
        Ok(Command::Events(events_args)) => events_command(events_args),
        Ok(Command::Key(key_args)) => key::run(key_args),
        Ok(Command::Branch(branch_args)) => branch_command(branch_args),
        Ok(Command::Demo(demo_args)) => demo::command(demo_args),
        Ok(Command::Update(update_args)) => update::run(update_args),
        Ok(Command::Setup(setup_args)) => setup::run(setup_args),
        // Arguments that do not parse have no `json` field to read; any `--json` among them
        // asks for the error object.
        Err(e) if argv.iter().any(|a| a == "--json") => fail(true, ExitCode::Usage, &e),
        Err(e) => {
            say(&e);
            eprint!("\n{USAGE}");
            ExitCode::Usage
        }
    };
    ProcessExitCode::from(code.code())
}

fn version_command(args: VersionArgs) -> ExitCode {
    // Every crate of the workspace has one version, the one a release is tagged with.
    let version = env!("CARGO_PKG_VERSION");
    if args.json {
        // A version is digits, letters, dots and dashes: nothing that JSON escapes.
        println!(r#"{{"schema_version":{EVENT_SCHEMA_VERSION},"version":"{version}"}}"#);
    } else {
        println!("microbox {version}");
    }
    ExitCode::Success
}

/// A message for people. The only way to stderr: what a repository or a box chose cannot look like a
/// message of its own there.
fn say(message: &str) {
    Screen::stderr(false).say(message);
}

/// Reports a failure that happened before the command had a result of its own: the error on
/// stderr and, with `--json`, the documented error object on stdout. Only for messages that
/// cannot hold a secret value (outside `run` only `key` has one, and its errors never repeat it).
fn fail(json: bool, code: ExitCode, error: &str) -> ExitCode {
    if json {
        println!("{}", code.error_json(error));
    }
    say(error);
    code
}

/// Whether questions may be asked: not for a machine caller, not in CI, and only when a person
/// reads the messages and can type.
fn is_anybody_there(json: bool) -> bool {
    !json && !in_ci() && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// stderr for a command that takes its time: for a person, a line there counts the seconds.
fn screen(json: bool) -> Screen {
    let dumb = std::env::var_os("TERM").is_none_or(|term| term.is_empty() || term == "dumb");
    Screen::stderr(is_anybody_there(json) && !dumb)
}

/// Whether this is CI. Any value counts, empty included: a dev image must never slip into CI
/// (INV-02), and nobody answers a question there.
fn in_ci() -> bool {
    std::env::var_os("CI").is_some()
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

/// Where runs keep their worktrees, and `branch` its clean checkout.
fn worktrees_dir() -> PathBuf {
    std::env::temp_dir().join("microbox-worktrees")
}

/// Why there is no program to start, and the exit code for that.
type NotFound = (ExitCode, String);

/// The runtime and `cosign` that `install.sh` put beside this program, if it did (ADR-0018).
fn private_copies() -> Result<Option<PrivateCopies>, NotFound> {
    PrivateCopies::of_this_program().map_err(|e| (ExitCode::PreflightFailed, e.to_string()))
}

/// This installation's `cosign`, else the one on `PATH`.
fn find_cosign() -> Result<PathBuf, NotFound> {
    Ok(private_copies()?.map_or_else(|| "cosign".into(), |copies| copies.cosign()))
}

fn cosign(json: bool) -> Result<PathBuf, ExitCode> {
    find_cosign().map_err(|(code, e)| fail(json, code, &e))
}

/// The runtime of this installation, with everything of its boxes in `~/.microbox`, else the
/// host's microsandbox.
fn find_runtime() -> Result<MicrosandboxRuntime, NotFound> {
    let runtime = match private_copies()? {
        None => MicrosandboxRuntime::new(),
        Some(copies) => {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let Some(home) = home.filter(|home| home.is_absolute()) else {
                return Err((ExitCode::Usage, "HOME is not an absolute path".to_owned()));
            };
            // Not deeper: the runtime puts sockets below it, whose paths have at most 107 bytes.
            MicrosandboxRuntime::with_private_copy(copies.msb(), home.join(".microbox"))
        }
    };
    runtime.map_err(|e| (ExitCode::InternalError, e.to_string()))
}

fn runtime(json: bool) -> Result<MicrosandboxRuntime, ExitCode> {
    find_runtime().map_err(|(code, e)| fail(json, code, &e))
}

/// What `run` and `stop` share: the host-wide state directory and the runtime adapter
/// (creating it starts no box and reads no runtime state). On failure, reports it and returns
/// the exit code.
fn host_setup(
    explicit_state_dir: Option<PathBuf>,
    json: bool,
) -> Result<(PathBuf, MicrosandboxRuntime), ExitCode> {
    let state_dir = state_dir(explicit_state_dir).map_err(|e| fail(json, ExitCode::Usage, &e))?;
    Ok((state_dir, runtime(json)?))
}

fn run_command(args: RunArgs) -> ExitCode {
    let (state_dir, runtime) = match host_setup(args.state_dir, args.json) {
        Ok(setup) => setup,
        Err(code) => return code,
    };
    // The workspace comes from the same base commit as the project policy; without `--base`,
    // from HEAD of the repository in the current directory.
    let base = args.policy.base.clone().unwrap_or_else(|| BaseCommit {
        repo: ".".into(),
        rev: "HEAD".to_owned(),
    });
    let pinned = match PinnedImages::builtin() {
        Ok(pinned) => pinned,
        Err(e) => return fail(args.json, ExitCode::InternalError, &e.to_string()),
    };
    let cosign = match cosign(args.json) {
        Ok(cosign) => cosign,
        Err(code) => return code,
    };
    // With a store, everything signed comes from there and nothing from the network (ADR-0015).
    let store = args
        .store
        .map(|dir| ImageStore::with_cosign(dir, cosign.clone()));
    let (verifier, fetcher): (Arc<dyn ImageVerifier>, Arc<dyn BundleFetcher>) = match &store {
        Some(store) => (Arc::new(store.clone()), Arc::new(store.clone())),
        None => (
            Arc::new(CosignVerifier::with_program(cosign.clone())),
            Arc::new(CosignFetcher::with_program(cosign)),
        ),
    };
    let toolchains = match PinnedToolchains::builtin() {
        Ok(pinned) => ToolchainSupply {
            pinned,
            verifier: Arc::clone(&verifier),
            fetcher,
        },
        Err(e) => return fail(args.json, ExitCode::InternalError, &e.to_string()),
    };
    if let ImageChoice::Dev(reference) = &args.image {
        say(&format!(
            "WARNING: --dev-image {reference}: this image is NOT verified (no pinned \
             digest, no signature check). Every event of this run is tagged `dev_image`. Never \
             use it for real work; it is refused when CI is set."
        ));
    }
    let image = ImageRequest {
        choice: args.image,
        pinned,
        verifier,
        store,
        ci: in_ci(),
    };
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
            keyring: Keyring::new(),
            terminal: (!args.json && !in_ci()).then(Terminal::default),
            source_overrides: args.secret_sources,
        },
        hook_timeout: DEFAULT_HOOK_TIMEOUT,
        state_dir,
        limits: Limits::default(),
        workspace: WorkspaceRequest {
            base,
            worktrees_dir: worktrees_dir(),
        },
        image,
        toolchains,
        packages: args.packages,
        // Nothing on the command line of `run` asks for an agent bundle (INV-06).
        agent: None,
    };
    let outcome = run(request, &runtime);
    for warning in &outcome.warnings {
        say(warning);
    }
    if args.json {
        println!("{}", outcome.summary_json());
    } else {
        match outcome.status.error() {
            None => say(&format!("run {} succeeded", outcome.run_id)),
            Some(error) => say(&format!(
                "run {} {}: {error}",
                outcome.run_id,
                outcome.exit_code().name().replace('_', " ")
            )),
        }
        if let Some(file) = &outcome.events_file {
            Screen::stderr(false).say_unbroken(&format!("events in {}", file.display()));
        }
        if let Some(file) = &outcome.patch_file {
            Screen::stderr(false).say_unbroken(&format!("patch in {}", file.display()));
        }
    }
    outcome.exit_code()
}

fn fetch_command(args: FetchArgs) -> ExitCode {
    let internal = |e: String| fail(args.json, ExitCode::InternalError, &e);
    let images = match PinnedImages::builtin() {
        Ok(pinned) => pinned,
        Err(e) => return internal(e.to_string()),
    };
    let toolchains = match PinnedToolchains::builtin() {
        Ok(pinned) => pinned,
        Err(e) => return internal(e.to_string()),
    };
    // All names are looked up before the first download.
    let mut wanted = Vec::new();
    for name in &args.images {
        let Some(image) = images.get(name) else {
            let known: Vec<&str> = images.names().collect();
            let error = format!("no pinned image `{name}` (pinned: {})", known.join(", "));
            return fail(args.json, ExitCode::ImageRejected, &error);
        };
        wanted.push((name.clone(), image, ExitCode::ImageRejected));
    }
    for toolchain in &args.toolchains {
        let Some(bundle) = toolchains.get(toolchain) else {
            let known: Vec<String> = toolchains.available().map(|t| t.to_string()).collect();
            let error = format!(
                "no pinned toolchain `{toolchain}` (pinned: {})",
                known.join(", ")
            );
            return fail(args.json, ExitCode::ToolchainRejected, &error);
        };
        wanted.push((toolchain.to_string(), bundle, ExitCode::ToolchainRejected));
    }
    let cosign = match cosign(args.json) {
        Ok(cosign) => cosign,
        Err(code) => return code,
    };
    let store = ImageStore::with_cosign(&args.store, cosign.clone());
    let fetcher = CosignFetcher::with_program(cosign);
    let mut report = FetchReport::default();
    for (name, image, rejected) in wanted {
        let fetched = match store.fetch(image, &fetcher) {
            Ok(fetched) => fetched,
            Err(e @ StoreError::Refused { .. }) => {
                return fail(args.json, rejected, &e.to_string());
            }
            Err(e @ StoreError::Unusable { .. }) => return internal(e.to_string()),
        };
        say(&format!("{name} ({image}): {}", fetched.name()));
        report.stored.push((name, image.clone(), fetched));
    }
    if args.json {
        println!("{}", report.summary_json());
    }
    ExitCode::Success
}

fn stop_command(args: StopArgs) -> ExitCode {
    let (state_dir, runtime) = match host_setup(args.state_dir, args.json) {
        Ok(setup) => setup,
        Err(code) => return code,
    };
    let report = stop_all(&state_dir, &runtime);
    if args.json {
        println!("{}", report.summary_json());
    } else {
        say(&format!("stopped {} box(es)", report.stopped.len()));
        for (id, error) in &report.failed {
            say(&format!("cannot stop box {}: {error}", id.as_str()));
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
            let error = format!(
                "no event file for run `{}` ({} not found)",
                args.run,
                file.display()
            );
            return fail(args.json, ExitCode::Usage, &error);
        }
        Err(e) => {
            let error = format!("cannot read {}: {e}", file.display());
            return fail(args.json, ExitCode::InternalError, &error);
        }
    };
    match EventsReport::from_jsonl(&text, &args.types) {
        Ok(report) if args.json => println!("{}", report.to_json()),
        Ok(report) => print!("{}", for_stdout(&report.to_human())),
        Err(e) => {
            let error = format!("cannot read {}: {e}", file.display());
            return fail(args.json, ExitCode::InternalError, &error);
        }
    }
    ExitCode::Success
}

fn branch_command(args: BranchArgs) -> ExitCode {
    let made = create_branch(&BranchRequest {
        repo: PathBuf::from("."),
        run_id: args.run_id,
        events_dir: args.events_dir,
        worktrees_dir: worktrees_dir(),
    });
    match made {
        Ok(branch) if args.json => println!("{}", branch.summary_json()),
        Ok(branch) => {
            for line in branch.to_human().lines() {
                say(line);
            }
        }
        Err(e) => return fail(args.json, e.exit_code(), &e.to_string()),
    }
    ExitCode::Success
}

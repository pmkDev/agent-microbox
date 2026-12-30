//! `microbox claude "<task>"`: a thin shell over `microbox::claude`. It decides one thing itself,
//! whether anybody is there to be asked.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use microbox::{
    AgentBundle, CLAUDE_CODE, ClaudeRequest, CosignFetcher, CosignVerifier, CurlFetcher,
    DEFAULT_EVENTS_DIR, ExitCode, HostEnv, ImageChoice, ImageRequest, Keyring, KvmProbe,
    PinnedImages, PinnedToolchains, Screen, SecretProviders, Terminal, ToolchainSupply, claude,
};

/// Claude Code comes from its maker as an agent bundle, so the image needs none.
const IMAGE: &str = "microbox-base";

#[derive(Debug)]
pub struct ClaudeArgs {
    task: String,
    events_dir: PathBuf,
    state_dir: Option<PathBuf>,
    pub json: bool,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<ClaudeArgs, String> {
    let mut tasks = Vec::new();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut state_dir = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--events-dir" => events_dir = PathBuf::from(value("--events-dir")?),
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--json" => json = true,
            "--" => tasks.extend(args.by_ref()),
            option if option.starts_with('-') => {
                return Err(format!(
                    "unknown option `{option}` for `claude`. A task that starts with `-` goes \
                     after `--`: microbox claude -- \"<task>\""
                ));
            }
            _ => tasks.push(arg),
        }
    }
    let mut tasks = tasks.into_iter();
    let task = tasks.next().filter(|task| !task.trim().is_empty());
    let task = task.ok_or("`claude` needs a task: microbox claude \"Fix the failing test\"")?;
    if tasks.next().is_some() {
        return Err("`claude` takes one task. Put it in quotes: microbox claude \"<task>\"".into());
    }
    Ok(ClaudeArgs {
        task,
        events_dir,
        state_dir,
        json,
    })
}

pub fn run(args: ClaudeArgs) -> ExitCode {
    let json = args.json;
    let (state_dir, runtime) = match crate::host_setup(args.state_dir, json) {
        Ok(setup) => setup,
        Err(code) => return code,
    };
    let pinned = PinnedImages::builtin().map_err(|e| e.to_string());
    let toolchains = PinnedToolchains::builtin().map_err(|e| e.to_string());
    let (pinned, toolchains) = match pinned.and_then(|p| Ok((p, toolchains?))) {
        Ok(pins) => pins,
        Err(e) => return crate::fail(json, ExitCode::InternalError, &e),
    };
    // An installation starts only its own copy (ADR-0018).
    let cosign = match crate::cosign(json) {
        Ok(cosign) => cosign,
        Err(code) => return code,
    };
    let request = ClaudeRequest {
        task: args.task,
        repo: PathBuf::from("."),
        events_dir: args.events_dir,
        worktrees_dir: crate::worktrees_dir(),
        state_dir,
        // Always the real device (INV-01).
        kvm: KvmProbe::default(),
        secrets: SecretProviders {
            env: HostEnv::from_process(),
            keyring: Keyring::new(),
            terminal: is_anybody_there(json).then(Terminal::default),
            ..SecretProviders::default()
        },
        image: ImageRequest {
            choice: ImageChoice::Pinned(IMAGE.to_owned()),
            pinned,
            verifier: Arc::new(CosignVerifier::with_program(cosign.clone())),
            store: None,
            ci: crate::in_ci(),
        },
        toolchains: ToolchainSupply {
            pinned: toolchains,
            verifier: Arc::new(CosignVerifier::with_program(cosign.clone())),
            fetcher: Arc::new(CosignFetcher::with_program(cosign)),
        },
        agent: AgentBundle {
            recipe: CLAUDE_CODE,
            fetcher: Arc::new(CurlFetcher::new()),
        },
    };
    let dumb = std::env::var_os("TERM").is_none_or(|term| term.is_empty() || term == "dumb");
    let live = is_anybody_there(json) && !dumb;
    let screen = Arc::new(Screen::stderr(live));
    match claude(request, &runtime, &screen) {
        Ok(report) => {
            if json {
                println!("{}", report.outcome.summary_json());
            }
            report.exit_code()
        }
        Err(e) => crate::fail(json, e.exit_code(), &e.to_string()),
    }
}

/// Whether questions may be asked: not for a machine caller, not in CI, and only when a person
/// reads the messages and can type.
fn is_anybody_there(json: bool) -> bool {
    !json && !crate::in_ci() && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

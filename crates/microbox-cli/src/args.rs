//! Command-line parsing with the standard library only (keeps argument parsers out of the TCB
//! while the surface is this small).

use std::collections::BTreeMap;
use std::path::PathBuf;

use microbox::{
    AgentCommand, BaseCommit, DEFAULT_EVENTS_DIR, ImageChoice, PolicyRequest, RunId, SecretSource,
    Toolchain, profile_names,
};

use crate::claude::ClaudeArgs;
use crate::demo::DemoArgs;
use crate::key::KeyArgs;
use crate::setup::SetupArgs;
use crate::update::UpdateArgs;

pub const USAGE: &str = "\
Usage:
  microbox claude \"<task>\" [--events-dir <dir>] [--state-dir <dir>] [--json]
  microbox setup [--yes | --check [--json]]
  microbox run --task <command> [--profile <name>]... [--base <rev>] [--events-dir <dir>]
               [--keepassxc-db <file>] [--secret-source <NAME>=<source>]...
               [--state-dir <dir>] [--image <name> | --dev-image <reference>]
               [--toolchain <name>@<version>]... [--packages <folder>] [--store <dir>] [--json]
  microbox fetch --store <dir> [--image <name>]... [--toolchain <name>@<version>]... [--json]
  microbox stop --all [--state-dir <dir>] [--json]
  microbox events <run-id | event-file> [--type <type>]... [--events-dir <dir>] [--json]
  microbox branch <run-id> [--events-dir <dir>] [--json]
  microbox demo [--state-dir <dir>] [--json]
  microbox key store <NAME> [--stdin] [--json]
  microbox key remove <NAME> [--json]
  microbox update [--json]
  microbox --version [--json]
  microbox --help

claude lets Claude Code work on a copy of the last commit of the current repository, in a box, and
offers you its changes on a new branch. It takes an API key or your own subscription token, and
asks before the project policy of a repository applies for the first time.

setup looks at everything that microbox needs on this machine, says what is missing, asks before
each step that brings it, and offers the demo and a first run. --yes says yes to every step;
--check only looks and changes nothing.

run runs any command inside a box (microVM). Profiles: offline (default), llm-anthropic
(Claude subscription token), llm-anthropic-key (Anthropic API key), amp-forwarder.
--base reads the project policy (.microbox.toml) from that commit of the current repository.
--image picks a pinned, signature-verified image (default microbox-claude); --dev-image boots
an unverified local image, warns, tags every event and is refused when CI is set.
--toolchain copies a pinned, signature-verified toolchain into the box (e.g. python@3.13.18).
--packages copies a folder of packages, which you have downloaded and checked, into the box as
/opt/microbox/packages.
fetch puts pinned images and toolchains into an image store; --store runs from it and takes
nothing from the network.
--secret-source reads a policy secret from another source on this host (env:<VAR>,
keepassxc:<entry>, keyring, prompt); --keepassxc-db names the database for keepassxc sources.
key asks for a secret on the terminal and stores it in the desktop's credential store, where the
source keyring finds it; --stdin reads it from stdin instead. A secret is never an argument.
It stores no Claude subscription token: take the source prompt or env for that.
branch commits the changes of a run, unsigned, to the new branch microbox/<run-id> of the current
repository. Your checkout stays as it is.
demo runs a hostile script in a box, on an invented repository with a made-up key, and reports
what it tried and what stopped it. It needs no account and works from any directory.
update installs the newest release, for a microbox that install.sh installed. On a terminal,
run, claude, demo and fetch look for one themselves, at most once a day;
MICROBOX_NO_UPDATE_CHECK=1 turns that off.
Exit codes: docs/configuration.md.
";

/// The image a run boots unless `--image` or `--dev-image` says otherwise.
const DEFAULT_IMAGE: &str = "microbox-claude";

#[derive(Debug)]
pub enum Command {
    Help,
    Version(VersionArgs),
    Run(Box<RunArgs>),
    Claude(ClaudeArgs),
    Fetch(FetchArgs),
    StopAll(StopArgs),
    Events(EventsArgs),
    Key(KeyArgs),
    Branch(BranchArgs),
    Demo(DemoArgs),
    Update(UpdateArgs),
    Setup(SetupArgs),
}

impl Command {
    /// Whether a newer release may be offered before this command, if somebody is there. Only before
    /// one that takes its time anyway, uses the network and is not needed in a hurry, and never
    /// before one whose output is all that counts. Every new command has to decide.
    pub fn may_offer_update(&self) -> bool {
        match self {
            // With an image store a run takes nothing from the network.
            Command::Run(args) => !args.json && args.store.is_none(),
            Command::Claude(args) => !args.json,
            Command::Fetch(args) => !args.json,
            Command::Demo(args) => !args.json,
            Command::StopAll(_) => false,
            Command::Help
            | Command::Version(_)
            | Command::Events(_)
            | Command::Key(_)
            | Command::Branch(_)
            | Command::Update(_)
            // The installer that brought this version points to it.
            | Command::Setup(_) => false,
        }
    }
}

#[derive(Debug)]
pub struct RunArgs {
    pub task: AgentCommand,
    pub policy: PolicyRequest,
    pub events_dir: PathBuf,
    pub keepassxc_db: Option<PathBuf>,
    pub secret_sources: BTreeMap<String, SecretSource>,
    /// `None`: the host default (see `main::default_state_dir`).
    pub state_dir: Option<PathBuf>,
    pub image: ImageChoice,
    /// The folder of prepared packages.
    pub packages: Option<PathBuf>,
    /// The image store that image and toolchains come from, instead of the registry.
    pub store: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug)]
pub struct FetchArgs {
    pub store: PathBuf,
    /// Names of pinned images.
    pub images: Vec<String>,
    pub toolchains: Vec<Toolchain>,
    pub json: bool,
}

#[derive(Debug)]
pub struct VersionArgs {
    pub json: bool,
}

#[derive(Debug)]
pub struct StopArgs {
    pub state_dir: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug)]
pub struct EventsArgs {
    /// A run id (looked up in `events_dir`) or the path of an event file.
    pub run: String,
    /// Keep only events of these types; empty keeps all.
    pub types: Vec<String>,
    pub events_dir: PathBuf,
    pub json: bool,
}

#[derive(Debug)]
pub struct BranchArgs {
    pub run_id: RunId,
    pub events_dir: PathBuf,
    pub json: bool,
}

impl EventsArgs {
    /// The event file to read: `run` itself if it names an existing file, otherwise
    /// `<events_dir>/<run>.jsonl`.
    pub fn event_file(&self) -> PathBuf {
        let path = PathBuf::from(&self.run);
        if path.is_file() {
            path
        } else {
            self.events_dir.join(format!("{}.jsonl", self.run))
        }
    }
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    match args.next().as_deref() {
        None | Some("--help" | "-h" | "help") => Ok(Command::Help),
        Some("--version") => parse_version(args).map(Command::Version),
        Some("run") => parse_run(args).map(Box::new).map(Command::Run),
        Some("claude") => crate::claude::parse(args).map(Command::Claude),
        Some("fetch") => parse_fetch(args).map(Command::Fetch),
        Some("stop") => parse_stop(args).map(Command::StopAll),
        Some("events") => parse_events(args).map(Command::Events),
        Some("key") => crate::key::parse(args).map(Command::Key),
        Some("branch") => parse_branch(args).map(Command::Branch),
        Some("demo") => crate::demo::parse(args).map(Command::Demo),
        Some("update") => crate::update::parse(args).map(Command::Update),
        Some("setup") => crate::setup::parse(args).map(Command::Setup),
        Some(other) => Err(format!("unknown command `{other}`")),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<RunArgs, String> {
    let mut task = None;
    let mut policy = PolicyRequest::default();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut keepassxc_db = None;
    let mut secret_sources = BTreeMap::new();
    let mut state_dir = None;
    let mut image = None;
    let mut packages = None;
    let mut store = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--image" | "--dev-image" => {
                if image.is_some() {
                    return Err("give at most one of `--image` and `--dev-image`".to_owned());
                }
                let reference = value(&arg)?;
                if reference.is_empty() || reference.starts_with('-') {
                    return Err(format!("`{arg}` needs an image, got `{reference}`"));
                }
                image = Some(if arg == "--image" {
                    ImageChoice::Pinned(reference)
                } else {
                    ImageChoice::Dev(reference)
                });
            }
            "--keepassxc-db" => keepassxc_db = Some(PathBuf::from(value("--keepassxc-db")?)),
            "--secret-source" => {
                let spec = value("--secret-source")?;
                let (name, source) = spec
                    .split_once('=')
                    .ok_or("`--secret-source` needs `<NAME>=<source>`")?;
                let source = SecretSource::parse(source, name)?;
                if secret_sources.insert(name.to_owned(), source).is_some() {
                    return Err(format!("`--secret-source` names `{name}` twice"));
                }
            }
            "--toolchain" => {
                let toolchain = Toolchain::parse(&value("--toolchain")?)?;
                let named = |t: &Toolchain| t.name() == toolchain.name();
                if policy.toolchains.iter().any(named) {
                    return Err(format!("`--toolchain` names `{}` twice", toolchain.name()));
                }
                policy.toolchains.push(toolchain);
            }
            "--packages" => {
                if packages.is_some() {
                    return Err("give `--packages` at most once".to_owned());
                }
                let folder = value("--packages")?;
                if folder.is_empty() {
                    return Err("`--packages` needs a folder".to_owned());
                }
                packages = Some(PathBuf::from(folder));
            }
            "--store" => set_store(&mut store, value("--store")?)?,
            "--task" => task = Some(AgentCommand::new(value("--task")?)),
            "--profile" => {
                let name = value("--profile")?;
                if !profile_names().any(|known| known == name) {
                    let known: Vec<&str> = profile_names().collect();
                    return Err(format!(
                        "unknown profile `{name}` (known: {})",
                        known.join(", ")
                    ));
                }
                policy.profiles.push(name);
            }
            "--base" => {
                policy.base = Some(BaseCommit {
                    repo: PathBuf::from("."),
                    rev: value("--base")?,
                })
            }
            "--events-dir" => events_dir = PathBuf::from(value("--events-dir")?),
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `run`")),
        }
    }
    if store.is_some() && matches!(image, Some(ImageChoice::Dev(_))) {
        return Err("`--dev-image` does not come from an image store: leave out `--store`".into());
    }
    let task = task.ok_or("`run` needs `--task <command>`")?;
    Ok(RunArgs {
        task,
        policy,
        events_dir,
        keepassxc_db,
        secret_sources,
        state_dir,
        image: image.unwrap_or_else(|| ImageChoice::Pinned(DEFAULT_IMAGE.to_owned())),
        packages,
        store,
        json,
    })
}

fn set_store(store: &mut Option<PathBuf>, dir: String) -> Result<(), String> {
    if store.is_some() {
        return Err("give `--store` at most once".to_owned());
    }
    if dir.is_empty() {
        return Err("`--store` needs a directory".to_owned());
    }
    *store = Some(PathBuf::from(dir));
    Ok(())
}

fn parse_fetch(mut args: impl Iterator<Item = String>) -> Result<FetchArgs, String> {
    let mut store = None;
    let mut images = Vec::new();
    let mut toolchains = Vec::new();
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--store" => set_store(&mut store, value("--store")?)?,
            "--image" => images.push(value("--image")?),
            "--toolchain" => toolchains.push(Toolchain::parse(&value("--toolchain")?)?),
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `fetch`")),
        }
    }
    let store = store.ok_or("`fetch` needs `--store <dir>`")?;
    if images.is_empty() && toolchains.is_empty() {
        return Err("`fetch` needs at least one `--image` or `--toolchain`".to_owned());
    }
    Ok(FetchArgs {
        store,
        images,
        toolchains,
        json,
    })
}

fn parse_version(args: impl Iterator<Item = String>) -> Result<VersionArgs, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `--version`")),
        }
    }
    Ok(VersionArgs { json })
}

fn parse_stop(mut args: impl Iterator<Item = String>) -> Result<StopArgs, String> {
    let mut all = false;
    let mut state_dir = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--all" => all = true,
            "--state-dir" => {
                state_dir = Some(PathBuf::from(
                    args.next().ok_or("`--state-dir` needs a value")?,
                ));
            }
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `stop`")),
        }
    }
    if !all {
        return Err("`stop` needs `--all` (stopping single boxes is not supported)".to_owned());
    }
    Ok(StopArgs { state_dir, json })
}

fn parse_events(mut args: impl Iterator<Item = String>) -> Result<EventsArgs, String> {
    let mut run = None;
    let mut types = Vec::new();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--type" => types.push(value("--type")?),
            "--events-dir" => events_dir = PathBuf::from(value("--events-dir")?),
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `events`"));
            }
            other if run.is_none() => run = Some(other.to_owned()),
            other => return Err(format!("unexpected argument `{other}` for `events`")),
        }
    }
    let run = run.ok_or("`events` needs a run id or an event file")?;
    Ok(EventsArgs {
        run,
        types,
        events_dir,
        json,
    })
}

fn parse_branch(mut args: impl Iterator<Item = String>) -> Result<BranchArgs, String> {
    let mut run_id = None;
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--events-dir" => {
                events_dir = PathBuf::from(args.next().ok_or("`--events-dir` needs a value")?);
            }
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `branch`"));
            }
            other if run_id.is_none() => {
                run_id = Some(RunId::parse(other).ok_or(format!(
                    "`{other}` is not a run id (like 20261201T221500Z-3f9a0c1d2e4b5a69)"
                ))?);
            }
            other => return Err(format!("unexpected argument `{other}` for `branch`")),
        }
    }
    Ok(BranchArgs {
        run_id: run_id.ok_or("`branch` needs a run id")?,
        events_dir,
        json,
    })
}

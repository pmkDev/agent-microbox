//! Command-line parsing with the standard library only (keeps argument parsers out of the TCB
//! while the surface is this small).

use std::path::PathBuf;

use microbox::{AgentCommand, Profile};

pub const USAGE: &str = "\
Usage:
  microbox run --task <command> [--profile offline] [--events-dir <dir>] [--state-dir <dir>] [--json]
  microbox stop --all [--state-dir <dir>] [--json]
  microbox events <run-id | event-file> [--type <type>]... [--events-dir <dir>] [--json]
  microbox --help

Runs a coding agent inside a box (microVM). Exit codes: docs/configuration.md.
";

const DEFAULT_EVENTS_DIR: &str = ".microbox-runs";

#[derive(Debug)]
pub enum Command {
    Help,
    Run(RunArgs),
    StopAll(StopArgs),
    Events(EventsArgs),
}

#[derive(Debug)]
pub struct RunArgs {
    pub task: AgentCommand,
    pub profile: Profile,
    pub events_dir: PathBuf,
    /// `None`: the host default (see `main::default_state_dir`).
    pub state_dir: Option<PathBuf>,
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
        Some("run") => parse_run(args).map(Command::Run),
        Some("stop") => parse_stop(args).map(Command::StopAll),
        Some("events") => parse_events(args).map(Command::Events),
        Some(other) => Err(format!("unknown command `{other}`")),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<RunArgs, String> {
    let mut task = None;
    let mut profile = Profile::default();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut state_dir = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--task" => task = Some(AgentCommand::new(value("--task")?)),
            "--profile" => profile = value("--profile")?.parse().map_err(|e| format!("{e}"))?,
            "--events-dir" => events_dir = PathBuf::from(value("--events-dir")?),
            "--state-dir" => state_dir = Some(PathBuf::from(value("--state-dir")?)),
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `run`")),
        }
    }
    let task = task.ok_or("`run` needs `--task <command>`")?;
    Ok(RunArgs {
        task,
        profile,
        events_dir,
        state_dir,
        json,
    })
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

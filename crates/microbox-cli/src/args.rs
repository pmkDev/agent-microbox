//! Command-line parsing with the standard library only (keeps argument parsers out of the TCB
//! while the surface is this small).

use std::path::PathBuf;

use microbox::{AgentCommand, Profile};

pub const USAGE: &str = "\
Usage:
  microbox run --task <command> [--profile offline] [--repo <dir>] [--base <rev>]
               [--events-dir <dir>] [--json]
  microbox --help

Runs a coding agent inside a box (microVM) on a clean copy of the base commit (default: HEAD
of the repository in the current directory). Exit codes: docs/configuration.md.
";

const DEFAULT_EVENTS_DIR: &str = ".microbox-runs";

#[derive(Debug)]
pub enum Command {
    Help,
    Run(RunArgs),
}

#[derive(Debug)]
pub struct RunArgs {
    pub task: AgentCommand,
    pub profile: Profile,
    pub events_dir: PathBuf,
    pub repo: PathBuf,
    pub base: String,
    pub json: bool,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    match args.next().as_deref() {
        None | Some("--help" | "-h" | "help") => Ok(Command::Help),
        Some("run") => parse_run(args).map(Command::Run),
        Some(other) => Err(format!("unknown command `{other}`")),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<RunArgs, String> {
    let mut task = None;
    let mut profile = Profile::default();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut repo = PathBuf::from(".");
    let mut base = "HEAD".to_owned();
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
            "--task" => task = Some(AgentCommand::new(value("--task")?)),
            "--profile" => profile = value("--profile")?.parse().map_err(|e| format!("{e}"))?,
            "--events-dir" => events_dir = PathBuf::from(value("--events-dir")?),
            "--repo" => repo = PathBuf::from(value("--repo")?),
            "--base" => base = value("--base")?,
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `run`")),
        }
    }
    let task = task.ok_or("`run` needs `--task <command>`")?;
    Ok(RunArgs {
        task,
        profile,
        events_dir,
        repo,
        base,
        json,
    })
}

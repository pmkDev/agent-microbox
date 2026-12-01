//! Command-line parsing with the standard library only (keeps argument parsers out of the TCB
//! while the surface is this small).

use std::path::PathBuf;

use microbox::{AgentCommand, BaseCommit, PolicyRequest, profile_names};

pub const USAGE: &str = "\
Usage:
  microbox run --task <command> [--profile <name>]... [--base <rev>] [--events-dir <dir>] [--json]
  microbox --help

Runs a coding agent inside a box (microVM). Profiles: offline (default), llm-anthropic.
--base reads the project policy (.microbox.toml) from that commit of the current repository.
Exit codes: docs/configuration.md.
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
    pub policy: PolicyRequest,
    pub events_dir: PathBuf,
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
    let mut policy = PolicyRequest::default();
    let mut events_dir = PathBuf::from(DEFAULT_EVENTS_DIR);
    let mut json = false;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("`{name}` needs a value"));
        match arg.as_str() {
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
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `run`")),
        }
    }
    let task = task.ok_or("`run` needs `--task <command>`")?;
    Ok(RunArgs {
        task,
        policy,
        events_dir,
        json,
    })
}

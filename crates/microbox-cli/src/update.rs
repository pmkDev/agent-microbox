//! `microbox update`, and the offer of a newer release before another command: thin shells over
//! `microbox::Updater`. They decide whether anybody is there to be asked, and ask.

use std::io::IsTerminal;
use std::time::SystemTime;

use microbox::{
    EVENT_SCHEMA_VERSION, ExitCode, Installation, ReleaseVersion, Terminal, TerminalError,
    UpdateError, Updater,
};

use crate::args::Command;

#[derive(Debug)]
pub struct UpdateArgs {
    json: bool,
}

pub fn parse(args: impl Iterator<Item = String>) -> Result<UpdateArgs, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `update`")),
        }
    }
    Ok(UpdateArgs { json })
}

/// `microbox update`: the user has decided already, so nothing is asked.
pub fn run(args: UpdateArgs) -> ExitCode {
    let updater = match Installation::of_this_program() {
        Ok(installation) => match crate::state_dir(None) {
            Ok(state_dir) => Updater::new(installation, state_dir),
            Err(e) => return crate::fail(args.json, ExitCode::Usage, &e),
        },
        Err(e) => return crate::fail(args.json, e.exit_code(), &e.to_string()),
    };
    match update(&updater) {
        Ok((installed, newest)) => {
            if args.json {
                let result = if installed == updater.installation().version() {
                    "current"
                } else {
                    "updated"
                };
                // Versions are digits and dots: nothing that JSON escapes.
                println!(
                    r#"{{"schema_version":{EVENT_SCHEMA_VERSION},"result":"{result}","installed":"{installed}","newest":"{newest}"}}"#
                );
            }
            ExitCode::Success
        }
        Err(e) => crate::fail(args.json, e.exit_code(), &e.to_string()),
    }
}

/// Installs the newest release if it is newer. Returns the version that is installed now, and the
/// newest one.
fn update(updater: &Updater) -> Result<(ReleaseVersion, ReleaseVersion), UpdateError> {
    let ours = updater.installation().version();
    let newest = updater.newest(SystemTime::now())?;
    if newest > ours {
        install(updater, newest)?;
        return Ok((newest, newest));
    }
    say(&if newest == ours {
        format!("microbox {ours} is the newest release")
    } else {
        format!("microbox {ours} is newer than the newest release, {newest}, and stays")
    });
    Ok((ours, newest))
}

fn install(updater: &Updater, version: ReleaseVersion) -> Result<(), UpdateError> {
    updater.install(version)?;
    let before = updater.installation();
    say(&format!(
        "microbox {} is still in {}, because a run may use it. Delete that directory when none does",
        before.version(),
        before.dir().display()
    ));
    Ok(())
}

/// Offers a newer release before `command`, if this is a moment for it. The command goes on
/// afterwards, with this version, whatever comes of it. Only Ctrl-C ends it here.
pub fn offer_before(command: &Command) -> Result<(), ExitCode> {
    if !command.may_offer_update() || !is_wanted() {
        return Ok(());
    }
    // One that cannot update itself does not ask GitHub either.
    let (Ok(installation), Ok(state_dir)) =
        (Installation::of_this_program(), crate::state_dir(None))
    else {
        return Ok(());
    };
    let updater = Updater::new(installation, state_dir);
    let Some(version) = updater.offer(SystemTime::now()) else {
        return Ok(());
    };
    // The user can have sent this command to the background while it waited for GitHub. What is left
    // of that moment, between this look and the question, ends as with any program that asks: it is
    // stopped until `fg`.
    if !Terminal::default().is_ours() {
        return Ok(());
    }
    let question = format!(
        "microbox: microbox {version} is out, you have {}. What is new and what breaks:\n  {}\n\
         Install it now (about 270 MB)? [y/N] ",
        updater.installation().version(),
        version.notes()
    );
    // Without echo: a command can ask for a key next, and whoever types that too early must not see
    // it on the screen.
    let answer = match Terminal::default().ask_hidden(&question) {
        Ok(answer) => answer.expose().trim().to_lowercase(),
        Err(TerminalError::Interrupted) => {
            return Err(crate::fail(false, ExitCode::InternalError, "interrupted"));
        }
        Err(_) => return Ok(()),
    };
    match answer.as_str() {
        "y" | "yes" => match install(&updater, version) {
            Ok(()) => say(&format!(
                "this command goes on with microbox {}, the next one starts {version}",
                updater.installation().version()
            )),
            Err(e) => say(&format!(
                "{e}. This command goes on with microbox {}",
                updater.installation().version()
            )),
        },
        "" | "n" | "no" => match updater.decline(version) {
            Ok(()) => say(&format!(
                "not installed, and {version} is not offered again. `microbox update` installs it"
            )),
            Err(e) => say(&format!(
                "not installed, but that cannot be remembered: {e}"
            )),
        },
        _ => say("that is neither yes nor no, so nothing was installed. Another day it asks again"),
    }
    Ok(())
}

/// Whether somebody is there who can read and answer the question, and wants it at all.
/// `MICROBOX_NO_UPDATE_CHECK` turns it off; `microbox update` still asks GitHub.
fn is_wanted() -> bool {
    let off = std::env::var_os("MICROBOX_NO_UPDATE_CHECK").is_some_and(|value| !value.is_empty());
    !off && !crate::in_ci()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
        && Terminal::default().is_ours()
}

fn say(message: &str) {
    eprintln!("microbox: {message}");
}

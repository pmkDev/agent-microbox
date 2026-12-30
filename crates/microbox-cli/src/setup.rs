//! `microbox setup`: a thin shell over `microbox::setup`.

use std::path::PathBuf;
use std::sync::Arc;

use microbox::{
    DEFAULT_EVENTS_DIR, ExitCode, SandboxRuntime, SetupRequest, Terminal, ThisMachine,
    check_machine, for_stdout, setup,
};

#[derive(Debug)]
pub struct SetupArgs {
    yes: bool,
    check: bool,
    json: bool,
}

pub fn parse(args: impl Iterator<Item = String>) -> Result<SetupArgs, String> {
    let (mut yes, mut check, mut json) = (false, false, false);
    for arg in args {
        match arg.as_str() {
            "--yes" => yes = true,
            "--check" => check = true,
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `setup`")),
        }
    }
    if yes && check {
        return Err("`--check` changes nothing, so it does not go with `--yes`".to_owned());
    }
    if json && !check {
        return Err("`setup` has `--json` only together with `--check`".to_owned());
    }
    Ok(SetupArgs { yes, check, json })
}

pub fn run(args: SetupArgs) -> ExitCode {
    let SetupArgs { yes, check, json } = args;
    let state_dir = match crate::state_dir(None) {
        Ok(dir) => dir,
        Err(e) => return crate::fail(json, ExitCode::Usage, &e),
    };
    // What is wrong with the installation itself is a finding like any other.
    let runtime = match crate::find_runtime() {
        Err((ExitCode::Usage, e)) => return crate::fail(json, ExitCode::Usage, &e),
        found => found.map_err(|(_, e)| e),
    };
    let cosign = crate::find_cosign().map_err(|(_, e)| e);
    // A question must not stop a setup that runs in the background.
    let ask = !check && crate::is_anybody_there(false) && Terminal::default().is_ours();
    let claude = crate::claude::request(
        String::new(),
        PathBuf::from(DEFAULT_EVENTS_DIR),
        state_dir,
        // Without `cosign` setup gets to nothing that starts it.
        cosign.clone().unwrap_or_default(),
        ask.then(Terminal::default),
    );
    let request = SetupRequest {
        machine: &ThisMachine,
        runtime: runtime
            .as_ref()
            .map(|runtime| runtime as &dyn SandboxRuntime)
            .map_err(Clone::clone),
        cosign,
        yes,
        claude: match claude {
            Ok(request) => request,
            Err(e) => return crate::fail(json, ExitCode::InternalError, &e),
        },
    };
    if !check {
        return setup(&request, &Arc::new(crate::screen(false)));
    }
    let report = check_machine(&request);
    if json {
        println!("{}", report.to_json());
    } else {
        print!("{}", for_stdout(&report.to_human()));
    }
    if let Some(error) = report.error() {
        crate::say(&error);
    }
    report.exit_code()
}

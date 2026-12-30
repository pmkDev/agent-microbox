//! `microbox demo`: a thin shell over `microbox::demo`.

use std::path::PathBuf;
use std::sync::Arc;

use microbox::{CosignVerifier, DemoRequest, ExitCode, KvmProbe, PinnedImages, demo, for_stdout};

#[derive(Debug)]
pub struct DemoArgs {
    pub state_dir: Option<PathBuf>,
    pub json: bool,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<DemoArgs, String> {
    let mut state_dir = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state-dir" => {
                state_dir = Some(PathBuf::from(
                    args.next().ok_or("`--state-dir` needs a value")?,
                ));
            }
            "--json" => json = true,
            other => return Err(format!("unknown option `{other}` for `demo`")),
        }
    }
    Ok(DemoArgs { state_dir, json })
}

pub fn command(args: DemoArgs) -> ExitCode {
    let (state_dir, runtime) = match crate::host_setup(args.state_dir, args.json) {
        Ok(setup) => setup,
        Err(code) => return code,
    };
    let pinned = match PinnedImages::builtin() {
        Ok(pinned) => pinned,
        Err(e) => return crate::fail(args.json, ExitCode::InternalError, &e.to_string()),
    };
    // An installation starts only its own copy (ADR-0018).
    let cosign = match crate::cosign(args.json) {
        Ok(cosign) => cosign,
        Err(code) => return code,
    };
    let request = DemoRequest {
        // Always the real device (INV-01).
        kvm: KvmProbe::default(),
        state_dir,
        pinned,
        verifier: Arc::new(CosignVerifier::with_program(cosign)),
    };
    if !args.json {
        crate::say(
            "starting a box for the demo. The first time, its image is downloaded, which can take \
             a few minutes.",
        );
    }
    let report = demo(&request, &runtime);
    if args.json {
        println!("{}", report.to_json());
    } else {
        print!("{}", for_stdout(&report.to_human()));
    }
    report.exit_code
}

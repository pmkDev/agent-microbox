//! `microbox-recorder --port <port> -- <command> [<argument>…]`, started as root by
//! `microbox-entrypoint`: runs the command with every program start reported to the host
//! service on that port. Exit code: the command's, or 125 when it could not be recorded.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use microbox_recorder::{Endpoint, HOST_SERVICE, supervise};

/// The CA of the runtime's TLS interception, which also covers the host service (ADR-0010).
const RUNTIME_CA: &str = "/.msb/tls/ca.pem";
const PATIENCE: Duration = Duration::from_secs(30);
const NOT_RECORDED: u8 = 125;

fn main() -> ExitCode {
    let Some((port, command)) = arguments(std::env::args_os().skip(1).collect()) else {
        eprintln!("usage: microbox-recorder --port <port> -- <command> [<argument>...]");
        return ExitCode::from(NOT_RECORDED);
    };
    let endpoint = Endpoint {
        address: format!("{HOST_SERVICE}:{port}"),
        ca: PathBuf::from(RUNTIME_CA),
        patience: PATIENCE,
    };
    match supervise(&endpoint, &command) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("microbox-recorder: {e}");
            ExitCode::from(NOT_RECORDED)
        }
    }
}

fn arguments(args: Vec<OsString>) -> Option<(u16, Vec<OsString>)> {
    let [flag, port, separator, command @ ..] = args.as_slice() else {
        return None;
    };
    let port = port.to_str()?.parse().ok().filter(|&p: &u16| p > 0)?;
    (flag == "--port" && separator == "--" && !command.is_empty()).then(|| (port, command.to_vec()))
}

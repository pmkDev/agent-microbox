//! Downloads with `curl`, which runs without a shell and with fixed arguments. It adds no HTTP
//! client to the trusted computing base, like `cosign` for signed images (ADR-0013).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use crate::child_env;

/// How much of curl's stderr goes into an error message.
const MAX_REASON: u64 = 600;

/// One request, over HTTPS only.
pub(crate) struct Request<'a> {
    /// The `curl` to start.
    pub(crate) program: &'a Path,
    pub(crate) url: &'a str,
    /// What this request adds to the arguments that all have.
    pub(crate) args: &'a [&'a str],
    /// More bytes than this end it.
    pub(crate) size: u64,
    pub(crate) timeout: Duration,
}

impl Request<'_> {
    /// Writes what curl prints into the empty file `out`. The error is a reason for people.
    pub(crate) fn run(&self, out: File) -> Result<(), String> {
        let failed = |e: io::Error| e.to_string();
        let written = out.try_clone().map_err(failed)?;
        // Empty environment plus the allowlist: no secret the CLI read from its own environment
        // reaches curl (INV-22). `-q` comes first, or curl reads the user's `.curlrc`.
        let mut child = child_env::command(self.program)
            .args(["-q", "--silent", "--show-error", "--fail"])
            .args(["--proto", "=https", "--connect-timeout", "30"])
            // For a curl that outlives a killed microbox; the limit below is the one that counts
            // and comes first.
            .args(["--max-time", &(self.timeout.as_secs() + 1).to_string()])
            .args(self.args)
            .args(["--url", self.url])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "cannot run `{}` ({e}); curl is required for downloads",
                    self.program.display()
                )
            })?;
        let deadline = Instant::now() + self.timeout;
        let success = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status.success();
            }
            if written.metadata().map_err(failed)?.len() > self.size {
                kill(&mut child);
                return Err(format!(
                    "it is larger than the {} bytes that it may have",
                    self.size
                ));
            }
            if Instant::now() >= deadline {
                kill(&mut child);
                return Err(format!(
                    "curl did not finish within {} s",
                    self.timeout.as_secs_f32()
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if success {
            return Ok(());
        }
        let mut stderr = Vec::new();
        if let Some(pipe) = child.stderr.take() {
            let _ = pipe.take(MAX_REASON).read_to_end(&mut stderr);
        }
        let reason: String = String::from_utf8_lossy(&stderr)
            .trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        Err(if reason.is_empty() {
            "curl failed without a reason".to_owned()
        } else {
            reason
        })
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

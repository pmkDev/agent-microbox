//! The production [`AgentFetcher`]: runs `curl`, without a shell and with fixed arguments.

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use super::{AgentFetcher, DownloadError};
use crate::child_env;

/// How long one download may take: the same as for a toolchain bundle.
const TIMEOUT: Duration = Duration::from_secs(600);
/// How much of curl's stderr goes into an error message.
const MAX_REASON: u64 = 600;

/// Downloads with `curl` over HTTPS only and without following a redirect: the address is the
/// one of the recipe. It adds no HTTP client to the trusted computing base, like `cosign` for
/// signed images (ADR-0013).
#[derive(Debug, Clone)]
pub struct CurlFetcher {
    program: PathBuf,
    timeout: Duration,
}

impl Default for CurlFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl CurlFetcher {
    /// `curl` from `PATH`.
    pub fn new() -> Self {
        Self::with_program("curl")
    }

    /// A specific `curl` executable.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: TIMEOUT,
        }
    }

    /// Replaces the timeout (default 600 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl AgentFetcher for CurlFetcher {
    fn fetch(&self, url: &str, size: u64, out: File) -> Result<(), DownloadError> {
        let failed = |e: io::Error| DownloadError::new(e.to_string());
        let written = out.try_clone().map_err(failed)?;
        // Empty environment plus the allowlist: no secret the CLI read from its own environment
        // reaches curl (INV-22). `-q` comes first, or curl reads the user's `.curlrc`.
        let mut child = child_env::command(&self.program)
            .args(["-q", "--silent", "--show-error", "--fail"])
            .args(["--proto", "=https", "--connect-timeout", "30"])
            // For a curl that outlives a killed microbox; the limit below is the one that counts
            // and comes first.
            .args(["--max-time", &(self.timeout.as_secs() + 1).to_string()])
            .args(["--url", url])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                DownloadError::new(format!(
                    "cannot run `{}` ({e}); curl is required to download an agent",
                    self.program.display()
                ))
            })?;
        let deadline = Instant::now() + self.timeout;
        let success = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status.success();
            }
            if written.metadata().map_err(failed)?.len() > size {
                kill(&mut child);
                return Err(DownloadError::new(format!(
                    "it is larger than the pinned {size} bytes"
                )));
            }
            if Instant::now() >= deadline {
                kill(&mut child);
                return Err(DownloadError::new(format!(
                    "curl did not finish within {} s",
                    self.timeout.as_secs_f32()
                )));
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
        Err(DownloadError::new(if reason.is_empty() {
            "curl failed without a reason".to_owned()
        } else {
            reason
        }))
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

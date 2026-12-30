//! The production [`AgentFetcher`]: runs `curl`.

use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;

use super::{AgentFetcher, DownloadError};
use crate::curl::Request;

/// How long one download may take: the same as for a toolchain bundle.
const TIMEOUT: Duration = Duration::from_secs(600);

/// Downloads with `curl` over HTTPS only and without following a redirect: the address is the
/// one of the recipe.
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
        let request = Request {
            program: &self.program,
            url,
            args: &[],
            size,
            timeout: self.timeout,
        };
        request.run(out).map_err(DownloadError::new)
    }
}

//! The production [`ImageVerifier`]: runs the `cosign` CLI, without a shell and with fixed
//! arguments, and fails closed on anything but a clear success.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{ImageRef, ImageVerifier, SignatureIdentity, VerifyError};
use crate::child_env;

/// How long one `cosign verify` may take (it talks to the registry and the transparency log).
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// At most this much of cosign's stdout (JSON) and stderr (reason) is read.
const MAX_STDOUT: u64 = 1024 * 1024;
const MAX_STDERR: u64 = 64 * 1024;
/// How much of cosign's stderr goes into an error message.
const REASON_CHARS: usize = 600;

/// Verifies signatures with `cosign verify --certificate-identity <identity>
/// --certificate-oidc-issuer <issuer> -- <name>@<digest>`.
///
/// The image passes only when cosign exits 0 within the timeout and every signature it reports
/// is for exactly the pinned digest and, where cosign names them, for the expected subject and
/// issuer. A missing `cosign`, a timeout or unreadable output is a failure.
#[derive(Debug, Clone)]
pub struct CosignVerifier {
    program: PathBuf,
    timeout: Duration,
}

impl Default for CosignVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CosignVerifier {
    /// `cosign` from `PATH`.
    pub fn new() -> Self {
        Self::with_program("cosign")
    }

    /// A specific `cosign` executable.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Replaces the timeout (default 120 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl ImageVerifier for CosignVerifier {
    fn verify(&self, image: &ImageRef, identity: &SignatureIdentity) -> Result<(), VerifyError> {
        let reference = image.to_string();
        // Empty environment plus the allowlist (PATH, HOME, TMPDIR, locale): no secret the CLI
        // read from its own environment reaches cosign (INV-22).
        let mut child = child_env::command(&self.program)
            .args([
                "verify",
                "--certificate-identity",
                identity.identity(),
                "--certificate-oidc-issuer",
                identity.issuer(),
                // `ImageRef` cannot start with `-`; the separator makes sure of it anyway.
                "--",
                &reference,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                VerifyError::new(format!(
                    "cannot run `{}` ({e}); cosign is required to verify images",
                    self.program.display()
                ))
            })?;
        let stdout = read_in_background(child.stdout.take(), MAX_STDOUT);
        let stderr = read_in_background(child.stderr.take(), MAX_STDERR);
        let success = wait(&mut child, self.timeout)?;
        let stdout = join(stdout);
        let stderr = join(stderr);
        if !success {
            return Err(VerifyError::new(format!(
                "cosign refused the signature: {}",
                reason(&stderr)
            )));
        }
        check_output(&stdout, image, identity)
    }
}

/// Waits for `child` until `timeout`; kills it then. Returns whether it exited successfully.
fn wait(child: &mut Child, timeout: Duration) -> Result<bool, VerifyError> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(VerifyError::new(format!(
                    "cosign did not finish within {} s",
                    timeout.as_secs_f32()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = child.kill();
                return Err(VerifyError::new(format!("cannot wait for cosign: {e}")));
            }
        }
    }
}

fn read_in_background<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: u64,
) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(limit).read_to_end(&mut bytes);
        }
        bytes
    })
}

fn join(handle: JoinHandle<Vec<u8>>) -> Vec<u8> {
    handle.join().unwrap_or_default()
}

/// The last line cosign wrote that starts with `Error:`, else its whole stderr, shortened.
fn reason(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|l| l.starts_with("Error:"))
        .map_or_else(|| text.trim().to_owned(), |l| l.trim().to_owned());
    let line: String = line
        .chars()
        .filter(|c| !c.is_control())
        .take(REASON_CHARS)
        .collect();
    if line.is_empty() {
        "no reason given".to_owned()
    } else {
        line
    }
}

/// Checks cosign's JSON report: at least one signature, each for exactly `image`'s digest and,
/// where named, for `identity`'s subject and issuer.
fn check_output(
    stdout: &[u8],
    image: &ImageRef,
    identity: &SignatureIdentity,
) -> Result<(), VerifyError> {
    let unreadable = |why: &str| {
        VerifyError::new(format!(
            "cosign reported success, but its output is not a signature report ({why})"
        ))
    };
    let report: Value = serde_json::from_slice(stdout).map_err(|e| unreadable(&e.to_string()))?;
    let signatures = report
        .as_array()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| unreadable("no signatures listed"))?;
    for signature in signatures {
        let digest = signature["critical"]["image"]["docker-manifest-digest"].as_str();
        if digest != Some(image.digest()) {
            return Err(VerifyError::new(format!(
                "cosign reported a signature for digest {}, not the pinned {}",
                digest.unwrap_or("(none)"),
                image.digest()
            )));
        }
        for (key, expected) in [
            ("Subject", identity.identity()),
            ("Issuer", identity.issuer()),
        ] {
            match &signature["optional"][key] {
                Value::Null => {}
                Value::String(found) if found == expected => {}
                found => {
                    return Err(VerifyError::new(format!(
                        "cosign reported a signature with {key} {found}, expected {expected}"
                    )));
                }
            }
        }
    }
    Ok(())
}

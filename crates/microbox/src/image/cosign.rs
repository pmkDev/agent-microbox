//! The production [`ImageVerifier`] and [`BundleFetcher`]: both run the `cosign` CLI, without a
//! shell and with fixed arguments, and fail closed on anything but a clear success.

use std::fs::{DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{ImageRef, ImageVerifier, SignatureIdentity, VerifyError};
use crate::child_env;
use crate::shared_lock::lock_within;
use crate::toolchain::BundleFetcher;

/// How long one `cosign verify` may take (it talks to the registry and the transparency log).
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// How long one `cosign save` may take: it downloads a whole toolchain bundle.
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a check waits for its turn. One takes seconds, so this is enough for several.
const TURN_WAIT: Duration = Duration::from_secs(30);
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
        let args = [
            "verify",
            "--certificate-identity",
            identity.identity(),
            "--certificate-oidc-issuer",
            identity.issuer(),
        ];
        // The lock only prevents collisions, so a check that cannot get it goes on without it: at
        // worst cosign fails, and the image is refused.
        let turn = turn();
        let stdout = cosign(&self.program, &args, &image.to_string(), None, self.timeout)?
            .map_err(|e| {
                let without_turn = turn.as_ref().err().map(|why| {
                    format!(
                        " (another check may have run at the same time, without the lock: {why})"
                    )
                });
                VerifyError::new(format!(
                    "cosign refused the signature: {e}{}",
                    without_turn.unwrap_or_default()
                ))
            })?;
        check_output(&stdout, image, identity)
    }
}

/// This check's turn at Sigstore's keys, until it is dropped. cosign keeps them in
/// `~/.sigstore`, writes there when they are missing or outdated, and fails when another cosign
/// writes at the same moment.
fn turn() -> io::Result<File> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // An empty or relative one would leave the lock wherever the run was started.
    let home = home
        .filter(|home| home.is_absolute())
        .ok_or_else(|| io::Error::other("HOME is no absolute path"))?;
    let dir = home.join(".sigstore");
    let lock = dir.join("microbox.lock");
    // Only for this user, as cosign creates it: it holds the keys that decide.
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .and_then(|()| lock_within(&lock, TURN_WAIT))
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", lock.display())))
}

/// Fetches toolchain bundles with `cosign save --dir <dir> -- <name>@<digest>`, which writes the
/// OCI image layout. cosign already is the CLI's way to the registry, so fetching adds no HTTP
/// client to the trusted computing base; the run checks the digests itself (ADR-0013).
#[derive(Debug, Clone)]
pub struct CosignFetcher {
    program: PathBuf,
}

impl Default for CosignFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl CosignFetcher {
    /// `cosign` from `PATH`.
    pub fn new() -> Self {
        Self::with_program("cosign")
    }

    /// A specific `cosign` executable.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }
}

impl BundleFetcher for CosignFetcher {
    fn fetch(&self, bundle: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        let dir = dir
            .to_str()
            .ok_or_else(|| VerifyError::new(format!("the path {} is not UTF-8", dir.display())))?;
        // cosign's own limit is 3 minutes; the host's below is the one that counts.
        let args = ["save", "--timeout", "10m", "--dir", dir];
        let bundle = bundle.to_string();
        cosign(&self.program, &args, &bundle, None, FETCH_TIMEOUT)?
            .map(|_| ())
            .map_err(|e| VerifyError::new(format!("cosign could not fetch it: {e}")))
    }
}

/// The keys the offline check trusts (ADR-0015): Sigstore's own `trusted_root.json`, as its TUF
/// repository signs it. Compiled in like the pinned digests, and raised with them.
const TRUSTED_ROOT: &str = include_str!("sigstore-trusted-root.json");

/// Verifies the signature of `image` as `cosign save` wrote both to `layout`, without network.
/// The same check of the same identity as [`CosignVerifier`]'s, but with the keys in
/// [`TRUSTED_ROOT`] instead of those Sigstore hands out today.
pub(super) fn verify_stored(
    program: &Path,
    layout: &Path,
    image: &ImageRef,
    identity: &SignatureIdentity,
) -> Result<(), VerifyError> {
    let layout = layout
        .to_str()
        .ok_or_else(|| VerifyError::new(format!("the path {} is not UTF-8", layout.display())))?;
    let args = [
        "verify",
        "--certificate-identity",
        identity.identity(),
        "--certificate-oidc-issuer",
        identity.issuer(),
        // Not a file that somebody else could change.
        "--trusted-root",
        "/dev/stdin",
        "--local-image",
    ];
    let stdout = cosign(program, &args, layout, Some(TRUSTED_ROOT), DEFAULT_TIMEOUT)?
        .map_err(|e| VerifyError::new(format!("cosign refused the signature: {e}")))?;
    // cosign checks the image that the layout names, and whoever wrote the store wrote that name:
    // only the digest in the report says which image the signature is for.
    check_output(&stdout, image, identity)
}

/// Verifies that `bundle` holds a signature of `identity` for the bytes of the file `blob`, without
/// network, with the keys in [`TRUSTED_ROOT`]. cosign has no report for a file: it says yes with its
/// exit code.
pub(crate) fn verify_blob(
    program: &Path,
    blob: &str,
    bundle: &str,
    identity: &str,
    issuer: &str,
) -> Result<(), VerifyError> {
    let args = [
        "verify-blob",
        "--trusted-root",
        "/dev/stdin",
        "--bundle",
        bundle,
        "--certificate-identity",
        identity,
        "--certificate-oidc-issuer",
        issuer,
    ];
    cosign(program, &args, blob, Some(TRUSTED_ROOT), DEFAULT_TIMEOUT)?
        .map(|_| ())
        .map_err(VerifyError::new)
}

/// Runs `<program> <args> -- <target>`, with `input` on its stdin. Outer error: cosign could not be
/// run to its end. Inner error: it failed, with its own reason. Otherwise its stdout.
fn cosign(
    program: &Path,
    args: &[&str],
    target: &str,
    input: Option<&'static str>,
    timeout: Duration,
) -> Result<Result<Vec<u8>, String>, VerifyError> {
    // Empty environment plus the allowlist (PATH, HOME, TMPDIR, locale): no secret the CLI
    // read from its own environment reaches cosign (INV-22).
    let mut child = child_env::command(program)
        .args(args)
        // Whatever it starts with, it is no option.
        .args(["--", target])
        .stdin(input.map_or_else(Stdio::null, |_| Stdio::piped()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            VerifyError::new(format!(
                "cannot run `{}` ({e}); cosign is required to verify signatures",
                program.display()
            ))
        })?;
    if let Some((mut pipe, input)) = child.stdin.take().zip(input) {
        // On a thread, so that a cosign that reads nothing still runs into the timeout. A cosign
        // that ended without reading it all says why itself.
        std::thread::spawn(move || {
            let _ = pipe.write_all(input.as_bytes());
        });
    }
    let stdout = read_in_background(child.stdout.take(), MAX_STDOUT);
    let stderr = read_in_background(child.stderr.take(), MAX_STDERR);
    let success = wait(&mut child, timeout)?;
    let stdout = join(stdout);
    let stderr = join(stderr);
    Ok(if success {
        Ok(stdout)
    } else {
        Err(reason(&stderr))
    })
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
        if digest == Some("") {
            // cosign up to 3.1.5, for a local copy.
            return Err(VerifyError::new(
                "cosign does not say which digest the signature is for; an image store needs \
                 cosign 3.1.6 or newer",
            ));
        }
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

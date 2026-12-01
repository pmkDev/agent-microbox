//! Spawning one hook: argv without a shell, event JSON on stdin, exit-code protocol, timeout.

use std::io::{self, Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// At most this much of a hook's stderr is kept as its reason.
const MAX_REASON_BYTES: usize = 1024;

/// How often a running hook is polled for exit.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Environment variables a hook inherits. Everything else is cleared, so nothing the CLI holds in
/// its environment (such as a secret read by the `env` provider) reaches a hook.
const INHERITED_ENV: [&str; 2] = ["PATH", "HOME"];

/// What a hook's exit means under the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Exit 0.
    Continue,
    /// Exit 2: the hook refuses, with the reason on stderr.
    Block,
    /// Any other exit, death by signal, or the hook could not be spawned or waited for.
    Failed,
    /// The hook ran longer than the timeout and was killed.
    Timeout,
}

impl Verdict {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Verdict::Continue => "continue",
            Verdict::Block => "block",
            Verdict::Failed => "failed",
            Verdict::Timeout => "timeout",
        }
    }
}

/// The result of one hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HookResult {
    pub(crate) verdict: Verdict,
    /// The process exit code, if the hook exited normally.
    pub(crate) exit_code: Option<i32>,
    /// Why the hook did not continue: its stderr for a block, a description otherwise.
    pub(crate) reason: Option<String>,
    pub(crate) duration: Duration,
}

/// Runs `command` (program first, never through a shell) with `input` on stdin and waits at most
/// `timeout` for it to exit. Never panics and never blocks longer than `timeout` plus a short
/// grace period to collect stderr.
pub(crate) fn invoke(command: &[String], input: &[u8], timeout: Duration) -> HookResult {
    let started = Instant::now();
    let result = |verdict, exit_code, reason| HookResult {
        verdict,
        exit_code,
        reason,
        duration: started.elapsed(),
    };
    let Some((program, args)) = command.split_first() else {
        return result(Verdict::Failed, None, Some("empty hook command".to_owned()));
    };

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env_clear();
    for key in INHERITED_ENV {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return result(Verdict::Failed, None, Some(format!("cannot spawn: {e}"))),
    };

    // Writing and reading happen on their own threads, so a hook that ignores stdin or floods
    // stderr cannot stall the CLI past the timeout.
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        thread::spawn(move || {
            // A hook may exit without reading its input; that is not an error of the CLI.
            let _ = stdin.write_all(&input);
        });
    }
    let (stderr_tx, stderr_rx) = mpsc::channel();
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || {
            let _ = stderr_tx.send(read_capped(stderr));
        });
    }

    let deadline = started + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let reason = format!("no exit within {} ms; killed", timeout.as_millis());
                return result(Verdict::Timeout, None, Some(reason));
            }
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return result(Verdict::Failed, None, Some(format!("cannot wait: {e}")));
            }
        }
    };

    // The stderr pipe closes when the hook exits, unless it left a child process holding it.
    let grace = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    let stderr = stderr_rx.recv_timeout(grace).unwrap_or_default();
    let (verdict, reason) = interpret(status, stderr.trim());
    result(verdict, status.code(), reason)
}

fn interpret(status: ExitStatus, stderr: &str) -> (Verdict, Option<String>) {
    let with_stderr = |what: String| {
        if stderr.is_empty() {
            what
        } else {
            format!("{what}: {stderr}")
        }
    };
    match status.code() {
        Some(0) => (Verdict::Continue, None),
        Some(2) if stderr.is_empty() => (Verdict::Block, Some("no reason given".to_owned())),
        Some(2) => (Verdict::Block, Some(stderr.to_owned())),
        Some(code) => (
            Verdict::Failed,
            Some(with_stderr(format!("exited with code {code}"))),
        ),
        None => (
            Verdict::Failed,
            Some(with_stderr("killed by a signal".to_owned())),
        ),
    }
}

/// Reads all of `reader`, keeping the first [`MAX_REASON_BYTES`] as (lossy) UTF-8.
fn read_capped(mut reader: impl Read) -> String {
    let mut kept = Vec::new();
    let _ = (&mut reader)
        .take(MAX_REASON_BYTES as u64)
        .read_to_end(&mut kept);
    let _ = io::copy(&mut reader, &mut io::sink());
    String::from_utf8_lossy(&kept).into_owned()
}

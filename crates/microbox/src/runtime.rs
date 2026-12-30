//! The `SandboxRuntime` interface: the only way the CLI talks to the microVM layer.
//!
//! Shaped by our model (ADR-0002), not by the runtime's API. No runtime types cross it; the
//! microsandbox adapter (`crates/microbox-microsandbox`) is the only implementation that knows
//! the SDK. L1 tests drive [`crate::run`] with a scripted fake implementation.

use std::fmt;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent::AgentRecipe;
use crate::image::BootImage;
use crate::limits::Limits;
use crate::patch::UntrustedPatch;
use crate::policy::EffectivePolicy;
use crate::secrets::{SecretBinding, guest_env};
use crate::toolchain::Toolchain;

/// Everything the runtime needs to start one box.
///
/// There is deliberately no field for host mounts: the workspace is copied in (ADR-0009, INV-30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxSpec {
    /// The image to boot: a pinned, signature-verified digest, or a `--dev-image` (INV-02).
    pub image: BootImage,
    /// Egress and related rules the runtime enforces for this box.
    pub policy: EffectivePolicy,
    /// Loaded secrets with their placeholders. The runtime puts [`BoxSpec::guest_env`] into the
    /// guest and substitutes each value only in the bound headers of requests to the bound hosts
    /// (INV-20). `Debug` never shows a value.
    pub secrets: Vec<SecretBinding>,
    /// Resource limits of the box. The host enforces wall-clock and idle limits itself too.
    pub limits: Limits,
}

impl BoxSpec {
    /// The secret-related environment of the guest: each secret's name with its placeholder,
    /// never a value (INV-20).
    pub fn guest_env(&self) -> Vec<(String, String)> {
        guest_env(&self.secrets)
    }
}

/// A placeholder sent to a destination its secret is not bound to, blocked by the runtime.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SecretViolation {
    /// The secret whose placeholder was sent (its name, never a value).
    pub secret: String,
    /// The host (or IP, when no name is known) the request went to.
    pub destination: String,
    /// The runtime's own timestamp of the violation, verbatim.
    pub observed_at: String,
}

/// Opaque handle of a started box, issued by the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BoxId(String);

impl BoxId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The command the agent runs inside the box for this task: a program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand(Vec<String>);

impl AgentCommand {
    /// `command` for the box's `/bin/sh -c`.
    pub fn new(command: impl Into<String>) -> Self {
        Self::program(["/bin/sh", "-c"], command)
    }

    /// The program and arguments in `start`, then `last` as one more argument. No shell reads any
    /// of them.
    pub(crate) fn program(
        start: impl IntoIterator<Item = &'static str>,
        last: impl Into<String>,
    ) -> Self {
        let mut argv: Vec<String> = start.into_iter().map(str::to_owned).collect();
        argv.push(last.into());
        Self(argv)
    }

    /// The program, then its arguments. Never empty.
    pub fn argv(&self) -> &[String] {
        &self.0
    }
}

/// What an archive copied into the box holds; it decides where the archive goes and who owns the
/// result. Copy-in is the only way host files reach a box (INV-30).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyIn<'a> {
    /// The workspace, a tar archive of regular files, directories and symlinks: unpacked into
    /// the guest's workspace directory, for the agent to change (ADR-0009).
    Workspace,
    /// A verified toolchain bundle, a gzip tar archive: unpacked into a directory of its own,
    /// owned by root and not writable by the agent, whose `bin` is on the agent's `PATH`
    /// (INV-04, ADR-0013).
    Toolchain(&'a Toolchain),
    /// The checked archive of an agent bundle, a gzip tar archive: unpacked into a directory of
    /// its own, with the recipe's settings, all of it owned by root and not writable by the
    /// agent; the program is on the agent's `PATH` (INV-06, ADR-0017).
    Agent(&'a AgentRecipe),
    /// Prepared packages, a tar archive of regular files and directories: unpacked into a
    /// directory outside the workspace, owned by the agent (INV-05).
    Packages,
}

/// Result of running the agent command inside the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: i32,
}

/// Where the runtime reports that the agent is alive (output, network traffic). The host
/// destroys the box when nothing is reported for longer than the idle limit.
#[derive(Debug, Clone)]
pub struct Activity(Arc<Mutex<Instant>>);

impl Activity {
    /// A new monitor; the agent counts as active now.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    /// Records that the agent did something just now.
    pub fn touch(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// When the agent last did something.
    pub fn last(&self) -> Instant {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for Activity {
    fn default() -> Self {
        Self::new()
    }
}

/// A failure reported by the runtime. Carries a message only, never runtime types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError(String);

impl RuntimeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RuntimeError {}

/// The microVM layer underneath, as the run sees it.
///
/// Synchronous on purpose: one run drives one box step by step. An async runtime SDK is wrapped
/// inside its adapter. `Sync` because the host watches limits while `login_state`, `copy_in`
/// and `exec` run on another thread, and destroys the box from there.
pub trait SandboxRuntime: Sync {
    /// Version of the runtime installed on the host, compared against the pinned one (INV-03).
    fn version(&self) -> Result<String, RuntimeError>;

    /// Why no box can start on this host, if there is a reason besides KVM and the version. Part
    /// of preflight, so before anything is downloaded. By default there is none.
    fn check_host(&self) -> Result<(), RuntimeError> {
        Ok(())
    }

    /// Boots a box for `spec`. The run's setup limit counts from this call; it is not
    /// interrupted, but a box returned after the limit ran out is destroyed at once. An
    /// implementation may try more than once within that limit. After an error nothing of a box
    /// may remain: the run has no id to destroy it by.
    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError>;

    /// Copies `archive` into the box, onto the VM disk, as `what` says. This is the only way host
    /// files reach a box; there is no host mount (INV-30). Fails when `archive` cannot be read to
    /// its end. Runs under the setup limit: must return once the box is destroyed from another
    /// thread.
    fn copy_in(
        &self,
        id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn Read,
    ) -> Result<(), RuntimeError>;

    /// Runs the agent command inside the box and waits for it to finish. Reports every sign of
    /// life it observes to `activity` (the microsandbox adapter: agent stdout and stderr only).
    /// Must return once the box is destroyed.
    fn exec(
        &self,
        id: &BoxId,
        command: &AgentCommand,
        activity: &Activity,
    ) -> Result<ExecResult, RuntimeError>;

    /// Collects the patch: `git diff --binary` of the guest workspace against the base commit,
    /// produced inside the box (INV-31). The bytes are untrusted. Implementations read at most
    /// `limit_bytes + 1` bytes, so an oversize patch is detectable without unbounded memory.
    /// Called only after the agent exited 0, never after a limit was hit.
    fn collect_patch(&self, id: &BoxId, limit_bytes: u64) -> Result<UntrustedPatch, RuntimeError>;

    /// The lines of the box's host-side runtime log so far, verbatim (ADR-0003). The run turns
    /// the denials in it into events; the guest has no way to write to it. Called after the
    /// agent ran, or when a limit was hit while `exec` still runs, and before the box is
    /// destroyed.
    fn runtime_log(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError>;

    /// Placeholders the runtime blocked because they were sent to a host or header their secret
    /// is not bound to (secret violations, ADR-0003), so far. Read on the host, never from the
    /// guest. Called right after [`SandboxRuntime::runtime_log`]. The default reports none: a
    /// runtime that cannot observe them must say so in its contract test.
    fn secret_violations(&self, id: &BoxId) -> Result<Vec<SecretViolation>, RuntimeError> {
        let _ = id;
        Ok(Vec::new())
    }

    /// Paths of agent login state (INV-24, [`crate::login_state`]) in the box's image, found
    /// as root right after start: before anything is copied in and before the agent runs.
    /// The run refuses to go on when there is any. Paths are absolute guest paths. Runs under the
    /// setup limit: must return once the box is destroyed from another thread.
    fn login_state(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError>;

    /// Boxes this runtime still holds host-side state for (and with it possibly a secret value)
    /// although no live process owns them any more: what a killed CLI left behind, also before
    /// it could record its box in the state directory. Boxes of live runs, in this process or
    /// another, are never listed. The run destroys each before it starts its own box (INV-23,
    /// INV-42). An error fails the run closed.
    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError>;

    /// The directory with everything this runtime keeps of the box on the host, whether the box
    /// exists or not. Two runtimes on one host that share a state directory but not their boxes
    /// give different ones, and every process with the same runtime gives the same one: a run
    /// records it, and only a runtime that agrees with the record destroys the box (INV-41).
    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError>;

    /// Destroys the box and its host-side state. Called on every exit path after a start, also
    /// while `exec` is still running (limit, `stop --all`) and for leftovers of earlier runs.
    /// Idempotent: destroying a box that no longer exists succeeds.
    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError>;
}

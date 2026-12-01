//! The `SandboxRuntime` interface: the only way the CLI talks to the microVM layer.
//!
//! Shaped by our model (ADR-0002), not by the runtime's API. No runtime types cross it; the
//! microsandbox adapter (ticket 11) is the only implementation that knows the SDK. L1 tests drive
//! [`crate::run`] with a scripted fake implementation.

use std::fmt;

use crate::policy::EffectivePolicy;
use crate::secrets::{SecretBinding, guest_env};

/// Everything the runtime needs to start one box.
///
/// There is deliberately no field for host mounts: the workspace is copied in (ADR-0009, INV-30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxSpec {
    /// Egress and related rules the runtime enforces for this box.
    pub policy: EffectivePolicy,
    /// Loaded secrets with their placeholders. The runtime puts [`BoxSpec::guest_env`] into the
    /// guest and substitutes each value only in the bound headers of requests to the bound hosts
    /// (INV-20). `Debug` never shows a value.
    pub secrets: Vec<SecretBinding>,
}

impl BoxSpec {
    /// The secret-related environment of the guest: each secret's name with its placeholder,
    /// never a value (INV-20).
    pub fn guest_env(&self) -> Vec<(String, String)> {
        guest_env(&self.secrets)
    }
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

/// The command the agent runs inside the box for this task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand(String);

impl AgentCommand {
    pub fn new(command: impl Into<String>) -> Self {
        Self(command.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Result of running the agent command inside the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: i32,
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
/// inside its adapter.
pub trait SandboxRuntime {
    /// Version of the runtime installed on the host, compared against the pinned one (INV-03).
    fn version(&self) -> Result<String, RuntimeError>;

    /// Boots a box for `spec`.
    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError>;

    /// Runs the agent command inside the box and waits for it to finish.
    fn exec(&self, id: &BoxId, command: &AgentCommand) -> Result<ExecResult, RuntimeError>;

    /// The lines of the box's host-side runtime log so far, verbatim (ADR-0003). The run turns
    /// the denials in it into events; the guest has no way to write to it. Called after the
    /// agent ran and before the box is destroyed.
    fn runtime_log(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError>;

    /// Destroys the box and its host-side state. Called on every exit path after a start.
    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError>;
}

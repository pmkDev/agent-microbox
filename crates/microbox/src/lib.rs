//! Library behind the `microbox` CLI: runs a coding agent inside a box (microVM).
//!
//! The box is the only security boundary (ADR-0001). The main seam is [`run`]: it takes a
//! [`RunRequest`] and a [`SandboxRuntime`] and returns a [`RunOutcome`]. The binary is a thin
//! shell over it.

mod events;
mod outcome;
mod policy;
mod preflight;
mod run;
mod runtime;
mod secrets;
mod time;

pub use events::{
    Denial, DenialGroup, DenialKind, EVENT_SCHEMA_VERSION, EgressAllowed, EgressEvent,
    EventsReport, EventsReportError, RunId, RuntimeLogParser,
};
pub use outcome::{ExitCode, RunOutcome, RunStatus};
pub use policy::{
    AllowEntry, BaseCommit, DEFAULT_PROFILE, EffectivePolicy, Hostname, PROJECT_POLICY_FILE,
    PolicyError, PolicyRequest, Profile, ProjectPolicy, SecretEntry, SecretSource, profile_names,
};
pub use preflight::{KvmProbe, PINNED_RUNTIME_VERSION, PreflightError};
pub use run::{RunRequest, run};
pub use runtime::{AgentCommand, BoxId, BoxSpec, ExecResult, RuntimeError, SandboxRuntime};
pub use secrets::{
    HostEnv, Keepassxc, KeepassxcUnlock, Redactor, SecretBinding, SecretError, SecretProviders,
    SecretValue, guest_env,
};

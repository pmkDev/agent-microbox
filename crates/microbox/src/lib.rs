//! Library behind the `microbox` CLI: runs a coding agent inside a box (microVM).
//!
//! The box is the only security boundary (ADR-0001). The main seam is [`run`]: it takes a
//! [`RunRequest`] and a [`SandboxRuntime`] and returns a [`RunOutcome`]. The binary is a thin
//! shell over it.

mod events;
mod outcome;
mod patch;
mod policy;
mod preflight;
mod run;
mod runtime;
mod time;
mod workspace;

pub use events::{EVENT_SCHEMA_VERSION, RunId};
pub use outcome::{ExitCode, RunOutcome, RunStatus};
pub use patch::{
    DEFAULT_PATCH_LIMIT_BYTES, PatchRejection, RejectReason, UntrustedPatch, ValidatedPatch,
    Violation, validate_patch,
};
pub use policy::{EffectivePolicy, Profile, UnknownProfile};
pub use preflight::{KvmProbe, PINNED_RUNTIME_VERSION, PreflightError};
pub use run::{RunRequest, WorkspaceRequest, run};
pub use runtime::{AgentCommand, BoxId, BoxSpec, ExecResult, RuntimeError, SandboxRuntime};
pub use workspace::{
    BaseCommit, Workspace, WorkspaceArchive, WorkspaceError, apply_in_clean_checkout,
};

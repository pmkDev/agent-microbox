//! Library behind the `microbox` CLI: runs a coding agent inside a box (microVM).
//!
//! The box is the only security boundary (ADR-0001). The main seam is [`run`]: it takes a
//! [`RunRequest`] and a [`SandboxRuntime`] and returns a [`RunOutcome`]. The binary is a thin
//! shell over it.

mod agent;
mod branch;
mod child_env;
mod claude;
mod clean_checkout;
mod curl;
mod demo;
mod events;
mod hooks;
mod image;
mod lifecycle;
mod limits;
mod login_state;
mod outcome;
mod owner_lock;
mod packages;
mod patch;
mod policy;
mod preflight;
mod private_copies;
mod quoted;
mod run;
mod runtime;
mod screen;
mod secrets;
mod setup;
mod shared_lock;
mod tar;
mod time;
mod toolchain;
mod update;
mod workspace;

pub use agent::{
    AgentBundle, AgentBundleRejection, AgentFetcher, AgentRecipe, CLAUDE_CODE, CurlFetcher,
    DownloadError, RecipeFields, RootFile,
};
pub use branch::{BranchError, BranchRequest, RunBranch, create_branch};
pub use claude::{ClaudeError, ClaudeKey, ClaudeReport, ClaudeRequest, DEFAULT_EVENTS_DIR, claude};
pub use demo::{Attempt, AttemptKind, AttemptResult, DemoReport, DemoRequest, demo};
pub use events::{
    Denial, DenialGroup, DenialKind, EVENT_SCHEMA_VERSION, EgressAllowed, EgressEvent,
    EventsReport, EventsReportError, RunId, RuntimeLogParser,
};
pub use hooks::{DEFAULT_HOOK_TIMEOUT, HookCommand, HookKind};
pub use image::{
    ArchiveError, BootImage, CosignFetcher, CosignVerifier, FetchReport, Fetched, ImageArchive,
    ImageChoice, ImageRef, ImageRefError, ImageRejection, ImageRequest, ImageStore, ImageVerifier,
    PinnedImages, PinnedImagesError, SIGNATURE_IDENTITY, SignatureIdentity, StoreError,
    VerifyError,
};
pub use lifecycle::{LifecycleError, StopReport, cleanup_leftovers, running_boxes, stop_all};
pub use limits::{LimitKind, Limits};
pub use login_state::{
    ACCOUNT_CONFIGS, LOGIN_STATE_DIRS, LOGIN_STATE_FILES, LoginStateLocation, is_login_state_path,
};
pub use outcome::{ExitCode, RunOutcome, RunStatus};
pub use owner_lock::OwnerLock;
pub use packages::PackagesRejection;
pub use patch::{
    DEFAULT_PATCH_LIMIT_BYTES, PatchRejection, RejectReason, UntrustedPatch, ValidatedPatch,
    Violation, validate_patch,
};
pub use policy::{
    AllowEntry, ApprovalError, ApprovedPolicy, BaseCommit, DEFAULT_PROFILE, EffectivePolicy,
    HOST_SERVICE_NAME, HostService, Hostname, PROJECT_POLICY_FILE, PolicyError, PolicyRequest,
    PolicyReview, Profile, ProjectPolicy, SecretEntry, SecretName, SecretSource, ToolchainEntry,
    UpstreamCa, profile_names,
};
pub use preflight::{KvmProbe, PINNED_RUNTIME_VERSION, PreflightError};
pub use private_copies::{PrivateCopies, PrivateCopiesError};
pub use run::{RunRequest, WorkspaceRequest, run};
pub use runtime::{
    Activity, AgentCommand, BoxId, BoxSpec, CopyIn, ExecResult, RuntimeError, SandboxRuntime,
    SecretViolation,
};
pub use screen::{Screen, for_stdout};
pub use secrets::{
    HostEnv, Keepassxc, KeepassxcUnlock, Keyring, Redactor, SecretBinding, SecretError,
    SecretProviders, SecretValue, Terminal, TerminalError, guest_env,
};
pub use setup::{
    Finding, FindingKind, FindingState, Machine, SetupReport, SetupRequest, Step, ThisMachine,
    check_machine, setup,
};
pub use toolchain::{
    BundleFetcher, PinnedToolchains, PinnedToolchainsError, Toolchain, ToolchainRejection,
    ToolchainSupply,
};
pub use update::{Installation, NotUpdatable, ReleaseVersion, UpdateError, Updater};
pub use workspace::{
    CommitId, Workspace, WorkspaceArchive, WorkspaceError, apply_in_clean_checkout,
    default_worktrees_dir,
};

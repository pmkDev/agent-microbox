//! What a run returns, and the stable exit codes derived from it.

use std::path::PathBuf;

use serde::Serialize;

use crate::agent::AgentBundleRejection;
use crate::events::{EVENT_SCHEMA_VERSION, RunId};
use crate::hooks::HookCommand;
use crate::image::ImageRejection;
use crate::limits::LimitKind;
use crate::login_state::LoginStateLocation;
use crate::packages::PackagesRejection;
use crate::patch::PatchRejection;
use crate::policy::PolicyError;
use crate::preflight::PreflightError;
use crate::screen::visible;
use crate::secrets::Redactor;
use crate::toolchain::ToolchainRejection;

/// The process exit codes of `microbox`. Part of the public interface: stable and documented in
/// `docs/configuration.md`. Never renumber; only add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    /// The run finished and the agent exited 0.
    Success,
    /// A bug or an unexpected runtime failure. Nothing about the result can be trusted.
    InternalError,
    /// The command line could not be parsed.
    Usage,
    /// The host is not fit to run a box (no KVM, wrong runtime version). No box was started.
    PreflightFailed,
    /// The policy was rejected at load time. No box was started.
    PolicyRejected,
    /// A wall-clock or idle limit was hit; the box was destroyed and there is no patch.
    LimitReached,
    /// The patch from the box broke a patch rule (INV-32). Nothing of it is kept.
    PatchRejected,
    /// The agent inside the box exited non-zero.
    AgentFailed,
    /// A `pre-start` hook blocked the start, failed or timed out. No box was started.
    HookBlocked,
    /// The image is not pinned, its signature identity is not the release workflow on `main`,
    /// or `--dev-image` was given in CI (INV-02). No box was started.
    ImageRejected,
    /// Agent login state was found in the workspace copy or the packages folder (no box was
    /// started) or in the image (the box was destroyed before the workspace went in or the agent
    /// ran) (INV-24).
    LoginStateFound,
    /// A toolchain is not pinned in this build, or its bundle's signature identity or digest is
    /// not the pinned one (INV-04). No box was started.
    ToolchainRejected,
    /// The packages folder cannot be used, holds a link or a special file, or is larger than the
    /// limit (INV-05). No box was started.
    PackagesRejected,
    /// The archive of an agent bundle cannot be downloaded, or is not the one with the pinned
    /// checksum (no box was started), or the run's copy of it was changed after the check (the
    /// box was destroyed before the agent ran) (INV-06).
    AgentBundleRejected,
    /// `microbox branch` made no branch, for a reason it names: the run has no patch, the patch
    /// belongs to another repository, the branch exists, and so on. The repository is as it was.
    BranchRefused,
    /// `microbox demo` ran, and its box did not show that it stopped every attempt of the demo's
    /// script: one got through, or left no record.
    DemoFailed,
}

impl ExitCode {
    /// Every exit code, in numeric order.
    pub const ALL: [ExitCode; 16] = [
        ExitCode::Success,
        ExitCode::InternalError,
        ExitCode::Usage,
        ExitCode::PreflightFailed,
        ExitCode::PolicyRejected,
        ExitCode::LimitReached,
        ExitCode::PatchRejected,
        ExitCode::AgentFailed,
        ExitCode::HookBlocked,
        ExitCode::ImageRejected,
        ExitCode::LoginStateFound,
        ExitCode::ToolchainRejected,
        ExitCode::PackagesRejected,
        ExitCode::AgentBundleRejected,
        ExitCode::BranchRefused,
        ExitCode::DemoFailed,
    ];

    /// Stable machine-readable name, as documented.
    pub fn name(self) -> &'static str {
        match self {
            ExitCode::Success => "success",
            ExitCode::InternalError => "internal_error",
            ExitCode::Usage => "usage",
            ExitCode::PreflightFailed => "preflight_failed",
            ExitCode::PolicyRejected => "policy_rejected",
            ExitCode::LimitReached => "limit_reached",
            ExitCode::PatchRejected => "patch_rejected",
            ExitCode::AgentFailed => "agent_failed",
            ExitCode::HookBlocked => "hook_blocked",
            ExitCode::ImageRejected => "image_rejected",
            ExitCode::LoginStateFound => "login_state_found",
            ExitCode::ToolchainRejected => "toolchain_rejected",
            ExitCode::PackagesRejected => "packages_rejected",
            ExitCode::AgentBundleRejected => "agent_bundle_rejected",
            ExitCode::BranchRefused => "branch_refused",
            ExitCode::DemoFailed => "demo_failed",
        }
    }

    /// The numeric process exit code.
    pub fn code(self) -> u8 {
        match self {
            ExitCode::Success => 0,
            ExitCode::InternalError => 1,
            ExitCode::Usage => 2,
            ExitCode::PreflightFailed => 3,
            ExitCode::PolicyRejected => 4,
            ExitCode::LimitReached => 5,
            ExitCode::PatchRejected => 6,
            ExitCode::AgentFailed => 7,
            ExitCode::HookBlocked => 8,
            ExitCode::ImageRejected => 9,
            ExitCode::LoginStateFound => 10,
            ExitCode::ToolchainRejected => 11,
            ExitCode::PackagesRejected => 12,
            ExitCode::AgentBundleRejected => 13,
            ExitCode::BranchRefused => 14,
            ExitCode::DemoFailed => 15,
        }
    }

    /// The one-line JSON error object a command prints with `--json` when it fails before it
    /// has a result of its own (no run, stop report or events report):
    /// `{"schema_version":1,"status":"<name>","exit_code":<code>,"error":"..."}`. `error` must
    /// not hold a secret value: callers pass messages from before any value is loaded, or
    /// redacted ones.
    pub fn error_json(self, error: &str) -> String {
        serde_json::json!({
            "schema_version": EVENT_SCHEMA_VERSION,
            "status": self.name(),
            "exit_code": self.code(),
            "error": error,
        })
        .to_string()
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStatus {
    /// The agent ran to completion and exited 0.
    Succeeded,
    /// The policy was rejected at load time; no box was started.
    PolicyRejected(PolicyError),
    /// The host failed preflight; no box was started.
    PreflightFailed(PreflightError),
    /// The agent exited with a non-zero code.
    AgentFailed { exit_code: i32 },
    /// A `pre-start` hook blocked the start, or failed or timed out (fail closed, INV-13). No box
    /// was started.
    HookBlocked {
        /// The hook as configured: argv list and origin.
        hook: HookCommand,
        /// The hook's reason (its stderr) or why it failed.
        reason: String,
    },
    /// A wall-clock or idle limit was hit. The box was destroyed; the run yields no patch.
    LimitReached(LimitKind),
    /// The patch from the box was rejected by validation.
    PatchRejected(PatchRejection),
    /// The image was refused (INV-02); no box was started.
    ImageRejected(ImageRejection),
    /// A toolchain was refused (INV-04); no box was started.
    ToolchainRejected(ToolchainRejection),
    /// The packages folder was refused (INV-05); no box was started.
    PackagesRejected(PackagesRejection),
    /// The agent bundle was refused (INV-06); the agent did not run.
    AgentBundleRejected(AgentBundleRejection),
    /// Agent login state was found where it must never be (INV-24); the agent did not run.
    LoginStateFound {
        location: LoginStateLocation,
        /// The paths found (relative to the workspace or the packages folder, absolute in the
        /// image), at most 20.
        paths: Vec<String>,
        /// The directory of login state (such as `.anthropic`) the repository or the packages
        /// folder is or lies below: the reason why each of its files counts.
        below: Option<&'static str>,
    },
    /// The runtime or the CLI failed unexpectedly.
    InternalError(String),
}

impl RunStatus {
    /// Short machine-readable name, used in events and the `--json` summary.
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::Succeeded => "succeeded",
            RunStatus::PolicyRejected(_) => "policy_rejected",
            RunStatus::PreflightFailed(_) => "preflight_failed",
            RunStatus::AgentFailed { .. } => "agent_failed",
            RunStatus::HookBlocked { .. } => "hook_blocked",
            RunStatus::LimitReached(_) => "limit_reached",
            RunStatus::PatchRejected(_) => "patch_rejected",
            RunStatus::ImageRejected(_) => "image_rejected",
            RunStatus::ToolchainRejected(_) => "toolchain_rejected",
            RunStatus::PackagesRejected(_) => "packages_rejected",
            RunStatus::AgentBundleRejected(_) => "agent_bundle_rejected",
            RunStatus::LoginStateFound { .. } => "login_state_found",
            RunStatus::InternalError(_) => "internal_error",
        }
    }

    /// The process exit code this status maps to.
    pub fn exit_code(&self) -> ExitCode {
        match self {
            RunStatus::Succeeded => ExitCode::Success,
            RunStatus::PolicyRejected(_) => ExitCode::PolicyRejected,
            RunStatus::PreflightFailed(_) => ExitCode::PreflightFailed,
            RunStatus::AgentFailed { .. } => ExitCode::AgentFailed,
            RunStatus::HookBlocked { .. } => ExitCode::HookBlocked,
            RunStatus::LimitReached(_) => ExitCode::LimitReached,
            RunStatus::PatchRejected(_) => ExitCode::PatchRejected,
            RunStatus::ImageRejected(_) => ExitCode::ImageRejected,
            RunStatus::ToolchainRejected(_) => ExitCode::ToolchainRejected,
            RunStatus::PackagesRejected(_) => ExitCode::PackagesRejected,
            RunStatus::AgentBundleRejected(_) => ExitCode::AgentBundleRejected,
            RunStatus::LoginStateFound { .. } => ExitCode::LoginStateFound,
            RunStatus::InternalError(_) => ExitCode::InternalError,
        }
    }

    /// The status with every known secret value removed from its message (INV-22). Only
    /// internal errors and hook results can carry one: policy and preflight failures happen
    /// before any value is loaded, secret load errors never include a value, and the guest never
    /// sees a value it could put into a patch path. A packages rejection is redacted when it is
    /// recorded.
    pub(crate) fn redacted(self, redactor: &Redactor) -> Self {
        match self {
            RunStatus::InternalError(e) => RunStatus::InternalError(redactor.redact(&e)),
            RunStatus::LoginStateFound {
                location,
                paths,
                below,
            } => RunStatus::LoginStateFound {
                location,
                paths: paths.iter().map(|p| redactor.redact(p)).collect(),
                below,
            },
            RunStatus::ImageRejected(r) => RunStatus::ImageRejected(r.redacted(redactor)),
            RunStatus::ToolchainRejected(r) => RunStatus::ToolchainRejected(r.redacted(redactor)),
            RunStatus::AgentBundleRejected(r) => {
                RunStatus::AgentBundleRejected(r.redacted(redactor))
            }
            RunStatus::HookBlocked { hook, reason } => RunStatus::HookBlocked {
                hook: hook.redacted(redactor),
                reason: redactor.redact(&reason),
            },
            other => other,
        }
    }

    /// Human-readable reason for a non-successful status.
    pub fn error(&self) -> Option<String> {
        match self {
            RunStatus::Succeeded => None,
            RunStatus::PolicyRejected(e) => Some(e.to_string()),
            RunStatus::PreflightFailed(e) => Some(e.to_string()),
            RunStatus::AgentFailed { exit_code } => {
                Some(format!("agent exited with code {exit_code}"))
            }
            RunStatus::HookBlocked { hook, reason } => Some(format!(
                "pre-start hook `{}` blocked the start: {reason}",
                hook.command().join(" ")
            )),
            RunStatus::LimitReached(kind) => {
                Some(format!("{kind} limit reached; the box was destroyed"))
            }
            RunStatus::PatchRejected(r) => Some(r.to_string()),
            RunStatus::ImageRejected(r) => Some(r.to_string()),
            RunStatus::ToolchainRejected(r) => Some(r.to_string()),
            RunStatus::PackagesRejected(r) => Some(r.to_string()),
            RunStatus::AgentBundleRejected(r) => Some(r.to_string()),
            RunStatus::LoginStateFound {
                location,
                paths,
                below,
            } => Some(format!(
                "agent login state in the {} (INV-24): {}{}",
                location.as_str(),
                paths
                    .iter()
                    .map(|path| visible(path))
                    .collect::<Vec<_>>()
                    .join(", "),
                below
                    .map(|dir| format!("; the path of the repository or folder leads through `{dir}`, where every file counts"))
                    .unwrap_or_default()
            )),
            RunStatus::InternalError(e) => Some(e.clone()),
        }
    }
}

/// The result of [`crate::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub run_id: RunId,
    pub status: RunStatus,
    /// The JSONL event file of this run, if it could be written.
    pub events_file: Option<PathBuf>,
    /// The validated patch, `<events_dir>/<run_id>.patch`. `None` for an empty diff and for
    /// every run that did not succeed.
    pub patch_file: Option<PathBuf>,
    /// What a person should know although it does not change the status, such as a git filter
    /// that was not run. Texts may name files of the repository: show them through a
    /// [`Screen`](crate::Screen).
    pub warnings: Vec<String>,
}

impl RunOutcome {
    pub fn exit_code(&self) -> ExitCode {
        self.status.exit_code()
    }

    /// One-line JSON summary for machine callers (`microbox run --json`). Shares the event
    /// schema version.
    pub fn summary_json(&self) -> String {
        #[derive(Serialize)]
        struct Summary<'a> {
            schema_version: u32,
            run_id: &'a str,
            status: &'static str,
            exit_code: u8,
            events_file: Option<String>,
            patch_file: Option<String>,
            error: Option<String>,
        }
        let summary = Summary {
            schema_version: EVENT_SCHEMA_VERSION,
            run_id: self.run_id.as_str(),
            status: self.status.as_str(),
            exit_code: self.exit_code().code(),
            events_file: self
                .events_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            patch_file: self
                .patch_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            error: self.status.error(),
        };
        // Serializing plain strings and integers into a String cannot fail; the fallback keeps
        // the output machine-readable should that ever change.
        serde_json::to_string(&summary).unwrap_or_else(|e| {
            ExitCode::InternalError.error_json(&format!("cannot serialize summary: {e}"))
        })
    }
}

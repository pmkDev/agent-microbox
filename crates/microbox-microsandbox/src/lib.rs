//! The microsandbox runtime adapter: implements [`microbox::SandboxRuntime`] with the
//! microsandbox Rust SDK, pinned to exactly 0.8.4 (ADR-0002).
//!
//! Only [`sdk`] uses SDK types; everything else here is plain data that L1 tests check without
//! KVM: the translation of a `BoxSpec` ([`BoxPlan`]), the fixed commands run inside the box
//! ([`agent_command`], [`copy_in_command`], [`collect_patch_command`]), box names and log paths,
//! and the parser for secret violations in the runtime log.

mod guest;
mod plan;
mod sdk;
mod secret_log;

pub use guest::{
    ENTRYPOINT, GuestCommand, RUNTIME_LOG_LEVEL, WORKSPACE, agent_command, box_home, box_name,
    collect_patch_command, copy_in_command, new_box_name, runtime_log_path,
};
pub use plan::{BoxPlan, LIFETIME_BACKSTOP, SecretPlan};
pub use sdk::{MicrosandboxRuntime, ProbeOutput};
pub use secret_log::{SecretRef, parse_secret_violations};

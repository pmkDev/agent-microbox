//! The microsandbox runtime adapter: implements [`microbox::SandboxRuntime`] with the
//! microsandbox Rust SDK, pinned to exactly 0.8.7 (ADR-0002).
//!
//! Only [`sdk`] uses SDK types; everything else here is plain data that L1 tests check without
//! KVM: the translation of a `BoxSpec` ([`BoxPlan`]), the fixed commands run inside the box
//! ([`agent_command`], [`copy_in_command`], [`collect_patch_command`]), box names and log paths,
//! the rule when a box start is tried again, and the parser for secret violations in the runtime
//! log.

mod guest;
mod plan;
mod retry;
mod sdk;
mod secret_log;

pub use guest::{
    AGENTS, ENTRYPOINT, GuestCommand, RUNTIME_LOG_LEVEL, TOOLCHAINS, WORKSPACE, abandoned_boxes,
    agent_command, agent_command_with_toolchains, agent_dir, box_home, box_lock, box_name,
    collect_patch_command, copy_in_command, login_state_command, new_box_name, parse_login_state,
    runtime_log_path, toolchain_dir,
};
pub use plan::{BoxPlan, HostServicePlan, LIFETIME_BACKSTOP, SecretPlan};
/// Contract-test-only host access that bypasses the policy (INV-10): compiled only with the
/// `l2` feature, which no production crate may enable (checked by `tests/architecture.rs`).
/// Production host access is the policy's host service (ADR-0012).
#[cfg(feature = "l2")]
pub use sdk::HostUpstream;
pub use sdk::{HOST_ALIAS, MicrosandboxRuntime, ProbeOutput};
pub use secret_log::{SecretRef, parse_secret_violations};

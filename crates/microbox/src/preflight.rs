//! Preflight: the host checks that must pass before any box starts (INV-01, INV-03, ADR-0007).
//!
//! There is no way to skip these checks: no flag, environment variable or config option.

use std::path::{Path, PathBuf};

use crate::runtime::SandboxRuntime;

/// The microsandbox version this CLI is built and tested against (ADR-0002).
pub const PINNED_RUNTIME_VERSION: &str = "0.8.7";

/// Where the KVM check looks. The CLI always uses [`KvmProbe::default`] (`/dev/kvm`); other paths
/// exist only so L1 tests can simulate hosts with and without KVM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvmProbe {
    device: PathBuf,
}

impl Default for KvmProbe {
    fn default() -> Self {
        Self {
            device: PathBuf::from("/dev/kvm"),
        }
    }
}

impl KvmProbe {
    /// Probes `device` instead of `/dev/kvm`. For tests.
    pub fn at(device: impl Into<PathBuf>) -> Self {
        Self {
            device: device.into(),
        }
    }

    pub fn device(&self) -> &Path {
        &self.device
    }
}

/// Why the host is not fit to run a box.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreflightError {
    #[error(
        "KVM is not available: {device} does not exist. microbox needs hardware virtualization \
         and has no fallback mode (ADR-0007)"
    )]
    KvmMissing { device: PathBuf },
    #[error(
        "KVM is not usable: cannot open {device} read-write ({reason}). Add your user to the \
         `kvm` group or fix the device permissions; microbox has no fallback mode (ADR-0007)"
    )]
    KvmNotAccessible { device: PathBuf, reason: String },
    #[error(
        "runtime version mismatch: found microsandbox {found}, this CLI requires exactly \
         {pinned}"
    )]
    RuntimeVersionMismatch { found: String, pinned: String },
    #[error("cannot determine the microsandbox runtime version: {reason}")]
    RuntimeUnavailable { reason: String },
    #[error("{reason}")]
    HostUnfit { reason: String },
}

/// Runs every preflight check. The first failing check wins; `microbox setup` runs each on its own.
pub(crate) fn check(kvm: &KvmProbe, runtime: &dyn SandboxRuntime) -> Result<(), PreflightError> {
    check_kvm(kvm)?;
    check_runtime_version(runtime)?;
    runtime.check_host().map_err(|e| PreflightError::HostUnfit {
        reason: e.to_string(),
    })
}

/// KVM is usable when the device exists and can be opened read-write, as the runtime will.
pub(crate) fn check_kvm(probe: &KvmProbe) -> Result<(), PreflightError> {
    let device = probe.device();
    if !device.exists() {
        return Err(PreflightError::KvmMissing {
            device: device.to_path_buf(),
        });
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(device)
        .map(drop)
        .map_err(|e| PreflightError::KvmNotAccessible {
            device: device.to_path_buf(),
            reason: e.to_string(),
        })
}

pub(crate) fn check_runtime_version(runtime: &dyn SandboxRuntime) -> Result<(), PreflightError> {
    let found = runtime
        .version()
        .map_err(|e| PreflightError::RuntimeUnavailable {
            reason: e.to_string(),
        })?;
    if found.trim() == PINNED_RUNTIME_VERSION {
        Ok(())
    } else {
        Err(PreflightError::RuntimeVersionMismatch {
            found: found.trim().to_owned(),
            pinned: PINNED_RUNTIME_VERSION.to_owned(),
        })
    }
}

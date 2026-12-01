//! The runtime the binary hands to `microbox::run`.
//!
//! The microsandbox adapter does not exist yet (ticket 11). Until it does, the host runtime
//! reports that it is not available, so every run stops at preflight and no box starts.

use std::io::Read;

use microbox::{
    Activity, AgentCommand, BoxId, BoxSpec, ExecResult, RuntimeError, SandboxRuntime,
    UntrustedPatch,
};

pub struct HostRuntime;

const NOT_AVAILABLE: &str =
    "no runtime adapter in this build (the microsandbox adapter arrives with ticket 11)";

impl SandboxRuntime for HostRuntime {
    fn version(&self) -> Result<String, RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn start(&self, _spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn exec(
        &self,
        _id: &BoxId,
        _command: &AgentCommand,
        _activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn copy_in(&self, _id: &BoxId, _archive: &mut dyn Read) -> Result<(), RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn collect_patch(&self, _id: &BoxId, _limit: u64) -> Result<UntrustedPatch, RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn runtime_log(&self, _id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }

    fn destroy(&self, _id: &BoxId) -> Result<(), RuntimeError> {
        Err(RuntimeError::new(NOT_AVAILABLE))
    }
}

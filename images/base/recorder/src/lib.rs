//! The process recorder of the agent images (ADR-0014): reports every program started in a box
//! to the box's host service, while it happens. The protocol is specified in
//! `docs/process-recorder.md`.

mod agent;
mod audit;
mod kernel;
mod procfs;
#[cfg(test)]
#[path = "../tests/support/programs.rs"]
#[allow(dead_code)]
mod programs;
mod recording;
mod service;
mod supervisor;

pub use agent::AgentError;
pub use kernel::KernelError;
pub use recording::{End, Exit, Lost, Outcome, Record, Recording, Start};
pub use service::{Endpoint, HOST_SERVICE, HostService, ServiceError};
pub use supervisor::{RecorderError, supervise};

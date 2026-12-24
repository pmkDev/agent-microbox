//! Limits of one run (INV-40). Defaults come from the spec ("Limits defaults"); a project policy
//! may raise them, each increase with a `reason` (the policy loader fills this struct).

use std::fmt;
use std::time::Duration;

/// The resource and time limits one run is held to.
///
/// Resource limits (vCPU, memory, disk, egress bandwidth) are handed to the runtime in
/// [`crate::BoxSpec`]. Setup, wall-clock and idle limits are enforced by the host: hitting any
/// of them destroys the box and the run yields no patch. `patch_bytes` bounds the patch,
/// `packages_bytes` the prepared packages, and `parallel_boxes` the boxes running on this host at
/// once (further runs wait).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Virtual CPUs of the box.
    pub vcpus: u32,
    /// Memory of the box, in MiB.
    pub memory_mib: u64,
    /// Disk of the box (workspace copy and the agent's writes), in MiB.
    pub disk_mib: u64,
    /// Longest the box may take to get ready for the agent: box start, image login state scan
    /// and copy-in. Not part of the wall clock.
    pub setup: Duration,
    /// Longest a run may take from the agent's start.
    pub wall_clock: Duration,
    /// Longest the agent may go without activity (agent output; see `SandboxRuntime::exec`).
    pub idle: Duration,
    /// Egress bandwidth of the box, in bytes per second.
    pub egress_bytes_per_sec: u64,
    /// Largest patch accepted, in bytes.
    pub patch_bytes: u64,
    /// Largest folder of prepared packages accepted, in bytes of the tar archive made of it.
    pub packages_bytes: u64,
    /// Boxes that may run on this host at once. Zero is treated as one.
    pub parallel_boxes: u32,
}

const MIB: u64 = 1024 * 1024;

impl Default for Limits {
    /// The spec defaults: 2 vCPU, 4 GB RAM, 5 GB box disk, 10 min setup, 30 min wall clock,
    /// 5 min idle, 10 MB/s egress, 1 MB patch, 2 parallel boxes per host; and 1 GB of prepared
    /// packages. "MB" and "GB" are binary here.
    fn default() -> Self {
        Self {
            vcpus: 2,
            memory_mib: 4 * 1024,
            disk_mib: 5 * 1024,
            setup: Duration::from_secs(10 * 60),
            wall_clock: Duration::from_secs(30 * 60),
            idle: Duration::from_secs(5 * 60),
            egress_bytes_per_sec: 10 * MIB,
            patch_bytes: MIB,
            packages_bytes: 1024 * MIB,
            parallel_boxes: 2,
        }
    }
}

/// Which host-enforced limit ended a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    /// Box start, image scan and copy-in took too long.
    Setup,
    WallClock,
    Idle,
}

impl LimitKind {
    /// Stable machine-readable name, used in the `limit_reached` event.
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::Setup => "setup",
            LimitKind::WallClock => "wall_clock",
            LimitKind::Idle => "idle",
        }
    }

    /// The configured value of this limit in `limits`.
    pub fn of(self, limits: &Limits) -> Duration {
        match self {
            LimitKind::Setup => limits.setup,
            LimitKind::WallClock => limits.wall_clock,
            LimitKind::Idle => limits.idle,
        }
    }
}

impl fmt::Display for LimitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

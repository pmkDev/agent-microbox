//! Host-side events: one JSONL file per run (INV-50, INV-51).
//!
//! Every record carries `schema_version`, `run_id`, `ts` and `type`. Events are produced on the
//! host only; nothing the guest writes becomes an event.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::patch::Violation;
mod report;
mod runtime_log;

pub use report::{DenialGroup, EventsReport, EventsReportError};
pub use runtime_log::{Denial, DenialKind, EgressAllowed, EgressEvent, RuntimeLogParser};

use crate::policy::EffectivePolicy;
use crate::runtime::SecretViolation;
use crate::secrets::Redactor;

/// Version of the event schema. A breaking change to any event bumps it (INV-51).
pub const EVENT_SCHEMA_VERSION: u32 = 1;

/// Unique identifier of one run.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunId(String);

impl RunId {
    /// A new identifier: UTC start time plus 64 random bits, e.g. `20261201T221500Z-3f9a…`.
    pub fn generate() -> Self {
        let ts = crate::time::now_compact();
        Self(format!("{ts}-{}", random_hex()))
    }

    /// `s` as the identifier of an earlier run, if it has the shape of one. Such a text is safe
    /// in a file name and in a branch name.
    pub fn parse(s: &str) -> Option<Self> {
        Self::is_well_formed(s).then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `s` has the exact shape of a generated run id (`YYYYMMDDTHHMMSSZ-<16 hex>`).
    pub(crate) fn is_well_formed(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 33
            && b[..8].iter().all(u8::is_ascii_digit)
            && b[8] == b'T'
            && b[9..15].iter().all(u8::is_ascii_digit)
            && b[15] == b'Z'
            && b[16] == b'-'
            && b[17..]
                .iter()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    }
}

/// 64 random bits as 16 hex digits, for a value that only has to be new.
pub(crate) fn random_hex() -> String {
    use std::hash::{BuildHasher, RandomState};
    // RandomState is seeded from the OS once per thread and then incremented, so this yields a
    // distinct value for every call.
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The event types of schema v1 produced so far.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Event {
    RunStarted {
        /// The effective policy of the run (profiles, project policy commit, allow entries,
        /// TLS interception).
        policy: EffectivePolicy,
        cli_version: &'static str,
        pinned_runtime_version: &'static str,
    },
    /// The pinned image passed the signature check and is booted by this digest (INV-02).
    ImageVerified {
        image: String,
        identity: &'static str,
        issuer: &'static str,
    },
    /// A `--dev-image` is booted without verification (INV-02).
    ImageUnverified { image: String },
    /// The image was refused; no box was started (INV-02).
    ImageRejected { image: String, reason: String },
    /// A toolchain bundle passed the signature and digest check (INV-04).
    ToolchainVerified {
        /// `<name>@<version>`.
        toolchain: String,
        /// The pinned `<repository>@sha256:<hex>`.
        bundle: String,
        identity: &'static str,
        issuer: &'static str,
    },
    /// A toolchain was refused; no box was started (INV-04).
    ToolchainRejected { toolchain: String, reason: String },
    /// A toolchain bundle was copied into the box.
    ToolchainCopied {
        toolchain: String,
        /// Size of the compressed archive.
        bytes: u64,
        duration_ms: u64,
    },
    /// The archive of an agent bundle has the checksum of its recipe (INV-06).
    AgentBundleVerified {
        /// `<name>@<version>`.
        agent: String,
        /// Where the maker offers it.
        url: String,
        sha256: &'static str,
    },
    /// An agent bundle was refused; the agent did not run (INV-06). Follows
    /// `agent_bundle_verified` when the run's copy was changed after that check.
    AgentBundleRejected { agent: String, reason: String },
    /// An agent bundle was copied into the box.
    AgentBundleCopied {
        agent: String,
        /// Size of the compressed archive.
        bytes: u64,
        duration_ms: u64,
    },
    /// The packages folder was refused; no box was started (INV-05).
    PackagesRejected { reason: String },
    /// The prepared packages were copied into the box.
    PackagesCopied {
        files: u64,
        /// Total size of the files.
        bytes: u64,
        duration_ms: u64,
    },
    /// The run's checkout exists: from which repository and commit the patch will be.
    WorkspaceCreated {
        /// The git directory that all worktrees of the repository share, without links in its
        /// path.
        repository: String,
        /// Full object id.
        base_commit: String,
    },
    /// The base commit switches git filters on, which no run executes: the box has these files
    /// as git stores them (INV-33).
    FiltersNotRun {
        /// Their names, such as `lfs`.
        filters: Vec<String>,
        /// How many files they are switched on for.
        files: usize,
        /// The first of those paths, at most 20.
        paths: Vec<String>,
    },
    /// The patch from the box broke a patch rule; names every reason and path (INV-32).
    PatchRejected { violations: Vec<Violation> },
    /// A request the runtime refused, parsed from its log (INV-50).
    Denial(Denial),
    /// A TLS connection the runtime allowed and intercepted (ADR-0010).
    EgressAllowed(EgressAllowed),
    /// A placeholder sent to a destination its secret is not bound to; blocked (ADR-0006).
    SecretViolation(SecretViolation),
    /// One hook invocation and what came of it (INV-13).
    HookResult {
        /// `pre-start` or `on-violation`.
        hook: &'static str,
        /// The argv list that was spawned.
        command: Vec<String>,
        /// Where the hook is configured: `profile:<name>` or `project`.
        origin: String,
        /// The type of the event the hook received on stdin.
        trigger: &'static str,
        /// `continue`, `block`, `failed` or `timeout`.
        result: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        duration_ms: u64,
    },
    /// Agent login state found in the workspace copy, the packages folder or the image; the agent
    /// did not run (INV-24).
    LoginStateFound {
        /// `workspace`, `packages` or `image`.
        location: &'static str,
        /// The paths found, at most 20.
        paths: Vec<String>,
    },
    /// A host-enforced limit ended the run (INV-40).
    LimitReached { limit: &'static str, limit_ms: u64 },
    RunFinished {
        status: &'static str,
        exit_code: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        duration_ms: u64,
        /// The denials recorded in this run's event file, by kind.
        denials: DenialCounts,
    },
}

/// How many denials of each kind a run's event file holds (`run_finished.denials`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) struct DenialCounts {
    dns: u64,
    tcp: u64,
    secret_violation: u64,
}

impl DenialCounts {
    /// Counts `event` if it is a denial or a secret violation.
    fn count(&mut self, event: &Event) {
        match event {
            Event::Denial(d) => match d.kind {
                DenialKind::Dns => self.dns += 1,
                DenialKind::Tcp => self.tcp += 1,
            },
            Event::SecretViolation(_) => self.secret_violation += 1,
            _ => {}
        }
    }
}

impl Event {
    /// The event's `type`, as written to the event file.
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Event::RunStarted { .. } => "run_started",
            Event::ImageVerified { .. } => "image_verified",
            Event::ImageUnverified { .. } => "image_unverified",
            Event::ImageRejected { .. } => "image_rejected",
            Event::ToolchainVerified { .. } => "toolchain_verified",
            Event::ToolchainRejected { .. } => "toolchain_rejected",
            Event::ToolchainCopied { .. } => "toolchain_copied",
            Event::AgentBundleVerified { .. } => "agent_bundle_verified",
            Event::AgentBundleRejected { .. } => "agent_bundle_rejected",
            Event::AgentBundleCopied { .. } => "agent_bundle_copied",
            Event::PackagesRejected { .. } => "packages_rejected",
            Event::PackagesCopied { .. } => "packages_copied",
            Event::WorkspaceCreated { .. } => "workspace_created",
            Event::FiltersNotRun { .. } => "filters_not_run",
            Event::Denial(_) => "denial",
            Event::EgressAllowed(_) => "egress_allowed",
            Event::SecretViolation(_) => "secret_violation",
            Event::PatchRejected { .. } => "patch_rejected",
            Event::HookResult { .. } => "hook_result",
            Event::LoginStateFound { .. } => "login_state_found",
            Event::LimitReached { .. } => "limit_reached",
            Event::RunFinished { .. } => "run_finished",
        }
    }

    /// Whether `on-violation` hooks are notified of this event (`denial`, `secret_violation`).
    pub(crate) fn is_violation(&self) -> bool {
        matches!(self, Event::Denial(_) | Event::SecretViolation(_))
    }
}

impl From<EgressEvent> for Event {
    fn from(event: EgressEvent) -> Self {
        match event {
            EgressEvent::Denial(d) => Event::Denial(d),
            EgressEvent::Allowed(a) => Event::EgressAllowed(a),
        }
    }
}

#[derive(Serialize)]
struct Record<'a> {
    schema_version: u32,
    run_id: &'a str,
    ts: String,
    /// Present (and `true`) on every record of a run with `--dev-image` (INV-02).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dev_image: bool,
    #[serde(flatten)]
    event: &'a Event,
}

/// The JSONL event file of one run. Records are appended and flushed one by one, so a crash
/// leaves every earlier record on disk.
#[derive(Debug)]
pub(crate) struct EventLog {
    run_id: RunId,
    path: PathBuf,
    file: File,
    dev_image: bool,
    redactor: Redactor,
    denials: DenialCounts,
}

impl EventLog {
    /// Tags every record written from now on with `dev_image: true`.
    pub(crate) fn tag_dev_image(&mut self) {
        self.dev_image = true;
    }

    /// Creates `<dir>/<run_id>.jsonl`. Never overwrites an existing file.
    pub(crate) fn create(dir: &Path, run_id: &RunId) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{run_id}.jsonl"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            run_id: run_id.clone(),
            path,
            file,
            dev_image: false,
            redactor: Redactor::default(),
            denials: DenialCounts::default(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The denials written so far.
    pub(crate) fn denials(&self) -> DenialCounts {
        self.denials
    }

    /// From now on, every record passes `redactor` before it is written (INV-22).
    pub(crate) fn set_redactor(&mut self, redactor: Redactor) {
        self.redactor = redactor;
    }

    /// Appends `event` and returns the record as written (one line of JSON, without the newline),
    /// after the redactor (INV-22).
    pub(crate) fn write(&mut self, event: &Event) -> io::Result<String> {
        let record = Record {
            schema_version: EVENT_SCHEMA_VERSION,
            run_id: self.run_id.as_str(),
            ts: crate::time::rfc3339(SystemTime::now()),
            dev_image: self.dev_image,
            event,
        };
        let mut line = self.redactor.redact(&serde_json::to_string(&record)?);
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.flush()?;
        self.denials.count(event);
        line.pop();
        Ok(line)
    }
}

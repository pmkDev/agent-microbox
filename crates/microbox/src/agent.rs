//! Agent bundles (INV-06, ADR-0017): one agent program in one exact version, downloaded from its
//! maker and copied into a box.
//!
//! What an agent bundle is, and where it comes from, is a recipe compiled into the CLI. The host
//! downloads the maker's archive once and keeps it. Nobody signs it for us, so the checksum in
//! the recipe decides alone, and the kept file is not trusted: every run copies it into a file of
//! its own and compares what it copied with the checksum. That copy is not trusted either: it is
//! compared again while it is read into the box ([`archive`]).

use std::fmt;
use std::fs::File;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::events::RunId;
use crate::image::open_regular;
use crate::runtime::AgentCommand;
use crate::secrets::Redactor;
use crate::toolchain::{Scratch, remove_abandoned_below};

mod archive;
mod claude_code;
mod curl;

pub(crate) use archive::CheckedArchive;
pub use claude_code::CLAUDE_CODE;
pub use curl::CurlFetcher;

/// Everything `microbox` knows about one agent. A new version is a change to this repository.
///
/// Only this module can make a recipe, and nobody can change one, so a program built on this crate
/// can choose among those that are compiled in, and no more (INV-06). Its fields can be read:
///
/// ```
/// assert_eq!(microbox::CLAUDE_CODE.name, "claude-code");
/// let fields = microbox::RecipeFields { sha256: "00", ..*microbox::CLAUDE_CODE };
/// ```
///
/// Fields make no recipe:
///
/// ```compile_fail,E0423
/// let fields = microbox::RecipeFields { sha256: "00", ..*microbox::CLAUDE_CODE };
/// let recipe = microbox::AgentRecipe(fields);
/// ```
///
/// And a recipe stays as it is:
///
/// ```compile_fail,E0594
/// let mut recipe = microbox::CLAUDE_CODE;
/// recipe.sha256 = "00";
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentRecipe(RecipeFields);

/// What is in an [`AgentRecipe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipeFields {
    /// Lowercase letters, digits and `-`; part of a path in the box and on the host.
    pub name: &'static str,
    pub version: &'static str,
    /// Where the maker offers the archive; `{version}` stands for the version.
    pub address: &'static str,
    /// SHA-256 of the gzip tar archive, as lowercase hex. It decides what enters a box.
    pub sha256: &'static str,
    /// Size of the archive in bytes. A download that gets larger is stopped.
    pub size: u64,
    /// The program's path in the archive.
    pub program: &'static str,
    /// What the program is called in the box, on `PATH`.
    pub command: &'static str,
    /// The arguments for a run without a person. The task follows as one more argument.
    pub args: &'static [&'static str],
    /// What `command` adds to the program's environment.
    pub env: &'static [(&'static str, &'static str)],
    /// The settings that belong to root.
    pub settings: RootFile,
    /// The profile that opens the agent's model API.
    pub profile: &'static str,
}

/// A file in the box that only root can write and everyone can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootFile {
    /// Absolute, in a directory of its own.
    pub path: &'static str,
    pub content: &'static str,
}

/// For reading only: there is no `DerefMut`.
impl Deref for AgentRecipe {
    type Target = RecipeFields;

    fn deref(&self) -> &RecipeFields {
        &self.0
    }
}

impl AgentRecipe {
    /// A recipe for a test. It exists only with the feature `test-recipes`, which no crate may
    /// turn on but for its own tests (checked by `own_toolchains`).
    #[cfg(feature = "test-recipes")]
    pub const fn for_tests(fields: RecipeFields) -> Self {
        Self(fields)
    }

    /// The address of this version's archive.
    pub fn url(&self) -> String {
        self.address.replace("{version}", self.version)
    }

    /// What the box runs to give `task` to this agent. The task is exactly one argument, whatever
    /// is in it.
    pub fn command_for(&self, task: &str) -> AgentCommand {
        AgentCommand::program(
            std::iter::once(self.command).chain(self.args.iter().copied()),
            task,
        )
    }
}

/// `<name>@<version>`
impl fmt::Display for AgentRecipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// Downloads the archive of an agent bundle.
pub trait AgentFetcher: fmt::Debug + Send + Sync {
    /// Writes what `url` serves into the empty file `out`. May stop, with an error, once that is
    /// more than `size` bytes. Nothing written there is trusted; the run compares it with the
    /// checksum.
    fn fetch(&self, url: &str, size: u64, out: File) -> Result<(), DownloadError>;
}

/// Why a download did not work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DownloadError(String);

impl DownloadError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// The agent a run gets, and how its archive is downloaded when the host does not have it yet.
#[derive(Debug, Clone)]
pub struct AgentBundle {
    /// One that is compiled in, such as [`CLAUDE_CODE`] (INV-06).
    pub recipe: AgentRecipe,
    pub fetcher: Arc<dyn AgentFetcher>,
}

/// Why the run refused an agent bundle. The agent did not run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("agent bundle `{agent}` cannot be used: {reason} (INV-06)")]
pub struct AgentBundleRejection {
    agent: String,
    reason: String,
}

impl AgentBundleRejection {
    /// The bundle that was refused, `<name>@<version>`.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The same rejection with every loaded secret value replaced (INV-22): a reason can quote
    /// what the download said.
    pub(crate) fn redacted(mut self, redactor: &Redactor) -> Self {
        self.reason = redactor.redact(&self.reason);
        self
    }
}

/// Why the agent bundle of a run could not be made ready.
#[derive(Debug)]
pub(crate) enum FetchError {
    Rejected(AgentBundleRejection),
    /// The host's own state directory failed.
    Host(String),
}

/// An agent bundle whose bytes are the ones of its recipe, ready to be copied into a box.
#[derive(Debug)]
pub(crate) struct VerifiedAgent {
    pub(crate) recipe: AgentRecipe,
    pub(crate) archive: CheckedArchive,
}

impl VerifiedAgent {
    /// Why the run refuses the bundle after all: its own copy was changed after the check. Asked
    /// once the box has read the archive, whatever the runtime made of the failed read.
    pub(crate) fn changed(&self) -> Option<AgentBundleRejection> {
        self.archive.changed().map(|reason| AgentBundleRejection {
            agent: self.recipe.to_string(),
            reason: format!(
                "the run's own copy of the archive was changed after the check: {reason}. \
                 Something on this host wrote to it, for example a `pre-start` hook"
            ),
        })
    }
}

impl AgentBundle {
    /// Takes the run's own copy of the archive and compares it with the checksum. Downloads the
    /// archive first if the host does not have it, and keeps it when it is the right one.
    pub(crate) fn fetch(
        &self,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<VerifiedAgent, FetchError> {
        let kept =
            store(state_dir).join(format!("{}-{}.tgz", self.recipe.name, self.recipe.version));
        let archive = match open_regular(&kept) {
            Ok(file) => self.checked_copy(file, state_dir, run_id).map_err(|e| {
                e.because(|reason| {
                    format!(
                        "{} {reason}: it was changed or is damaged. Delete it, and the next run \
                         downloads it again",
                        kept.display()
                    )
                })
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.download(&kept, state_dir, run_id)
            }
            Err(e) => Err(CopyError::Refused(format!(
                "cannot read {}: {e}",
                kept.display()
            ))),
        };
        match archive {
            Ok(archive) => Ok(VerifiedAgent {
                recipe: self.recipe,
                archive,
            }),
            Err(CopyError::Refused(reason)) => Err(FetchError::Rejected(AgentBundleRejection {
                agent: self.recipe.to_string(),
                reason,
            })),
            Err(CopyError::Host(e)) => Err(FetchError::Host(format!(
                "cannot keep agent bundle {} in {}: {e}",
                self.recipe,
                store(state_dir).display()
            ))),
        }
    }

    /// Downloads into a directory of this run and moves the archive to `kept` once it was
    /// checked: whatever ends a download, `kept` is complete or does not exist.
    fn download(
        &self,
        kept: &Path,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<CheckedArchive, CopyError> {
        let scratch = Scratch::create(&store(state_dir), run_id).map_err(CopyError::Host)?;
        let archive = self.download_into(&scratch.dir().join("archive"), kept, state_dir, run_id);
        let removed = scratch.remove().map_err(CopyError::Host);
        archive.and_then(|archive| removed.map(|()| archive))
    }

    fn download_into(
        &self,
        partial: &Path,
        kept: &Path,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<CheckedArchive, CopyError> {
        let url = self.recipe.url();
        let out = File::create_new(partial).map_err(CopyError::Host)?;
        self.fetcher
            .fetch(&url, self.recipe.size, out)
            .map_err(|e| CopyError::Refused(format!("cannot download {url}: {e}")))?;
        let file = open_regular(partial).map_err(CopyError::Host)?;
        // A crash of the host must not leave a kept file without its content.
        file.sync_all().map_err(CopyError::Host)?;
        let archive = self
            .checked_copy(file, state_dir, run_id)
            .map_err(|e| e.because(|reason| format!("what {url} serves {reason}")))?;
        std::fs::rename(partial, kept).map_err(CopyError::Host)?;
        Ok(archive)
    }

    /// The run's own copy of `source`, compared with the recipe, so nothing that happens to
    /// `source` later reaches a box.
    fn checked_copy(
        &self,
        source: File,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<CheckedArchive, CopyError> {
        let RecipeFields { sha256, size, .. } = *self.recipe;
        let name = format!("agent-{run_id}.tgz");
        CheckedArchive::copy(source, size, sha256, state_dir, &name)
    }
}

/// Why there is no checked copy of an archive.
enum CopyError {
    /// The archive is not the pinned one, or cannot be had.
    Refused(String),
    /// The host's own state directory failed.
    Host(io::Error),
}

impl CopyError {
    /// The refusal in the words of `sentence`.
    fn because(self, sentence: impl FnOnce(String) -> String) -> Self {
        match self {
            Self::Refused(reason) => Self::Refused(sentence(reason)),
            host => host,
        }
    }
}

/// Where the host keeps the archives, and runs download into, a directory each.
fn store(state_dir: &Path) -> PathBuf {
    state_dir.join("agents")
}

/// Removes what killed runs were downloading (INV-42). Every run calls it, also one without an
/// agent bundle. Kept archives stay.
pub(crate) fn remove_abandoned(state_dir: &Path) -> io::Result<()> {
    remove_abandoned_below(&store(state_dir))
}

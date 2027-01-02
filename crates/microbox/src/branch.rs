//! `microbox branch`: puts the patch of an earlier run on a new branch of the user's repository.
//!
//! The run's record says which repository and base commit the patch belongs to; the patch is
//! validated again and applied in a [`CleanCheckout`](crate::clean_checkout). The user's checkout,
//! index and current branch are not touched: the repository gets a few objects and one reference.

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rustix::fs::OFlags;
use serde::Serialize;

use crate::clean_checkout::{CleanCheckout, Identity};
use crate::events::{EVENT_SCHEMA_VERSION, EventsReport, RunId};
use crate::outcome::ExitCode;
use crate::patch::{
    DEFAULT_PATCH_LIMIT_BYTES, PatchRejection, UntrustedPatch, validate_patch, validate_result,
};
use crate::screen::visible;
use crate::workspace::{CommitId, WorkspaceError, git_command, io_err, repository};

/// Which run, and where its results and the repository are.
#[derive(Debug, Clone)]
pub struct BranchRequest {
    /// A checkout of the repository the run started from.
    pub repo: PathBuf,
    pub run_id: RunId,
    /// The directory the run wrote its event file and its patch to.
    pub events_dir: PathBuf,
    /// The runs' [`worktrees_dir`](crate::WorkspaceRequest::worktrees_dir): the clean checkout
    /// is made here, and removed again.
    /// It is closed to other users and refused like the one of a run.
    pub worktrees_dir: PathBuf,
}

/// The branch that [`create_branch`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBranch {
    pub run_id: RunId,
    /// `microbox/<run-id>`.
    pub branch: String,
    /// The one commit on it, not signed.
    pub commit: String,
    /// The commit's parent.
    pub base_commit: String,
    /// Author and committer, `<name> <<email>>`, as git knows the user.
    pub author: String,
    /// Every path the patch touches, sorted.
    pub files: Vec<String>,
}

/// Why there is no branch. The repository's references are as they were.
///
/// The texts are safe for a terminal: they name things that the box or the repository chose.
#[derive(Debug, thiserror::Error)]
pub enum BranchError {
    #[error("no run `{run_id}` ({} not found)", shown_path(.event_file))]
    UnknownRun { run_id: RunId, event_file: PathBuf },
    #[error("cannot read {}: {}", shown_path(.file), visible(.reason))]
    Unreadable { file: PathBuf, reason: String },
    #[error("run {0} has not finished, or was killed: there is no result to put on a branch")]
    NotFinished(RunId),
    #[error("run {run_id} ended with `{}`: there is no patch to put on a branch", visible(.status))]
    NotSucceeded { run_id: RunId, status: String },
    #[error(
        "run {run_id} has no patch in {}: it changed nothing, or the file is gone",
        shown_path(.patch_file)
    )]
    NoChanges { run_id: RunId, patch_file: PathBuf },
    #[error(
        "the record of run {0} does not say which repository and commit its patch belongs to, \
         because an older microbox wrote it: run the task again, or apply the patch by hand"
    )]
    NoOrigin(RunId),
    #[error(
        "the patch of run {run_id} belongs to another repository: {}, not {}",
        visible(.origin),
        visible(.here)
    )]
    OtherRepository {
        run_id: RunId,
        /// The git directories.
        origin: String,
        here: String,
    },
    #[error("{}", visible(&.0.to_string()))]
    PatchRejected(PatchRejection),
    #[error("the repository does not have commit {base_commit}, which run {run_id} started from")]
    NoBaseCommit { run_id: RunId, base_commit: String },
    #[error("the branch `{0}` exists already")]
    BranchExists(String),
    #[error(
        "git cannot have the branches `{PREFIX}` and `{0}` at the same time: rename or delete \
         `{PREFIX}`"
    )]
    NameTaken(String),
    #[error(
        "git does not know who you are, and the commit needs an author: set `user.name` and \
         `user.email` with `git config --global`"
    )]
    NoIdentity,
    #[error("the patch of run {run_id} does not apply to its base commit: {}", shown_lines(.reason))]
    DoesNotApply { run_id: RunId, reason: String },
    #[error("{}", shown_lines(&.0.to_string()))]
    Workspace(#[from] WorkspaceError),
}

impl BranchError {
    /// The process exit code this error maps to.
    pub fn exit_code(&self) -> ExitCode {
        match self {
            // As for `microbox events`.
            Self::UnknownRun { .. } => ExitCode::Usage,
            Self::Unreadable { .. } | Self::Workspace(_) => ExitCode::InternalError,
            Self::PatchRejected(_) => ExitCode::PatchRejected,
            Self::NotFinished(_)
            | Self::NotSucceeded { .. }
            | Self::NoChanges { .. }
            | Self::NoOrigin(_)
            | Self::OtherRepository { .. }
            | Self::NoBaseCommit { .. }
            | Self::BranchExists(_)
            | Self::NameTaken(_)
            | Self::NoIdentity
            | Self::DoesNotApply { .. } => ExitCode::BranchRefused,
        }
    }
}

/// The part of a branch name before the run id and its slash.
const PREFIX: &str = "microbox";

/// Commits the patch of `request`'s run on top of its base commit and names the commit with the
/// new branch `microbox/<run-id>`.
///
/// Nothing that the repository's config or the patch names is started (INV-33). In the user's
/// repository itself git only looks up where it is and who the user is.
pub fn create_branch(request: &BranchRequest) -> Result<RunBranch, BranchError> {
    let run_id = &request.run_id;
    let record = Record::read(run_id, &request.events_dir)?;
    let patch_file = request.events_dir.join(format!("{run_id}.patch"));
    let patch = read_file(&patch_file, record.patch_limit)
        .map_err(|e| unreadable(&patch_file, e.to_string()))?
        .unwrap_or_default();
    if patch.is_empty() {
        return Err(BranchError::NoChanges {
            run_id: run_id.clone(),
            patch_file,
        });
    }
    let Some((origin, base)) = record.origin else {
        return Err(BranchError::NoOrigin(run_id.clone()));
    };
    let here = repository(&request.repo)?.to_string_lossy().into_owned();
    if here != origin {
        return Err(BranchError::OtherRepository {
            run_id: run_id.clone(),
            origin,
            here,
        });
    }
    let patch = validate_patch(UntrustedPatch::new(patch), record.patch_limit)
        .map_err(BranchError::PatchRejected)?;

    let Some(checkout) = CleanCheckout::create(&request.repo, &base, &request.worktrees_dir)?
    else {
        return Err(BranchError::NoBaseCommit {
            run_id: run_id.clone(),
            base_commit: base.as_str().to_owned(),
        });
    };
    let branch = format!("{PREFIX}/{run_id}");
    let reference = format!("refs/heads/{branch}");
    if checkout.has_ref(&reference)? {
        return Err(BranchError::BranchExists(branch));
    }
    if checkout.has_ref(&format!("refs/heads/{PREFIX}"))? {
        return Err(BranchError::NameTaken(branch));
    }
    let author = user_identity(&request.repo)?.ok_or(BranchError::NoIdentity)?;
    checkout
        .apply(&patch)?
        .map_err(|reason| BranchError::DoesNotApply {
            run_id: run_id.clone(),
            reason,
        })?;
    validate_result(&checkout.changed_modes()?).map_err(BranchError::PatchRejected)?;
    let commit = checkout.commit(&author, &message(run_id, &base))?;
    checkout.create_ref(&reference, &commit).map_err(|e| {
        // Somebody else created it since the look above.
        match checkout.has_ref(&reference) {
            Ok(true) => BranchError::BranchExists(branch.clone()),
            _ => e.into(),
        }
    })?;
    Ok(RunBranch {
        run_id: run_id.clone(),
        branch,
        commit: commit.as_str().to_owned(),
        base_commit: base.as_str().to_owned(),
        author: format!(
            "{} <{}>",
            String::from_utf8_lossy(&author.name),
            String::from_utf8_lossy(&author.email)
        ),
        files: patch.files().to_vec(),
    })
}

impl RunBranch {
    /// One-line JSON for machine callers (`microbox branch --json`).
    pub fn summary_json(&self) -> String {
        #[derive(Serialize)]
        struct Summary<'a> {
            schema_version: u32,
            run_id: &'a str,
            branch: &'a str,
            commit: &'a str,
            base_commit: &'a str,
            author: &'a str,
            signed: bool,
            files: &'a [String],
        }
        let summary = Summary {
            schema_version: EVENT_SCHEMA_VERSION,
            run_id: self.run_id.as_str(),
            branch: &self.branch,
            commit: &self.commit,
            base_commit: &self.base_commit,
            author: &self.author,
            signed: false,
            files: &self.files,
        };
        // Plain strings always serialize; keep the output machine-readable anyway.
        serde_json::to_string(&summary).unwrap_or_else(|e| {
            ExitCode::InternalError.error_json(&format!("cannot serialize summary: {e}"))
        })
    }

    /// Text for humans. Never parse it; use [`RunBranch::summary_json`].
    pub fn to_human(&self) -> String {
        format!(
            "branch {} holds the changes of the run: {} file(s), commit {} on top of {}\n\
             committed as {}, not signed\n\
             your current branch, index and files are unchanged\n",
            self.branch,
            self.files.len(),
            self.commit,
            self.base_commit,
            visible(&self.author)
        )
    }
}

fn message(run_id: &RunId, base: &CommitId) -> String {
    format!(
        "Changes of microbox run {run_id}\n\n\
         A coding agent made these changes in a box, starting from commit\n{}.\n\n\
         Microbox-Run: {run_id}\n",
        base.as_str()
    )
}

/// What a run's event file says about its patch.
struct Record {
    /// The repository and the base commit. An older microbox did not record them.
    origin: Option<(String, CommitId)>,
    /// The size limit the run held its patch to.
    patch_limit: u64,
}

impl Record {
    /// Reads the record of a run that ended successfully.
    fn read(run_id: &RunId, events_dir: &Path) -> Result<Self, BranchError> {
        let file = events_dir.join(format!("{run_id}.jsonl"));
        let malformed = |reason: &str| unreadable(&file, reason.to_owned());
        let Some(bytes) = read_file(&file, u64::MAX).map_err(|e| malformed(&e.to_string()))? else {
            return Err(BranchError::UnknownRun {
                run_id: run_id.clone(),
                event_file: file,
            });
        };
        let text = String::from_utf8(bytes).map_err(|_| malformed("not UTF-8"))?;
        let report = EventsReport::from_jsonl(&text, &[]).map_err(|e| malformed(&e.to_string()))?;
        if report.run_id != run_id.as_str() {
            return Err(malformed("it is the record of another run"));
        }
        let event = |ty: &str| report.events.iter().find(|e| e["type"] == ty);

        let Some(finished) = event("run_finished") else {
            return Err(BranchError::NotFinished(run_id.clone()));
        };
        if finished["status"] != "succeeded" {
            return Err(BranchError::NotSucceeded {
                run_id: run_id.clone(),
                status: finished["status"].as_str().unwrap_or("unknown").to_owned(),
            });
        }
        let origin = match event("workspace_created") {
            None => None,
            Some(created) => {
                let repository = created["repository"].as_str();
                let base = created["base_commit"].as_str().and_then(CommitId::parse);
                let (Some(repository), Some(base)) = (repository, base) else {
                    return Err(malformed(
                        "`workspace_created` names no repository or commit",
                    ));
                };
                Some((repository.to_owned(), base))
            }
        };
        let patch_limit = event("run_started")
            .and_then(|started| started["policy"]["limits"].as_array())
            .and_then(|limits| limits.iter().find(|l| l["limit"] == "patch_bytes"))
            .and_then(|limit| limit["value"].as_u64())
            .unwrap_or(DEFAULT_PATCH_LIMIT_BYTES);
        Ok(Self {
            origin,
            patch_limit,
        })
    }
}

/// The content of `path`, of a larger file one byte more than `limit`; `None` if there is no such
/// file. The directory can come with the repository, so a link is not followed and a FIFO does
/// not block.
pub(crate) fn read_file(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path);
    let file = match file {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut content = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut content)?;
    Ok(Some(content))
}

/// Who `git commit` in `repo` would name as the author, from the repository's, the user's and the
/// system's config. `None` if they do not say: git's guess from the host's name is no identity.
fn user_identity(repo: &Path) -> Result<Option<Identity>, WorkspaceError> {
    let out = git_command(repo)
        .args(["-c", "user.useConfigOnly=true", "var", "GIT_AUTHOR_IDENT"])
        .stdin(Stdio::null())
        .output()
        .map_err(io_err("run git"))?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(parse_identity(&out.stdout))
}

/// `<name> <<email>> <time> <zone>`. Git removes `<` and `>` from name and email.
fn parse_identity(ident: &[u8]) -> Option<Identity> {
    let at = |wanted: u8| ident.iter().position(|&b| b == wanted);
    let (open, close) = (at(b'<')?, at(b'>')?);
    Some(Identity {
        name: ident.get(..open)?.trim_ascii().to_vec(),
        email: ident.get(open + 1..close)?.to_vec(),
    })
}

fn unreadable(file: &Path, reason: String) -> BranchError {
    BranchError::Unreadable {
        file: file.to_path_buf(),
        reason,
    }
}

/// What git printed, on one line.
fn shown_lines(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(visible).collect();
    lines.join("; ")
}

fn shown_path(path: &Path) -> String {
    visible(&path.to_string_lossy())
}

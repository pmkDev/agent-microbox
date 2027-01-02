//! `microbox claude "<task>"`: a [`run`] of Claude Code on the repository the user stands in, with
//! the choices made that `microbox run` leaves to its caller, and a look at the result.
//!
//! - The base commit is `HEAD`, with its project policy. The user says yes to a project policy
//!   before it applies for the first time ([`PolicyReview`], ADR-0019).
//! - The kind of key decides the profile ([`ClaudeKey`]). A project policy cannot touch the key.
//! - The agent is an agent bundle; the task is one argument of its command line.
//! - The idle limit lies above the wall-clock limit: a tool call that prints nothing for a long
//!   time is work. A stuck agent ends at the wall-clock limit.
//!
//! Questions go through the terminal in [`ClaudeRequest::secrets`]. Without one nothing is asked,
//! and what would need an answer is an error that says what to do. Whatever comes from the
//! repository or the box is escaped before it is shown ([`crate::screen`]).

mod key;
mod progress;
mod result;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

pub use key::ClaudeKey;
pub(crate) use key::{KEY_PROFILES, STORED_KEY};
pub use result::DEFAULT_EVENTS_DIR;

use crate::agent::AgentBundle;
use crate::branch::{BranchError, RunBranch};
use crate::hooks::DEFAULT_HOOK_TIMEOUT;
use crate::image::ImageRequest;
use crate::limits::Limits;
use crate::outcome::{ExitCode, RunOutcome};
use crate::policy::{
    Approval, ApprovalError, ApprovedPolicy, BaseCommit, EffectivePolicy, PROJECT_POLICY_FILE,
    PolicyError, PolicyRequest, PolicyReview, SecretEntry, SecretSource,
};
use crate::preflight::KvmProbe;
use crate::run::{RunRequest, WorkspaceRequest, run};
use crate::runtime::SandboxRuntime;
use crate::screen::{Screen, wrapped};
use crate::secrets::{SecretProviders, TerminalError};
use crate::toolchain::ToolchainSupply;
use crate::workspace::{WorkspaceError, check, git, git_command, io_err, repository, resolve_base};
use progress::{Progress, WatchedFetcher, WatchedRuntime};

/// How far the idle limit lies above the wall-clock limit, so that never both are reached.
const ABOVE_WALL_CLOCK: Duration = Duration::from_secs(60);

/// What the short form needs from its caller. Every field that [`RunRequest`] has too means the
/// same there.
#[derive(Debug, Clone)]
pub struct ClaudeRequest {
    /// What Claude Code shall do. It gets it as exactly one argument, whatever is in it.
    pub task: String,
    /// A directory in the repository to work on.
    pub repo: PathBuf,
    pub events_dir: PathBuf,
    pub worktrees_dir: PathBuf,
    pub state_dir: PathBuf,
    pub kvm: KvmProbe,
    /// Where the key is looked for. `terminal` is also where every question is asked; `None`: in
    /// this call nothing is asked. `source_overrides` is not for the caller: the key sets it.
    pub secrets: SecretProviders,
    pub image: ImageRequest,
    pub toolchains: ToolchainSupply,
    /// Claude Code. A field only for tests, which have no 166 MB to download.
    pub agent: AgentBundle,
}

/// Why there was no run. No box was started.
///
/// The texts can hold what a repository chose: a terminal gets them through [`Screen::say`].
#[derive(Debug, thiserror::Error)]
pub enum ClaudeError {
    #[error(
        "this is no git repository. Go to the folder of your project and try again. Git says: {0}"
    )]
    NoRepository(String),
    #[error("this repository has no commit yet. Claude Code works on a copy of the last commit")]
    NoCommit,
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Approval(ApprovalError),
    #[error(
        "{} the project policy ({PROJECT_POLICY_FILE}) of this repository. It can start programs \
         on this machine, so the first time, and after every change, `microbox claude` shows what \
         it allows and asks. Nobody is asked without a terminal, with `--json` or when the \
         variable CI is set: run the command once on a terminal without them. `microbox run` \
         applies a project policy without asking",
        if *.changed { "since you said yes, somebody changed" } else { "you have not said yes to" }
    )]
    ApprovalMissing {
        /// The user said yes to another content before.
        changed: bool,
    },
    #[error("you did not say yes to the project policy ({PROJECT_POLICY_FILE}): nothing was run")]
    Declined,
    #[error(
        "no key for Claude Code. Set ANTHROPIC_API_KEY (an Anthropic API key) or \
         CLAUDE_CODE_OAUTH_TOKEN (the token of your Claude subscription, from `claude \
         setup-token`), or store an API key with `microbox key store ANTHROPIC_API_KEY`. Nobody is \
         asked for one without a terminal, with `--json` or when the variable CI is set. {0}"
    )]
    NoKey(String),
    #[error("no key chosen: nothing was run")]
    NoKeyChosen,
    #[error(
        "the project policy ({PROJECT_POLICY_FILE}) has a secret `{secret}` for the key that \
         Claude Code works with. `microbox claude` alone decides where that key goes. `microbox \
         run` accepts such a policy"
    )]
    KeyInPolicy { secret: String },
    #[error(
        "the project policy ({PROJECT_POLICY_FILE}) takes the secret `{secret}` from a KeePassXC \
         database, which `microbox claude` cannot open. Use `microbox run` with `--keepassxc-db`"
    )]
    NeedsKeepassxc { secret: String },
    #[error(
        "the project policy ({PROJECT_POLICY_FILE}) takes away the host that Claude Code reaches \
         its model at"
    )]
    NoModel,
    #[error(transparent)]
    Terminal(#[from] TerminalError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
}

impl ClaudeError {
    /// The process exit code this error maps to.
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::NoRepository(_)
            | Self::NoCommit
            | Self::ApprovalMissing { .. }
            | Self::NoKey(_)
            | Self::NoKeyChosen => ExitCode::Usage,
            Self::Policy(_)
            | Self::Declined
            | Self::KeyInPolicy { .. }
            | Self::NeedsKeepassxc { .. }
            | Self::NoModel => ExitCode::PolicyRejected,
            Self::Approval(_) | Self::Terminal(_) | Self::Workspace(_) => ExitCode::InternalError,
        }
    }
}

impl From<ApprovalError> for ClaudeError {
    fn from(error: ApprovalError) -> Self {
        match error {
            ApprovalError::Policy(e) => Self::Policy(e),
            other => Self::Approval(other),
        }
    }
}

/// How the short form ended.
#[derive(Debug)]
pub struct ClaudeReport {
    pub outcome: RunOutcome,
    /// The branch, if the user asked for one.
    pub branch: Option<Result<RunBranch, BranchError>>,
}

impl ClaudeReport {
    /// The code of the run, or of the branch that could not be made.
    pub fn exit_code(&self) -> ExitCode {
        match &self.branch {
            Some(Err(e)) => e.exit_code(),
            _ => self.outcome.exit_code(),
        }
    }
}

/// Runs Claude Code on `request.task` and shows on `screen` how it goes and what came out.
pub fn claude(
    request: ClaudeRequest,
    runtime: &dyn SandboxRuntime,
    screen: &Arc<Screen>,
) -> Result<ClaudeReport, ClaudeError> {
    let terminal = request.secrets.terminal.clone();
    repository(&request.repo).map_err(|e| match e {
        WorkspaceError::Git { message, .. } => ClaudeError::NoRepository(message),
        other => other.into(),
    })?;
    // From here on it is this commit, whatever happens to `HEAD` in the meantime.
    let commit = resolve_base(&request.repo, "HEAD").map_err(|e| match e {
        WorkspaceError::UnknownBase { .. } => ClaudeError::NoCommit,
        other => other.into(),
    })?;
    let base = BaseCommit {
        repo: request.repo.clone(),
        rev: commit.as_str().to_owned(),
    };

    let key = match (ClaudeKey::find(&request.secrets), &terminal) {
        (Ok(key), _) => key,
        (Err(why), Some(terminal)) => ClaudeKey::ask(&request.secrets, terminal, &why)?,
        (Err(why), None) => return Err(ClaudeError::NoKey(why)),
    };
    let policy = PolicyRequest {
        profiles: vec![key.profile().to_owned()],
        approved: approved_policy(&base, &key, &request)?,
        ..PolicyRequest::default()
    };
    let effective = EffectivePolicy::resolve(&policy)?.limits_over(Limits::default());

    screen.say(&key.describe(&request.secrets));
    screen.say(&what_it_works_on(&request, commit.as_str())?);

    let mut secrets = request.secrets.clone();
    secrets.source_overrides = [(key.secret().to_owned(), key.source().clone())].into();
    let (outcome, elapsed) = Progress::show(screen, |progress| {
        let run_request = RunRequest {
            task: request.agent.recipe.command_for(&request.task),
            policy,
            events_dir: request.events_dir.clone(),
            kvm: request.kvm.clone(),
            secrets,
            state_dir: request.state_dir.clone(),
            // The policy's limits come on top.
            limits: own_limits(&effective),
            workspace: WorkspaceRequest {
                base,
                worktrees_dir: request.worktrees_dir.clone(),
            },
            hook_timeout: DEFAULT_HOOK_TIMEOUT,
            image: request.image.clone(),
            toolchains: request.toolchains.clone(),
            packages: None,
            agent: Some(AgentBundle {
                recipe: request.agent.recipe,
                fetcher: Arc::new(WatchedFetcher {
                    inner: Arc::clone(&request.agent.fetcher),
                    what: request.agent.recipe.to_string(),
                    progress: Arc::clone(progress),
                }),
            }),
        };
        let runtime = WatchedRuntime {
            inner: runtime,
            progress,
        };
        (run(run_request, &runtime), progress.elapsed())
    });
    for warning in &outcome.warnings {
        screen.say(warning);
    }
    let branch = result::review(&request, &outcome, effective.patch_bytes, elapsed, screen);
    Ok(ClaudeReport { outcome, branch })
}

/// The limits of the short form itself, for a run that has the limits `effective`. No silence ends it
/// before the wall-clock limit does.
fn own_limits(effective: &Limits) -> Limits {
    Limits {
        idle: effective.wall_clock.saturating_add(ABOVE_WALL_CLOCK),
        ..Limits::default()
    }
}

/// The project policy of `base` as it applies to this run, once the user said yes to it.
fn approved_policy(
    base: &BaseCommit,
    key: &ClaudeKey,
    request: &ClaudeRequest,
) -> Result<Option<ApprovedPolicy>, ClaudeError> {
    let Some(review) = PolicyReview::read(base, &request.state_dir)? else {
        return Ok(None);
    };
    // What cannot be used anyway is not worth a question.
    key::leave_keys_alone(review.policy())?;
    if request.secrets.keepassxc.is_none() {
        let from_there = |s: &&SecretEntry| matches!(s.source, SecretSource::Keepassxc { .. });
        if let Some(entry) = review.policy().secrets().iter().find(from_there) {
            let secret = entry.name.clone();
            return Err(ClaudeError::NeedsKeepassxc { secret });
        }
    }
    let ours = [key.profile().to_owned()];
    let effective = EffectivePolicy::build(&ours, Some(review.policy()))?;
    if !effective.secrets().iter().any(|s| s.name == key.secret()) {
        return Err(ClaudeError::NoModel);
    }
    let approved = match (review.approval(), &request.secrets.terminal) {
        (Approval::Given(approved), _) => *approved,
        (before, None) => {
            let changed = matches!(before, Approval::ForAnother);
            return Err(ClaudeError::ApprovalMissing { changed });
        }
        (before, Some(terminal)) => {
            // Without the file it is this command's own profile alone.
            let alone = EffectivePolicy::build(&ours, None)?.limits_over(Limits::default());
            let without = own_limits(&alone);
            terminal.show(&format!(
                "microbox: {}\nThe file {PROJECT_POLICY_FILE} in the last commit says what a run may \
                 do. It allows:\n\n{}\n",
                match before {
                    Approval::ForAnother =>
                        "The rules of this repository changed since you said yes to them.",
                    _ => "You have not used the rules of this repository on this machine yet.",
                },
                review.describe(terminal.columns(), &without)
            ))?;
            let in_short = format!("In short: {}.", review.summary(&without));
            let question = format!(
                "{}\nSay yes only if you trust who wrote this file.\n\
                 Use these rules, now and until they change? [y/N] ",
                wrapped("", &in_short, terminal.columns()).join("\n")
            );
            // The end of input, or a terminal that is gone, is no yes.
            let answer = terminal.ask(&question).unwrap_or_default();
            match answer.to_lowercase().as_str() {
                "y" | "yes" => review.approve()?,
                _ => return Err(ClaudeError::Declined),
            }
        }
    };
    // The kind of key chose the profile. The other one would ask for the other key.
    Ok(Some(approved.without_profiles(&KEY_PROFILES)))
}

/// Names the commit, and how much of what is in the folder is not in it.
fn what_it_works_on(request: &ClaudeRequest, commit: &str) -> Result<String, ClaudeError> {
    let short = commit.get(..12).unwrap_or(commit);
    let left_out = match uncommitted(&request.repo, &request.events_dir)? {
        0 => String::new(),
        n => format!(
            " LEFT OUT: {n} change(s) that are not committed. `git status` shows them; commit \
             what Claude Code shall see."
        ),
    };
    Ok(format!(
        "Claude Code gets a copy of commit {short} (HEAD).{left_out}"
    ))
}

/// `git status` reads a file that looks changed through its clean filter. Takes away each filter
/// that a config of the repository defines, so that none of them is started (#152). Those of the
/// user's own and the system's config stay.
fn without_repository_filters(command: &mut Command, repo: &Path) -> Result<(), WorkspaceError> {
    let out = git(
        repo,
        &[
            "config",
            "-z",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process|required)$",
        ],
    )?;
    // 1: there is none.
    if out.status.code() == Some(1) {
        return Ok(());
    }
    // `<scope>` NUL `<key>` NUL, for each.
    let listed = out.stdout.clone();
    check(out, "config --get-regexp")?;
    let fields: Vec<&[u8]> = listed.split(|&b| b == 0).collect();
    let mut count = 0;
    for setting in fields.as_chunks::<2>().0 {
        let [scope, key] = *setting;
        if scope != b"local" && scope != b"worktree" {
            continue;
        }
        let value = if key.ends_with(b".required") {
            "false"
        } else {
            ""
        };
        // In the environment, not with `-c`, which could not take a name with a `=`.
        command
            .env(format!("GIT_CONFIG_KEY_{count}"), OsStr::from_bytes(key))
            .env(format!("GIT_CONFIG_VALUE_{count}"), value);
        count += 1;
    }
    command.env("GIT_CONFIG_COUNT", count.to_string());
    Ok(())
}

/// How many entries `git status` has: changed, staged, deleted and new files that are not ignored.
/// The directories that runs write their results to do not count: this run's, and the default one
/// of runs from other folders of the repository.
fn uncommitted(repo: &Path, events_dir: &Path) -> Result<usize, WorkspaceError> {
    let top = git(repo, &["rev-parse", "--show-toplevel"])?;
    if !top.status.success() {
        // A bare repository has no files outside of its commits.
        return Ok(0);
    }
    let top = top.stdout.strip_suffix(b"\n").unwrap_or(&top.stdout);
    let top = Path::new(OsStr::from_bytes(top));
    let results = events_dir.canonicalize().ok();
    let mut git = git_command(repo);
    without_repository_filters(&mut git, repo)?;
    let status = git
        // Looking must not write to the index.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain=v1", "-z", "--no-renames"])
        // Git does not start itself in a submodule, with that one's config.
        .args(["--untracked-files=normal", "--ignore-submodules=dirty"])
        .stdin(Stdio::null())
        .output()
        .map_err(io_err("run git"))?;
    let listed = status.stdout.clone();
    check(status, "status")?;
    let is_results = |entry: &[u8]| {
        // Two letters for the state, a space, and the path, which ends with `/` for a directory.
        let path = Path::new(OsStr::from_bytes(entry.get(3..).unwrap_or_default()));
        let new_directory = entry.starts_with(b"??") && entry.ends_with(b"/");
        Some(top.join(path)) == results
            || (new_directory && path.file_name() == Some(OsStr::new(DEFAULT_EVENTS_DIR)))
    };
    let entries = listed.split(|&b| b == 0).filter(|entry| !entry.is_empty());
    Ok(entries.filter(|entry| !is_results(entry)).count())
}

//! The workspace: a clean worktree of the base commit, streamed into the box as a tar archive
//! (ADR-0009, INV-30), and the trusted path that applies a validated patch in a separate clean
//! checkout with hooks disabled (INV-33).
//!
//! Git is driven through its CLI (no git library in the TCB). Every invocation disables hooks
//! and fsmonitor and ignores environment variables that would redirect git to another
//! repository.
//!
//! `git worktree` commands in one repository can collide, so runs take turns with them (see
//! [`Turn`]). Only the bookkeeping in `.git/worktrees` is done in turn; files are
//! checked out and deleted outside the lock.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use crate::patch::ValidatedPatch;
use crate::shared_lock::lock_within;
use crate::tar::{BLOCK, Entry, EntryKind, header_for, padding};

/// A failure while preparing, archiving, removing or applying to a checkout.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("base `{base}` is not a commit in {repo}")]
    UnknownBase { repo: PathBuf, base: String },
    #[error("{0} already exists")]
    TargetExists(PathBuf),
    #[error("git {action} failed: {message}")]
    Git {
        action: &'static str,
        message: String,
    },
    #[error("the repository's references are in a format this build does not know: {0}")]
    UnknownRefFormat(String),
    #[error("the repository's `core.sharedRepository` has a value this build does not know: {0}")]
    UnknownSharing(String),
    #[error("{action}: {source}")]
    Io {
        action: &'static str,
        #[source]
        source: io::Error,
    },
}

pub(crate) fn io_err(action: &'static str) -> impl FnOnce(io::Error) -> WorkspaceError {
    move |source| WorkspaceError::Io { action, source }
}

/// The resolved base commit (full object id) a run starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitId(String);

impl CommitId {
    /// `s` as a full object id (SHA-1 or SHA-256), as git writes it.
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (matches!(s.len(), 40 | 64) && s.bytes().all(hex)).then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A clean worktree of the base commit on the host. Removed by [`Workspace::remove`], or on
/// drop as a fallback.
#[derive(Debug)]
pub struct Workspace {
    repo: PathBuf,
    path: PathBuf,
    base: CommitId,
    removed: bool,
}

impl Workspace {
    /// Resolves `base` in `repo` and checks it out as a new detached worktree at `path`, which
    /// must not exist. Only tracked files of the commit end up there.
    pub fn create(repo: &Path, base: &str, path: &Path) -> Result<Self, WorkspaceError> {
        let base = resolve_base(repo, base)?;
        add_worktree(repo, &base, path)?;
        Ok(Self {
            repo: repo.to_path_buf(),
            path: path.to_path_buf(),
            base,
            removed: false,
        })
    }

    pub fn base(&self) -> &CommitId {
        &self.base
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The repository of this worktree, see [`repository`].
    pub(crate) fn repository(&self) -> Result<PathBuf, WorkspaceError> {
        repository(&self.repo)
    }

    /// The directories the repository's files belong to, without links in their paths. The worktree
    /// has another name, but what a file is can depend on these (INV-24). There are two: the one of
    /// the checkout the repository is named by, which may be a linked worktree, and the one of the
    /// git directory that all worktrees share. In an ordinary repository both are the same.
    pub(crate) fn repo_roots(&self) -> Result<[PathBuf; 2], WorkspaceError> {
        Ok([
            files_root(&self.repo)?,
            files_root(&common_dir(&self.repo)?)?,
        ])
    }

    /// A tar stream of the worktree without its `.git` link: regular files, directories and
    /// symlinks, owned by 0:0 with mtime 0, so no host user names or times reach the box.
    pub fn archive(&self) -> Result<WorkspaceArchive, WorkspaceError> {
        let mut entries = Vec::new();
        collect_entries(&self.path, Path::new(""), &mut entries)?;
        Ok(WorkspaceArchive {
            root: self.path.clone(),
            entries: entries.into(),
            buf: Vec::new(),
            pos: 0,
            file: None,
            finished: false,
        })
    }

    /// Removes the worktree directory and unregisters it from the repository.
    pub fn remove(mut self) -> Result<(), WorkspaceError> {
        self.removed = true;
        remove_worktree(&self.repo, &self.path)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if !self.removed {
            let _ = remove_worktree(&self.repo, &self.path);
        }
    }
}

/// Where the CLI keeps worktrees and clean checkouts: a directory of the user's own in the
/// temporary directory, which users of one host may share.
pub fn default_worktrees_dir() -> PathBuf {
    let user = rustix::process::geteuid().as_raw();
    std::env::temp_dir().join(format!("microbox-worktrees-{user}"))
}

/// Creates the worktrees directory, or takes the one that is there, for this user alone. One
/// that somebody else made is not used: what lies in it is read, written and deleted.
pub(crate) fn own_worktrees_dir(dir: &Path) -> io::Result<()> {
    own_dir(dir, rustix::process::geteuid().as_raw())
}

fn own_dir(dir: &Path, user: u32) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Not followed: a link could lead anywhere, and its owner could change where.
    let found = dir.symlink_metadata()?;
    if !found.is_dir() || found.uid() != user {
        return Err(io::Error::other(format!(
            "{} is not a directory of your own",
            dir.display()
        )));
    }
    if found.mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The lock file a run holds while its worktree `<worktrees_dir>/<run_id>` exists.
pub(crate) fn worktree_lock(worktrees_dir: &Path, run_id: &str) -> PathBuf {
    worktrees_dir.join(format!("{run_id}.lock"))
}

/// Removes the worktrees of runs that ended without removing them (a killed CLI): every
/// `<worktrees_dir>/<run_id>` whose lock no live run holds, and lock files without a worktree.
/// Entries not named like a run id are never touched. The removed worktrees are unregistered
/// from `repo`; a leftover of another repository is removed from disk and stays registered
/// there until git prunes it. Returns the removed worktree paths.
pub(crate) fn remove_abandoned_worktrees(
    worktrees_dir: &Path,
    repo: &Path,
) -> Result<Vec<PathBuf>, WorkspaceError> {
    let entries = match std::fs::read_dir(worktrees_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err("read the worktrees directory")(e)),
    };
    let mut run_ids = std::collections::BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(io_err("read the worktrees directory"))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let id = name.strip_suffix(".lock").unwrap_or(name);
        if crate::events::RunId::is_well_formed(id) {
            run_ids.insert(id.to_owned());
        }
    }
    let mut removed = Vec::new();
    for id in run_ids {
        let Some(lock) =
            crate::owner_lock::OwnerLock::claim_abandoned(&worktree_lock(worktrees_dir, &id))
                .map_err(io_err("claim a leftover worktree"))?
        else {
            continue;
        };
        let path = worktrees_dir.join(&id);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                remove_worktree(repo, &path)?;
                removed.push(path);
            }
            // Never follow anything else; git is not asked about it either.
            Ok(_) => {
                std::fs::remove_file(&path).map_err(io_err("remove a leftover entry"))?;
                removed.push(path);
            }
            // The run was killed after it deleted the directory: its entry may be left.
            Err(e) if e.kind() == io::ErrorKind::NotFound => remove_worktree(repo, &path)?,
            Err(_) => {}
        }
        lock.release().map_err(io_err("remove a leftover lock"))?;
    }
    Ok(removed)
}

/// Applies `patch` in a new clean checkout of `base` at `dest` (which must not exist), with git
/// hooks disabled, and stages the result for review. Never touches the directory the box saw.
/// On failure nothing is left at `dest`.
pub fn apply_in_clean_checkout(
    repo: &Path,
    base: &CommitId,
    patch: &ValidatedPatch,
    dest: &Path,
) -> Result<(), WorkspaceError> {
    add_worktree(repo, base, dest)?;
    if patch.is_empty() {
        return Ok(());
    }
    let mut apply = git_command(dest);
    apply.args(["apply", "--index", "--whitespace=nowarn", "-"]);
    let applied = output_with_stdin(apply, patch.as_bytes()).and_then(|out| check(out, "apply"));
    if let Err(e) = applied {
        let _ = remove_worktree(repo, dest);
        return Err(e);
    }
    Ok(())
}

/// The commit that the revision `base` names.
pub(crate) fn resolve_base(repo: &Path, base: &str) -> Result<CommitId, WorkspaceError> {
    let unknown = || WorkspaceError::UnknownBase {
        repo: repo.to_path_buf(),
        base: base.to_owned(),
    };
    if base.is_empty() || base.starts_with('-') {
        return Err(unknown());
    }
    let spec = format!("{base}^{{commit}}");
    let out = git(
        repo,
        &[
            OsStr::new("rev-parse"),
            OsStr::new("--verify"),
            OsStr::new("--quiet"),
            OsStr::new("--end-of-options"),
            OsStr::new(&spec),
        ],
    )?;
    if !out.status.success() {
        return Err(unknown());
    }
    CommitId::parse(String::from_utf8_lossy(&out.stdout).trim()).ok_or_else(unknown)
}

fn add_worktree(repo: &Path, base: &CommitId, path: &Path) -> Result<(), WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        return Err(WorkspaceError::TargetExists(path.to_path_buf()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err("create worktree parent"))?;
    }
    {
        let common_dir = common_dir(repo)?;
        let turn = Turn::wait_for(&common_dir);
        if turn.has_lock() {
            remove_half_written_entries(&common_dir.join("worktrees"));
        }
        let out = git(
            repo,
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--no-checkout"),
                OsStr::new("--detach"),
                OsStr::new("--quiet"),
                path.as_os_str(),
                OsStr::new(base.as_str()),
            ],
        )?;
        turn.check(out, "worktree add")?;
    }
    // What `git worktree add` runs itself without `--no-checkout`. It can take long in a large
    // repository and touches only this worktree, so other runs need not wait for it.
    let checked_out = git(
        path,
        &[
            // Named, not discovered: git must never reset a repository further up.
            "--git-dir=.git",
            "--work-tree=.",
            "reset",
            "--hard",
            "--quiet",
            "--no-recurse-submodules",
        ],
    )
    .and_then(|out| check(out, "worktree checkout"));
    if checked_out.is_err() {
        let _ = remove_worktree(repo, path);
    }
    checked_out
}

/// Deletes the worktree directory, then lets git unregister it, and it alone. Never `prune`:
/// that unregisters every worktree git cannot see, such as one in another user's closed
/// directory (#157).
fn remove_worktree(repo: &Path, path: &Path) -> Result<(), WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        std::fs::remove_dir_all(path).map_err(io_err("remove worktree directory"))?;
    }
    let common_dir = common_dir(repo)?;
    let turn = Turn::wait_for(&common_dir);
    // Git can neither list nor remove any worktree beside such an entry.
    if turn.has_lock() {
        remove_half_written_entries(&common_dir.join("worktrees"));
    }
    // Twice `--force`: a `git worktree add` that was killed leaves its entry locked.
    let out = git(
        repo,
        &[
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            OsStr::new("--force"),
            path.as_os_str(),
        ],
    )?;
    // Git also fails on a worktree that this repository does not know: nothing to do then. Nor
    // when it cannot read its worktrees at all: the directory is gone, which is what counts.
    if out.status.success() || !is_registered(repo, path).unwrap_or(false) {
        return Ok(());
    }
    turn.check(out, "worktree remove")
}

/// Whether `repo` still lists a worktree at `path`, whose last part names one worktree only.
fn is_registered(repo: &Path, path: &Path) -> Result<bool, WorkspaceError> {
    let out = git(repo, &["worktree", "list", "--porcelain"])?;
    let listed = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|listed| Path::new(listed).file_name() == path.file_name());
    check(out, "worktree list")?;
    Ok(listed)
}

/// The lock file in the repository's git directory. It stays there: removing it would let two
/// runs lock two different files.
const WORKTREES_LOCK: &str = "microbox-worktrees.lock";

/// How long a run waits for its turn. A turn takes milliseconds, so whoever needs longer hangs.
const WORKTREES_LOCK_WAIT: Duration = Duration::from_secs(10);

/// One run's turn at the `git worktree` commands of a repository. Other runs, in this or
/// another process, wait until it is dropped.
///
/// Without turns, `add` fails on an entry of `.git/worktrees` that another `add` has half
/// written, and on the directory itself when another run's last entry, and the directory with
/// it, is deleted at that moment.
///
/// The lock only prevents such collisions, so it never costs a run its result: a run that
/// cannot get it goes on without it, and at worst git reports a collision. The kernel drops the
/// lock when its holder dies. Git itself does not know the lock and never waits for it.
struct Turn {
    /// The locked file, or why this run goes on without the lock.
    lock: Result<File, String>,
}

impl Turn {
    /// Waits at most [`WORKTREES_LOCK_WAIT`] for the lock of the repository with `common_dir`.
    fn wait_for(common_dir: &Path) -> Self {
        let path = common_dir.join(WORKTREES_LOCK);
        Self {
            lock: lock_within(&path, WORKTREES_LOCK_WAIT)
                .map_err(|e| format!("without the lock {}: {e}", path.display())),
        }
    }

    fn has_lock(&self) -> bool {
        self.lock.is_ok()
    }

    /// Like [`check`]; the error also says if this run had to go on without the lock.
    fn check(&self, out: Output, action: &'static str) -> Result<(), WorkspaceError> {
        check(out, action).map_err(|e| match (e, &self.lock) {
            (WorkspaceError::Git { action, message }, Err(reason)) => WorkspaceError::Git {
                action,
                message: format!("{message} ({reason})"),
            },
            (e, _) => e,
        })
    }
}

/// The directory whose files are tracked by the repository at `path`, a checkout or a git
/// directory, without links in its path.
fn files_root(path: &Path) -> Result<PathBuf, WorkspaceError> {
    let out = git(path, &["rev-parse", "--show-toplevel"])?;
    if out.status.success() {
        let root = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        return Ok(PathBuf::from(OsStr::from_bytes(root)));
    }
    // A git directory that does not record its checkout, as a submodule's does: that is the
    // directory around `.git`. A bare repository has none and stands for itself.
    let mut root = path
        .canonicalize()
        .map_err(io_err("resolve the repository's path"))?;
    if root.ends_with(".git") {
        root.pop();
    }
    Ok(root)
}

/// The git directory all worktrees of `repo` share.
fn common_dir(repo: &Path) -> Result<PathBuf, WorkspaceError> {
    let out = git(repo, &["rev-parse", "--git-common-dir"])?;
    let path = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
    // Relative to `repo`, or absolute.
    let path = repo.join(OsStr::from_bytes(path));
    check(out, "rev-parse --git-common-dir")?;
    Ok(path)
}

/// What tells the repository of the checkout `repo` from others: the git directory all its
/// worktrees share, without links in its path.
pub(crate) fn repository(repo: &Path) -> Result<PathBuf, WorkspaceError> {
    common_dir(repo)?
        .canonicalize()
        .map_err(io_err("resolve the repository's path"))
}

/// Removes the entries of runs that were killed together with their `git worktree add` before
/// it had filled `commondir`. Every later `add` would fail on such an entry, and `prune` keeps
/// it, because git marks an unfinished entry as locked. Call with the lock held, so that the
/// entry of a live run is never half written. Entries not named like a run id are not ours and
/// stay. An entry that cannot be removed stays too; `add` then names it in its error.
fn remove_half_written_entries(entries: &Path) {
    let Ok(entries) = std::fs::read_dir(entries) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(crate::events::RunId::is_well_formed);
        let half_written =
            || std::fs::metadata(entry.path().join("commondir")).is_ok_and(|file| file.len() == 0);
        if ours && half_written() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Variables that would point git at another repository, index or object store.
const REDIRECTING_ENV: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

pub(crate) fn git_command(dir: &Path) -> Command {
    // No inherited environment: a secret in the CLI's environment never reaches git.
    let mut cmd = crate::child_env::command("git");
    cmd.arg("-C").arg(dir).args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ]);
    for var in REDIRECTING_ENV {
        cmd.env_remove(var);
    }
    cmd
}

pub(crate) fn git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> Result<Output, WorkspaceError> {
    git_command(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(io_err("run git"))
}

/// Runs `git`, a command from [`git_command`], with `input` on its stdin.
pub(crate) fn output_with_stdin(mut git: Command, input: &[u8]) -> Result<Output, WorkspaceError> {
    let mut child = git
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io_err("run git"))?;
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(input),
        None => Ok(()),
    };
    let out = child.wait_with_output().map_err(io_err("run git"))?;
    written.map_err(io_err("write to git"))?;
    Ok(out)
}

pub(crate) fn check(out: Output, action: &'static str) -> Result<(), WorkspaceError> {
    if out.status.success() {
        Ok(())
    } else {
        Err(WorkspaceError::Git {
            action,
            message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// Walks `root/rel` without following symlinks, sorted for a reproducible archive. Skips the
/// worktree's top-level `.git` link.
fn collect_entries(root: &Path, rel: &Path, out: &mut Vec<Entry>) -> Result<(), WorkspaceError> {
    let mut children: Vec<_> = std::fs::read_dir(root.join(rel))
        .map_err(io_err("read workspace"))?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<_, _>>()
        .map_err(io_err("read workspace"))?;
    children.sort();
    for name in children {
        if rel.as_os_str().is_empty() && name == ".git" {
            continue;
        }
        let child = rel.join(&name);
        let meta = root
            .join(&child)
            .symlink_metadata()
            .map_err(io_err("read workspace"))?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            let target = std::fs::read_link(root.join(&child)).map_err(io_err("read symlink"))?;
            out.push(Entry {
                rel: child,
                kind: EntryKind::Symlink(target.as_os_str().as_bytes().to_vec()),
            });
        } else if ft.is_dir() {
            out.push(Entry {
                rel: child.clone(),
                kind: EntryKind::Dir,
            });
            collect_entries(root, &child, out)?;
        } else if ft.is_file() {
            out.push(Entry {
                rel: child,
                kind: EntryKind::File {
                    size: meta.len(),
                    executable: meta.permissions().mode() & 0o111 != 0,
                },
            });
        }
        // A clean checkout holds nothing else; anything else is not copied.
    }
    Ok(())
}

/// The workspace as a lazily produced POSIX (ustar + pax) tar stream. File contents are read
/// while the stream is consumed, so memory use does not grow with the repository.
pub struct WorkspaceArchive {
    root: PathBuf,
    entries: VecDeque<Entry>,
    buf: Vec<u8>,
    pos: usize,
    file: Option<OpenFile>,
    finished: bool,
}

/// The file whose contents are being streamed, and how much of it is still due.
struct OpenFile {
    file: File,
    remaining: u64,
    padding: usize,
}

impl std::fmt::Debug for WorkspaceArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceArchive")
            .field("root", &self.root)
            .field("remaining_entries", &self.entries.len())
            .finish()
    }
}

impl WorkspaceArchive {
    fn set_buf(&mut self, bytes: Vec<u8>) {
        self.buf = bytes;
        self.pos = 0;
    }
}

impl Read for WorkspaceArchive {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if let Some(open) = &mut self.file {
                if open.remaining > 0 {
                    let want = usize::try_from(open.remaining)
                        .unwrap_or(usize::MAX)
                        .min(out.len());
                    let n = open.file.read(&mut out[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "workspace file shrank while archiving",
                        ));
                    }
                    open.remaining -= n as u64;
                    return Ok(n);
                }
                let padding = open.padding;
                self.file = None;
                self.set_buf(vec![0; padding]);
                continue;
            }
            let Some(entry) = self.entries.pop_front() else {
                if self.finished {
                    return Ok(0);
                }
                self.finished = true;
                self.set_buf(vec![0; 2 * BLOCK]);
                continue;
            };
            if let EntryKind::File { size, .. } = entry.kind {
                self.file = Some(OpenFile {
                    file: File::open(self.root.join(&entry.rel))?,
                    remaining: size,
                    padding: padding(size),
                });
            }
            self.set_buf(header_for(&entry)?);
        }
    }
}

#[cfg(test)]
mod worktrees_dir_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// A test cannot give a directory away, so it asks as another user.
    #[test]
    fn a_directory_of_another_user_is_refused() {
        let dir = std::env::temp_dir();
        let dir = dir.join(format!(
            "microbox-own-dir-{}",
            crate::RunId::generate().as_str()
        ));
        let me = rustix::process::geteuid().as_raw();
        own_dir(&dir, me).unwrap();

        let refused = own_dir(&dir, me + 1);

        std::fs::remove_dir(&dir).unwrap();
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("not a directory of your own"), "{error}");
    }
}

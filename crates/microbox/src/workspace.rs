//! The workspace: the files of the base commit in a directory of their own, streamed into the box
//! as a tar archive (ADR-0009, INV-30), and the trusted path that applies a validated patch in a
//! separate clean checkout (INV-33).
//!
//! Git is driven through its CLI (no git library in the TCB). Every invocation disables hooks
//! and fsmonitor and ignores environment variables that would redirect git to another
//! repository. Git checks files out only in a git directory made here, which borrows the
//! repository's objects and has none of its config: what a config names (filters, hooks) is
//! never started, and nothing is registered in the repository.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::clean_checkout::{init_own, without_config};
use crate::patch::ValidatedPatch;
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

/// A filter that the base commit's `.gitattributes` switch on, and that was not run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Filtered {
    /// Their names, such as `lfs`, sorted.
    pub(crate) filters: Vec<String>,
    /// The files they are switched on for, sorted.
    pub(crate) paths: Vec<String>,
}

/// A clean checkout of the base commit on the host. Removed by [`Workspace::remove`], or on
/// drop as a fallback.
#[derive(Debug)]
pub struct Workspace {
    repo: PathBuf,
    path: PathBuf,
    base: CommitId,
    removed: bool,
}

impl Workspace {
    /// Resolves `base` in `repo` and checks it out at `path`, which must not exist. Only tracked
    /// files of the commit end up there, as git stores them and the commit's `.gitattributes`
    /// shape their line ends: no filter of any git config runs.
    pub fn create(repo: &Path, base: &str, path: &Path) -> Result<Self, WorkspaceError> {
        let base = resolve_base(repo, base)?;
        check_out(repo, &base, path)?;
        Ok(Self {
            repo: repo.to_path_buf(),
            path: path.to_path_buf(),
            base,
            removed: false,
        })
    }

    /// The files that would go through a filter in a checkout of the user's own. Their content
    /// here is what git stores, such as the pointer file of Git LFS.
    pub(crate) fn filtered(&self) -> Result<Filtered, WorkspaceError> {
        let listed = own_git(&self.path)
            // `-t` marks with `S` what a sparse checkout left out.
            .args(["ls-files", "-z", "-t"])
            .stdin(Stdio::null())
            .output()
            .map_err(io_err("run git"))?;
        let mut attributes = own_git(&self.path);
        attributes.args(["check-attr", "--cached", "--stdin", "-z", "filter"]);
        let mut paths = Vec::new();
        // `<tag> <path>` NUL, for each file.
        for entry in listed.stdout.split_inclusive(|&b| b == 0) {
            if !entry.starts_with(b"S ") {
                paths.extend_from_slice(entry.get(2..).unwrap_or_default());
            }
        }
        check(listed, "ls-files")?;
        let out = output_with_stdin(attributes, &paths)?;
        // `<path>` NUL `filter` NUL `<value>` NUL, for each path.
        let fields: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
        let mut filtered = Filtered::default();
        for file in fields.as_chunks::<3>().0 {
            let value = String::from_utf8_lossy(file[2]);
            if !matches!(&*value, "unspecified" | "set" | "unset") {
                filtered.filters.push(value.into_owned());
                filtered
                    .paths
                    .push(String::from_utf8_lossy(file[0]).into_owned());
            }
        }
        check(out, "check-attr")?;
        filtered.filters.sort();
        filtered.filters.dedup();
        Ok(filtered)
    }

    pub fn base(&self) -> &CommitId {
        &self.base
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The repository of this checkout, see [`repository`].
    pub(crate) fn repository(&self) -> Result<PathBuf, WorkspaceError> {
        repository(&self.repo)
    }

    /// The directories the repository's files belong to, without links in their paths. The checkout
    /// has another name, but what a file is can depend on these (INV-24). There are two: the one of
    /// the checkout the repository is named by, which may be a linked worktree, and the one of the
    /// git directory that all worktrees share. In an ordinary repository both are the same.
    pub(crate) fn repo_roots(&self) -> Result<[PathBuf; 2], WorkspaceError> {
        Ok([
            files_root(&self.repo)?,
            files_root(&common_dir(&self.repo)?)?,
        ])
    }

    /// A tar stream of the checkout without its `.git`: regular files, directories and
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

    /// Removes the checkout.
    pub fn remove(mut self) -> Result<(), WorkspaceError> {
        self.removed = true;
        remove_checkout(&self.path)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if !self.removed {
            let _ = remove_checkout(&self.path);
        }
    }
}

/// The lock file a run holds while its checkout `<worktrees_dir>/<run_id>` exists.
pub(crate) fn worktree_lock(worktrees_dir: &Path, run_id: &str) -> PathBuf {
    worktrees_dir.join(format!("{run_id}.lock"))
}

/// Removes the checkouts of runs that ended without removing them (a killed CLI): every
/// `<worktrees_dir>/<run_id>` whose lock no live run holds, and lock files without a checkout.
/// Entries not named like a run id are never touched. Returns the removed paths.
pub(crate) fn remove_abandoned_worktrees(
    worktrees_dir: &Path,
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
                .map_err(io_err("claim a leftover checkout"))?
        else {
            continue;
        };
        let path = worktrees_dir.join(&id);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                remove_checkout(&path)?;
                removed.push(path);
            }
            // Never follow anything else; git is not asked about it either.
            Ok(_) => {
                std::fs::remove_file(&path).map_err(io_err("remove a leftover entry"))?;
                removed.push(path);
            }
            Err(_) => {}
        }
        lock.release().map_err(io_err("remove a leftover lock"))?;
    }
    Ok(removed)
}

/// Applies `patch` in a new clean checkout of `base` at `dest` (which must not exist) and stages
/// the result for review. Never touches the directory the box saw, and starts nothing that the
/// repository's config names. `dest` is a git directory of its own that borrows the repository's
/// objects, not a worktree of it. On failure nothing is left at `dest`.
pub fn apply_in_clean_checkout(
    repo: &Path,
    base: &CommitId,
    patch: &ValidatedPatch,
    dest: &Path,
) -> Result<(), WorkspaceError> {
    check_out(repo, base, dest)?;
    if patch.is_empty() {
        return Ok(());
    }
    let mut apply = own_git(dest);
    apply.args(["apply", "--index", "--whitespace=nowarn", "-"]);
    let applied = output_with_stdin(apply, patch.as_bytes()).and_then(|out| check(out, "apply"));
    if let Err(e) = applied {
        let _ = remove_checkout(dest);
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

/// Git in a checkout that [`check_out`] made. Both directories are named, so that git never
/// looks for another repository further up, and no config but its own counts.
fn own_git(path: &Path) -> Command {
    let mut git = git_command(path);
    without_config(&mut git);
    git.args(["--git-dir=.git", "--work-tree=."]);
    git
}

/// Makes `path`, which must not exist, a repository of its own that borrows the objects of `repo`
/// and checks `base` out there. What git writes in it stays in it.
fn check_out(repo: &Path, base: &CommitId, path: &Path) -> Result<(), WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        return Err(WorkspaceError::TargetExists(path.to_path_buf()));
    }
    let objects = repository(repo)?.join("objects");
    let sparse = SparseCheckout::of(repo)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err("create the checkout's parent"))?;
    }
    std::fs::create_dir(path).map_err(io_err("create the checkout"))?;
    let filled = fill(&objects, sparse.as_ref(), base, path);
    if filled.is_err() {
        let _ = remove_checkout(path);
    }
    filled
}

/// The steps of [`check_out`] that are undone when one fails.
fn fill(
    objects: &Path,
    sparse: Option<&SparseCheckout>,
    base: &CommitId,
    path: &Path,
) -> Result<(), WorkspaceError> {
    init_own(path, base, &[])?;
    let info = path.join(".git/objects/info");
    let mut alternates = objects.as_os_str().as_bytes().to_vec();
    // A line of that file is one path.
    if alternates.contains(&b'\n') {
        return Err(WorkspaceError::Git {
            action: "checkout",
            message: "the repository's path has a line break".to_owned(),
        });
    }
    alternates.push(b'\n');
    std::fs::create_dir_all(&info)
        .and_then(|()| std::fs::write(info.join("alternates"), alternates))
        .map_err(io_err("borrow the repository's objects"))?;
    let run = |args: &[&str], action| {
        let out = own_git(path)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(io_err("run git"))?;
        check(out, action)
    };
    if let Some(sparse) = sparse {
        let info = path.join(".git/info");
        std::fs::create_dir_all(&info)
            .and_then(|()| std::fs::write(info.join("sparse-checkout"), &sparse.patterns))
            .map_err(io_err("take over the sparse checkout"))?;
        run(&["config", "core.sparseCheckout", "true"], "config")?;
        let cone = if sparse.cone { "true" } else { "false" };
        run(&["config", "core.sparseCheckoutCone", cone], "config")?;
    }
    run(
        &["update-ref", "--no-deref", "HEAD", base.as_str()],
        "update-ref",
    )?;
    run(
        &["reset", "--hard", "--quiet", "--no-recurse-submodules"],
        "checkout",
    )
}

/// Which files the user's checkout has, when it does not have all of them. Patterns name no
/// program, so they are taken over: the box gets no file that the checkout leaves out.
struct SparseCheckout {
    patterns: Vec<u8>,
    cone: bool,
}

impl SparseCheckout {
    fn of(repo: &Path) -> Result<Option<Self>, WorkspaceError> {
        let on = |name| {
            let out = git(repo, &["config", "--type=bool", "--get", name])?;
            Ok::<_, WorkspaceError>(out.stdout.starts_with(b"true"))
        };
        if !on("core.sparseCheckout")? {
            return Ok(None);
        }
        let out = git(repo, &["rev-parse", "--git-path", "info/sparse-checkout"])?;
        let file = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        // Relative to `repo`, or absolute.
        let file = repo.join(OsStr::from_bytes(file));
        check(out, "rev-parse --git-path")?;
        match std::fs::read(file) {
            Ok(patterns) => Ok(Some(Self {
                patterns,
                cone: on("core.sparseCheckoutCone")?,
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err("read the sparse checkout")(e)),
        }
    }
}

/// Removes a checkout. Its links are removed, not what they lead to.
fn remove_checkout(path: &Path) -> Result<(), WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        std::fs::remove_dir_all(path).map_err(io_err("remove the checkout"))?;
    }
    Ok(())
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

/// A partial clone fetches a missing object by itself, with a program that its config can name.
/// No git here may reach anything: since git 2.45 it does not try, and no version may use any
/// protocol.
pub(crate) fn no_transport(git: &mut Command) {
    git.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
}

pub(crate) fn git_command(dir: &Path) -> Command {
    // No inherited environment: a secret in the CLI's environment never reaches git.
    let mut cmd = crate::child_env::command("git");
    cmd.arg("-C").arg(dir).args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ]);
    no_transport(&mut cmd);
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
    let stdin = child.stdin.take();
    // Written while the output is read: git answers before it has read everything, and with
    // enough of both, each side would wait for the other to take from a full pipe.
    let (written, out) = std::thread::scope(|threads| {
        let writing = threads.spawn(move || match stdin {
            Some(mut stdin) => stdin.write_all(input),
            None => Ok(()),
        });
        let out = child.wait_with_output();
        let written = writing
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("writing to git panicked")));
        (written, out)
    });
    let out = out.map_err(io_err("run git"))?;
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
/// checkout's top-level `.git`.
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

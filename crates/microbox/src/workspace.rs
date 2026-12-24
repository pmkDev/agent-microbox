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
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use crate::patch::ValidatedPatch;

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
    #[error("{action}: {source}")]
    Io {
        action: &'static str,
        #[source]
        source: io::Error,
    },
}

fn io_err(action: &'static str) -> impl FnOnce(io::Error) -> WorkspaceError {
    move |source| WorkspaceError::Io { action, source }
}

/// The resolved base commit (full object id) a run starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitId(String);

impl CommitId {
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
    let applied = git_with_stdin(
        dest,
        &["apply", "--index", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )
    .and_then(|out| check(out, "apply"));
    if let Err(e) = applied {
        let _ = remove_worktree(repo, dest);
        return Err(e);
    }
    Ok(())
}

fn resolve_base(repo: &Path, base: &str) -> Result<CommitId, WorkspaceError> {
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
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if id.len() < 40 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unknown());
    }
    Ok(CommitId(id))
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

/// Deletes the worktree directory, then lets git unregister what is gone.
fn remove_worktree(repo: &Path, path: &Path) -> Result<(), WorkspaceError> {
    if path.symlink_metadata().is_ok() {
        std::fs::remove_dir_all(path).map_err(io_err("remove worktree directory"))?;
    }
    let turn = Turn::wait_for(&common_dir(repo)?);
    git(repo, &["worktree", "prune"]).and_then(|out| turn.check(out, "worktree prune"))
}

/// The lock file in the repository's git directory. It stays there: removing it would let two
/// runs lock two different files.
const WORKTREES_LOCK: &str = "microbox-worktrees.lock";

/// How long a run waits for its turn. A turn takes milliseconds, so whoever needs longer hangs.
const WORKTREES_LOCK_WAIT: Duration = Duration::from_secs(10);

/// How often a waiting run tries again.
const WORKTREES_LOCK_TICK: Duration = Duration::from_millis(10);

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

fn lock_within(path: &Path, wait: Duration) -> io::Result<File> {
    let file = open_lock_file(path)?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(WORKTREES_LOCK_TICK);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("another run still holds it after {} s", wait.as_secs()),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Creates the lock file, or opens the one that is there. Opens nothing but a regular file: a
/// FIFO would block, and a symlink leads elsewhere.
fn open_lock_file(path: &Path) -> io::Result<File> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        created => return created,
    }
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    // Another user's file may be read-only for this one, which is enough for a lock on a local
    // file system. NFS wants it writable, so that comes first.
    OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| File::open(path))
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

fn git_command(dir: &Path) -> Command {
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

fn git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> Result<Output, WorkspaceError> {
    git_command(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(io_err("run git"))
}

fn git_with_stdin(dir: &Path, args: &[&str], input: &[u8]) -> Result<Output, WorkspaceError> {
    let mut child = git_command(dir)
        .args(args)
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

fn check(out: Output, action: &'static str) -> Result<(), WorkspaceError> {
    if out.status.success() {
        Ok(())
    } else {
        Err(WorkspaceError::Git {
            action,
            message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

enum EntryKind {
    Dir,
    File { size: u64, executable: bool },
    Symlink(Vec<u8>),
}

struct Entry {
    rel: PathBuf,
    kind: EntryKind,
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

const BLOCK: usize = 512;
/// Largest value of an 11-digit octal size field; bigger sizes go into a pax record.
const MAX_USTAR_SIZE: u64 = 0o77_777_777_777;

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

fn padding(size: u64) -> usize {
    let rem = (size % BLOCK as u64) as usize;
    if rem == 0 { 0 } else { BLOCK - rem }
}

/// The header block(s) of one entry: a pax extended header when the path, link target or size
/// does not fit ustar, then the ustar header.
fn header_for(entry: &Entry) -> io::Result<Vec<u8>> {
    let mut name = entry.rel.as_os_str().as_bytes().to_vec();
    let (typeflag, mode, size, link): (u8, u32, u64, &[u8]) = match &entry.kind {
        EntryKind::Dir => {
            name.push(b'/');
            (b'5', 0o755, 0, b"")
        }
        EntryKind::File { size, executable } => {
            (b'0', if *executable { 0o755 } else { 0o644 }, *size, b"")
        }
        EntryKind::Symlink(target) => (b'2', 0o777, 0, target.as_slice()),
    };
    let mut records = Vec::new();
    if name.len() > 100 {
        records.extend(pax_record(b"path", &name));
    }
    if link.len() > 100 {
        records.extend(pax_record(b"linkpath", link));
    }
    if size > MAX_USTAR_SIZE {
        records.extend(pax_record(b"size", size.to_string().as_bytes()));
    }
    let mut out = Vec::new();
    if !records.is_empty() {
        let len = records.len() as u64;
        out.extend(ustar_header(b"././@PaxHeader", b'x', 0o644, len, b""));
        out.extend(&records);
        out.resize(out.len() + padding(len), 0);
    }
    out.extend(ustar_header(
        &name[..name.len().min(100)],
        typeflag,
        mode,
        size.min(MAX_USTAR_SIZE),
        &link[..link.len().min(100)],
    ));
    Ok(out)
}

/// `"<len> <key>=<value>\n"`, where `<len>` counts the whole record including itself.
fn pax_record(key: &[u8], value: &[u8]) -> Vec<u8> {
    let body = key.len() + value.len() + 3; // ' ', '=', '\n'
    let mut len = body + 1;
    while len != body + len.to_string().len() {
        len = body + len.to_string().len();
    }
    let mut record = format!("{len} ").into_bytes();
    record.extend_from_slice(key);
    record.push(b'=');
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

fn ustar_header(name: &[u8], typeflag: u8, mode: u32, size: u64, link: &[u8]) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name);
    octal(&mut h[100..108], u64::from(mode));
    octal(&mut h[108..116], 0); // uid
    octal(&mut h[116..124], 0); // gid
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], 0); // mtime
    h[156] = typeflag;
    h[157..157 + link.len()].copy_from_slice(link);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    // Checksum: sum of all bytes with the checksum field read as spaces.
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    octal(&mut h[148..155], u64::from(sum));
    h[155] = b' ';
    h
}

/// Zero-padded octal digits filling `field` except for a trailing NUL.
fn octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    let text = text.as_bytes();
    // Callers keep values within the field; take the low digits should that ever change.
    field[..digits].copy_from_slice(&text[text.len() - digits..]);
    field[digits] = 0;
}

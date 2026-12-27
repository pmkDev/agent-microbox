//! Prepared packages (INV-05): a folder the caller of a run has already downloaded and checked,
//! copied into the box, where the agent installs from it offline.
//!
//! What the packages hold is the caller's business, except for login state (INV-24). That nothing
//! but the folder's own files gets into the box is decided here, and whoever filled the folder may
//! still be changing it. So the run takes one copy before the box starts and judges only what it
//! holds: every directory and file is opened relative to the directory it was found in, never
//! through a link, and checked after it was opened. A file is scanned for login state as it is
//! copied, and checked again after it was read ([`ArchiveWriter::file`]). The copy has no name on
//! the host, so nothing can replace it afterwards.

use std::ffi::{CString, OsStr};
use std::fs::{File, Metadata};
use std::io::{self, BufWriter, Read, Seek, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};

use crate::events::RunId;
use crate::login_state::{FileScan, login_state_dir};
use crate::secrets::Redactor;
use crate::tar::{BLOCK, Entry, EntryKind, header_for, padding};
use crate::time::since_epoch;

/// Longest path below the folder, in bytes: Linux takes 4096 for a whole path, and the box adds
/// the directory the packages are unpacked into.
const MAX_PATH: usize = 4000;

/// How long the system can go on giving the same change time, on a file system that keeps fine
/// ones: the clock for them moves once per timer tick, at least every 10 ms.
const CLOCK_TICK: Duration = Duration::from_millis(20);

/// Why the run refused the packages. No box was started. Whoever filled the folder chose the
/// names in it; a message escapes them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackagesRejection {
    #[error("cannot use `{}` as the packages folder: {reason}", .folder.escape_debug())]
    FolderUnusable { folder: String, reason: String },
    #[error("`{}` in the packages folder {reason} (INV-05)", .path.escape_debug())]
    EntryRefused { path: String, reason: String },
    #[error(
        "the packages folder is too large: as a tar archive it takes more than {limit_bytes} \
         bytes (limit `packages_bytes`)"
    )]
    TooLarge { limit_bytes: u64 },
}

impl PackagesRejection {
    /// The same rejection with every loaded secret value replaced (INV-22): names come from
    /// whoever filled the folder.
    pub(crate) fn redacted(mut self, redactor: &Redactor) -> Self {
        match &mut self {
            Self::FolderUnusable {
                folder: name,
                reason,
            }
            | Self::EntryRefused { path: name, reason } => {
                *name = redactor.redact(name);
                *reason = redactor.redact(reason);
            }
            Self::TooLarge { .. } => {}
        }
        self
    }
}

/// Why the packages of a run could not be made ready.
#[derive(Debug)]
pub(crate) enum PrepareError {
    Rejected(PackagesRejection),
    /// The folder holds login state (INV-24), at these paths, sorted, and is or lies below this
    /// directory of login state.
    LoginState(Vec<String>, Option<&'static str>),
    /// The host's own state directory failed.
    Host(io::Error),
}

/// The run's own copy of the packages, ready to go into a box.
#[derive(Debug)]
pub(crate) struct PreparedPackages {
    /// A tar archive, at its start. The file has no name.
    pub(crate) archive: File,
    pub(crate) files: u64,
    /// Total size of the files.
    pub(crate) bytes: u64,
}

/// Copies `folder` into a tar archive of at most `limit_bytes`. Refuses links, hard links
/// included, everything that is neither a file nor a directory, and login state: what is scanned
/// is what goes into the archive.
pub(crate) fn prepare(
    folder: &Path,
    limit_bytes: u64,
    state_dir: &Path,
    run_id: &RunId,
) -> Result<PreparedPackages, PrepareError> {
    // Without a trailing `/`, which would make the system follow a link.
    let named: PathBuf = folder.components().collect();
    let unusable = |reason: String| {
        PrepareError::Rejected(PackagesRejection::FolderUnusable {
            folder: folder.to_string_lossy().into_owned(),
            reason,
        })
    };
    let root = rustix::fs::open(&named, DIRECTORY, Mode::empty()).map_err(|e| match e {
        rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP => {
            unusable("it is a link or not a directory".to_owned())
        }
        e => unusable(e.to_string()),
    })?;
    // Asked of the open directory, so it is the one that is copied, however `folder` names it.
    let location = std::fs::read_link(format!("/proc/self/fd/{}", root.as_raw_fd()))
        .map_err(|e| unusable(format!("cannot find out where it is: {e}")))?;
    let file = unnamed_file(state_dir, run_id).map_err(PrepareError::Host)?;
    let mut copy = ArchiveWriter {
        out: BufWriter::new(file),
        limit: limit_bytes,
        left: limit_bytes,
        files: 0,
        bytes: 0,
        location,
        login_state: Vec::new(),
    };
    copy.reserve(2 * BLOCK as u64)?;
    let mut open = vec![copy.level(root, PathBuf::new())?];
    // Not recursive: the folder decides how deep it is.
    while let Some(level) = open.last_mut() {
        match level.names.pop() {
            Some(name) => {
                let rel = level.rel.join(OsStr::from_bytes(name.as_bytes()));
                if let Some(directory) = copy.add(&level.dir, &name, &rel)? {
                    let below = copy.level(directory, rel)?;
                    open.push(below);
                }
            }
            None => {
                open.pop();
            }
        }
    }
    copy.finish()
}

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
/// Whatever takes a file's place after it was looked at: a link is not followed, and a FIFO or a
/// terminal neither blocks nor takes over the process.
const REGULAR: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);

/// A directory being copied.
struct Level {
    dir: OwnedFd,
    rel: PathBuf,
    /// What is left of it, last first.
    names: Vec<CString>,
}

/// The archive being written.
struct ArchiveWriter {
    out: BufWriter<File>,
    limit: u64,
    /// How many bytes of the limit nothing has claimed yet.
    left: u64,
    files: u64,
    bytes: u64,
    /// Where the folder really is.
    location: PathBuf,
    /// The paths of the copied files that are login state.
    login_state: Vec<String>,
}

impl ArchiveWriter {
    /// Claims `bytes` of the limit, before they are written.
    fn reserve(&mut self, bytes: u64) -> Result<(), PrepareError> {
        self.left = self.left.checked_sub(bytes).ok_or(PrepareError::Rejected(
            PackagesRejection::TooLarge {
                limit_bytes: self.limit,
            },
        ))?;
        Ok(())
    }

    /// Lists `dir`. Each name claims its header block at once, so the limit also bounds how many
    /// names are held in memory.
    fn level(&mut self, dir: OwnedFd, rel: PathBuf) -> Result<Level, PrepareError> {
        let unreadable = |e: rustix::io::Errno| refused(&rel, format!("cannot be listed: {e}"));
        let mut names = Vec::new();
        for entry in Dir::read_from(&dir).map_err(unreadable)? {
            let name = entry.map_err(unreadable)?.file_name().to_owned();
            if !matches!(name.as_bytes(), b"." | b"..") {
                self.reserve(BLOCK as u64)?;
                names.push(name);
            }
        }
        // Sorted for a reproducible archive.
        names.sort_unstable_by(|a, b| b.cmp(a));
        Ok(Level { dir, rel, names })
    }

    /// Writes the file or the directory `name` of `dir`. Returns a directory, opened, for its
    /// content.
    fn add(
        &mut self,
        dir: &OwnedFd,
        name: &CString,
        rel: &Path,
    ) -> Result<Option<OwnedFd>, PrepareError> {
        if rel.as_os_str().len() > MAX_PATH {
            return Err(refused(rel, format!("has a path over {MAX_PATH} bytes")));
        }
        let cannot_open = |e: rustix::io::Errno| refused(rel, format!("cannot be opened: {e}"));
        // Only for a clear message, and so that no device is opened. What counts is the check
        // of the open file.
        let found = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| refused(rel, format!("cannot be read: {e}")))?;
        match FileType::from_raw_mode(found.st_mode) {
            FileType::Directory => {
                let opened =
                    rustix::fs::openat(dir, name, DIRECTORY, Mode::empty()).map_err(cannot_open)?;
                self.header(rel, EntryKind::Dir)?;
                Ok(Some(opened))
            }
            FileType::RegularFile => {
                let opened =
                    rustix::fs::openat(dir, name, REGULAR, Mode::empty()).map_err(cannot_open)?;
                self.file(File::from(opened), dir, name, rel)?;
                Ok(None)
            }
            FileType::Symlink => Err(refused(rel, "is a symbolic link")),
            _ => Err(refused(rel, "is neither a file nor a directory")),
        }
    }

    /// Copies the open `file`, found as `name` in `dir`, if that name is the only one it has.
    ///
    /// The link count alone does not show that: a hard link to a file outside, removed right after
    /// it was opened, leaves a count of 1. But the count cannot change without the file's change
    /// time. So the count is 1 and the change time settled before the file is read; afterwards
    /// `name` still leads to it, with the same change time. Then it had one name all along, and
    /// that was `name`.
    fn file(
        &mut self,
        mut file: File,
        dir: &OwnedFd,
        name: &CString,
        rel: &Path,
    ) -> Result<(), PrepareError> {
        let cannot_read = |e: io::Error| refused(rel, format!("cannot be read: {e}"));
        let changed = || refused(rel, "changed while it was copied");
        let mut meta = file.metadata().map_err(cannot_read)?;
        if !meta.is_file() {
            return Err(refused(rel, "is neither a file nor a directory"));
        }
        if !is_settled(change_time(&meta), since_epoch(SystemTime::now())) {
            std::thread::sleep(settling_time(change_time(&meta)));
            meta = file.metadata().map_err(cannot_read)?;
            if !is_settled(change_time(&meta), since_epoch(SystemTime::now())) {
                return Err(changed());
            }
        }
        // Its other name may belong to a file outside the folder.
        if meta.nlink() != 1 {
            return Err(refused(rel, "is a hard link: it has more than one name"));
        }
        let size = meta.len();
        self.reserve(size)?;
        self.reserve(padding(size) as u64)?;
        let executable = meta.mode() & 0o111 != 0;
        self.header(rel, EntryKind::File { size, executable })?;

        let path = rel.to_string_lossy();
        let mut scan = FileScan::new(std::slice::from_ref(&self.location), &path);
        let mut content = (&mut file).take(size);
        let mut buf = [0u8; 64 * 1024];
        let mut copied = 0;
        loop {
            let n = content.read(&mut buf).map_err(cannot_read)?;
            if n == 0 {
                break;
            }
            scan.feed(&buf[..n]);
            self.write(&buf[..n])?;
            copied += n as u64;
        }
        // The header with the size is written: with less content, the box would read what follows
        // as part of this file.
        if copied != size || !is_still(&file, &meta, dir, name).map_err(cannot_read)? {
            return Err(changed());
        }
        self.write(&vec![0; padding(size)])?;
        if scan.found() {
            self.login_state.push(path.into_owned());
        }
        self.files += 1;
        self.bytes += size;
        Ok(())
    }

    fn header(&mut self, rel: &Path, kind: EntryKind) -> Result<(), PrepareError> {
        let header = header_for(&Entry {
            rel: rel.to_path_buf(),
            kind,
        })
        .map_err(PrepareError::Host)?;
        // `level` claimed the first block.
        self.reserve((header.len() - BLOCK) as u64)?;
        self.write(&header)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), PrepareError> {
        self.out.write_all(bytes).map_err(PrepareError::Host)
    }

    fn finish(mut self) -> Result<PreparedPackages, PrepareError> {
        if !self.login_state.is_empty() {
            self.login_state.sort();
            return Err(PrepareError::LoginState(
                self.login_state,
                login_state_dir(&self.location),
            ));
        }
        self.write(&[0; 2 * BLOCK])?;
        let mut archive = self
            .out
            .into_inner()
            .map_err(|e| PrepareError::Host(e.into_error()))?;
        archive.rewind().map_err(PrepareError::Host)?;
        Ok(PreparedPackages {
            archive,
            files: self.files,
            bytes: self.bytes,
        })
    }
}

/// When the file last changed, its link count included, as time since the epoch.
fn change_time(meta: &Metadata) -> Duration {
    Duration::new(
        u64::try_from(meta.ctime()).unwrap_or(0),
        u32::try_from(meta.ctime_nsec()).unwrap_or(0),
    )
}

/// How old a change at `changed` must be, so that every later one gets another change time.
fn settling_time(changed: Duration) -> Duration {
    // The file system may keep whole seconds only, as ext4 with 128-byte inodes does.
    if changed.subsec_nanos() == 0 {
        Duration::from_secs(1) + CLOCK_TICK
    } else {
        CLOCK_TICK
    }
}

/// Whether a change from `now` on gives the file another change time than `changed`.
fn is_settled(changed: Duration, now: Duration) -> bool {
    now.abs_diff(changed) >= settling_time(changed)
}

/// Whether `name` in `dir` leads to `file`, and nothing changed `file` since `before`: not its
/// content, not its link count.
fn is_still(file: &File, before: &Metadata, dir: &OwnedFd, name: &CString) -> io::Result<bool> {
    // Listing a directory waits for a removal that is under way in it. Until that is done, the
    // system still finds the name, although the link count and the change time are already new.
    if let Some(entry) = Dir::read_from(dir)?.next() {
        entry?;
    }
    let named = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        named => named?,
    };
    let open = rustix::fs::fstat(file)?;
    let after = file.metadata()?;
    Ok((named.st_dev, named.st_ino) == (open.st_dev, open.st_ino)
        && after.nlink() == 1
        && (after.ctime(), after.ctime_nsec()) == (before.ctime(), before.ctime_nsec()))
}

fn refused(rel: &Path, reason: impl Into<String>) -> PrepareError {
    PrepareError::Rejected(PackagesRejection::EntryRefused {
        path: if rel.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            rel.to_string_lossy().into_owned()
        },
        reason: reason.into(),
    })
}

/// A new file only the CLI user could open, already without a name: a killed run leaves no copy
/// behind (INV-42).
fn unnamed_file(state_dir: &Path, run_id: &RunId) -> io::Result<File> {
    std::fs::create_dir_all(state_dir)?;
    let path = state_dir.join(format!("packages-{run_id}.tar"));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // No L1 test can choose the change time the system gives a file, and most file systems never
    // give one in whole seconds. So the decision is tested on its own, and then that the copy
    // follows it.

    #[test]
    fn a_change_time_in_whole_seconds_counts_only_when_its_second_is_over() {
        let changed = Duration::from_secs(1_796_163_300);
        for (age_ms, settled) in [
            (0, false),
            (20, false),
            (999, false),
            (1000, false),
            (1020, true),
        ] {
            let now = changed + Duration::from_millis(age_ms);
            assert_eq!(is_settled(changed, now), settled, "{age_ms} ms old");
        }
    }

    #[test]
    fn a_change_time_with_a_fraction_counts_after_a_tick_of_the_clock() {
        let changed = Duration::new(1_796_163_300, 1);
        for (age_ms, settled) in [(0, false), (10, false), (20, true)] {
            let now = changed + Duration::from_millis(age_ms);
            assert_eq!(is_settled(changed, now), settled, "{age_ms} ms old");
        }
    }

    #[test]
    fn the_copy_of_a_file_that_just_changed_waits_until_its_change_time_counts() {
        let dir =
            std::env::temp_dir().join(format!("microbox-unit-settled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("wheels");
        std::fs::create_dir_all(&folder).unwrap();
        let wheel = folder.join("six-1.17.0.whl");
        std::fs::write(&wheel, "six wheel\n").unwrap();
        // Anyone can set this time, so it must not count.
        let file = File::options().write(true).open(&wheel).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();

        let packages = prepare(&folder, 1 << 20, &dir, &RunId::generate()).unwrap();

        assert_eq!(packages.files, 1);
        let meta = file.metadata().unwrap();
        let changed =
            SystemTime::UNIX_EPOCH + Duration::new(meta.ctime() as u64, meta.ctime_nsec() as u32);
        let age = SystemTime::now().duration_since(changed).unwrap();
        assert!(age >= Duration::from_millis(20), "copied after {age:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

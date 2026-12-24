//! Prepared packages (INV-05): a folder the caller of a run has already downloaded and checked,
//! copied into the box, where the agent installs from it offline.
//!
//! What the packages hold is the caller's business. That nothing but the folder's own files gets
//! into the box is decided here, and whoever filled the folder may still be changing it. So the
//! run takes one copy before the box starts and judges only what it holds: every directory and
//! file is opened relative to the directory it was found in, never through a link, and checked
//! after it was opened. The copy has no name on the host, so nothing can replace it afterwards.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};

use crate::events::RunId;
use crate::secrets::Redactor;
use crate::tar::{BLOCK, Entry, EntryKind, header_for, padding};

/// Longest path below the folder, in bytes: Linux takes 4096 for a whole path, and the box adds
/// the directory the packages are unpacked into.
const MAX_PATH: usize = 4000;

/// Why the run refused the packages. No box was started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackagesRejection {
    #[error("cannot use `{folder}` as the packages folder: {reason}")]
    FolderUnusable { folder: String, reason: String },
    #[error("`{path}` in the packages folder {reason} (INV-05)")]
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
/// included, and everything that is neither a file nor a directory.
pub(crate) fn prepare(
    folder: &Path,
    limit_bytes: u64,
    state_dir: &Path,
    run_id: &RunId,
) -> Result<PreparedPackages, PrepareError> {
    // Without a trailing `/`, which would make the system follow a link.
    let named: PathBuf = folder.components().collect();
    let root = rustix::fs::open(&named, DIRECTORY, Mode::empty()).map_err(|e| {
        PrepareError::Rejected(PackagesRejection::FolderUnusable {
            folder: display(folder),
            reason: match e {
                rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP => {
                    "it is a link or not a directory".to_owned()
                }
                e => e.to_string(),
            },
        })
    })?;
    let file = unnamed_file(state_dir, run_id).map_err(PrepareError::Host)?;
    let mut copy = Copy {
        out: BufWriter::new(file),
        limit: limit_bytes,
        left: limit_bytes,
        files: 0,
        bytes: 0,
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
struct Copy {
    out: BufWriter<File>,
    limit: u64,
    /// How many bytes of the limit nothing has claimed yet.
    left: u64,
    files: u64,
    bytes: u64,
}

impl Copy {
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
                self.file(File::from(opened), rel)?;
                Ok(None)
            }
            FileType::Symlink => Err(refused(rel, "is a symbolic link")),
            _ => Err(refused(rel, "is neither a file nor a directory")),
        }
    }

    fn file(&mut self, file: File, rel: &Path) -> Result<(), PrepareError> {
        let cannot_read = |e: io::Error| refused(rel, format!("cannot be read: {e}"));
        let meta = file.metadata().map_err(cannot_read)?;
        if !meta.is_file() {
            return Err(refused(rel, "is neither a file nor a directory"));
        }
        // Its other name may belong to a file outside the folder.
        if meta.nlink() > 1 {
            return Err(refused(rel, "is a hard link: it has more than one name"));
        }
        let size = meta.len();
        self.reserve(size)?;
        self.reserve(padding(size) as u64)?;
        let executable = meta.mode() & 0o111 != 0;
        self.header(rel, EntryKind::File { size, executable })?;

        // The header is written, so the content must have exactly this size.
        let mut content = file.take(size);
        let mut buf = [0u8; 64 * 1024];
        let mut copied = 0;
        loop {
            let n = content.read(&mut buf).map_err(cannot_read)?;
            if n == 0 {
                break;
            }
            self.write(&buf[..n])?;
            copied += n as u64;
        }
        let more = content
            .into_inner()
            .read(&mut buf[..1])
            .map_err(cannot_read)?;
        if copied != size || more != 0 {
            return Err(refused(rel, "changed its size while it was copied"));
        }
        self.write(&vec![0; padding(size)])?;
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

fn refused(rel: &Path, reason: impl Into<String>) -> PrepareError {
    PrepareError::Rejected(PackagesRejection::EntryRefused {
        path: if rel.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            display(rel)
        },
        reason: reason.into(),
    })
}

/// A path as it may appear in a message: whoever filled the folder chose the names.
fn display(path: &Path) -> String {
    path.to_string_lossy().escape_debug().to_string()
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

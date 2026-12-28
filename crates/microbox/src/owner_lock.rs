//! Ownership of per-run host state that a killed CLI may leave behind (INV-23, INV-42).
//!
//! The owner of a piece of state (a run's worktree, a box's runtime home) creates and locks a
//! lock file next to it **before** it creates the state, and holds the lock while the state
//! lives. The kernel drops the lock when the process dies, so state whose lock nobody holds is a
//! leftover and may be removed by whoever claims the lock. A claim checks that the locked file
//! is still the one at the path, so a lock file removed and recreated in between is never taken
//! for a free one.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;

/// An exclusive lock on a lock file, held until dropped or released.
#[derive(Debug)]
pub struct OwnerLock {
    path: PathBuf,
    _file: File,
}

impl OwnerLock {
    /// Creates the lock file `path` (which must not exist) and locks it: the caller owns the
    /// state it guards from now on and may create it.
    ///
    /// The file is locked under a temporary name first and then linked into place, so the lock
    /// file never exists unlocked and no claim can take it in between.
    pub fn create(path: &Path) -> io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = PathBuf::from(tmp);
        let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let placed = file
            .try_lock()
            .map_err(io::Error::from)
            .and_then(|()| std::fs::hard_link(&tmp, path));
        let _ = std::fs::remove_file(&tmp);
        placed?;
        Ok(Self {
            path: path.to_path_buf(),
            _file: file,
        })
    }

    /// Takes over the lock file `path` if no live owner holds it, creating it when it is
    /// missing (state from before lock files existed, or a crash between the two). `None` when
    /// a live owner holds it. A link at `path` is an error, so no file appears where it points,
    /// and a FIFO there does not block.
    pub fn claim_abandoned(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(path)?;
        if file.try_lock().is_err() {
            return Ok(None);
        }
        // Removed (and maybe recreated by a new owner) between open and lock: not ours.
        if !same_file(&file, path)? {
            return Ok(None);
        }
        Ok(Some(Self {
            path: path.to_path_buf(),
            _file: file,
        }))
    }

    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the lock file, then releases the lock. Call once the guarded state is gone.
    pub fn release(self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Whether `path` still names the file `file` is open on.
fn same_file(file: &File, path: &Path) -> io::Result<bool> {
    let open = file.metadata()?;
    match std::fs::symlink_metadata(path) {
        Ok(at_path) => Ok(open.dev() == at_path.dev() && open.ino() == at_path.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

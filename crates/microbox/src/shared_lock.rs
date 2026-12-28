//! A lock that several runs share so that they take turns, in this or another process. Unlike an
//! [`OwnerLock`](crate::owner_lock::OwnerLock) it owns nothing: it only prevents collisions, so
//! whoever cannot get it goes on without it.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// How often a waiting run tries again.
const TICK: Duration = Duration::from_millis(10);

/// Locks the file `path`, which is created if it is missing, and waits at most `wait` for whoever
/// holds it. The lock ends when the returned file is dropped, or with the process. The file
/// stays: removing it would let two runs lock two different files.
pub(crate) fn lock_within(path: &Path, wait: Duration) -> io::Result<File> {
    let file = open_lock_file(path)?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(TICK);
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

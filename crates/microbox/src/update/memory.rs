//! What `microbox` remembers about updates: when it last asked for the newest release, and which one
//! the user did not want. In a directory of its own in the state directory, for the user only.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::ReleaseVersion;
use crate::image::open_regular;
use crate::shared_lock::lock_within;
use crate::tar::unnamed_file;
use crate::time::since_epoch;

/// How long the answer to a question counts, or that there was none.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// More than the file ever has.
const MAX_BYTES: u64 = 4096;

/// The directory, held by this process alone.
#[derive(Debug)]
pub(super) struct Memory {
    dir: PathBuf,
    _lock: File,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Remembered {
    /// Seconds since 1970.
    asked: Option<u64>,
    declined: Option<String>,
}

impl Memory {
    pub(super) fn open(state_dir: &Path, wait: Duration) -> io::Result<Self> {
        let dir = state_dir.join("update");
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let found = dir.symlink_metadata()?;
        let own = rustix::process::geteuid().as_raw();
        if !found.is_dir() || found.uid() != own || found.mode() & 0o022 != 0 {
            return Err(io::Error::other(format!(
                "{} is not a directory that only you can write to",
                dir.display()
            )));
        }
        let _lock = lock_within(&dir.join("lock"), wait)?;
        Ok(Self { dir, _lock })
    }

    /// A file for a download, without a name.
    pub(super) fn unnamed_file(&self) -> io::Result<File> {
        self.remove("download")?;
        unnamed_file(&self.dir, "download")
    }

    /// Whether the last question was less than a day ago. A clock that was set back leaves one in
    /// the future. That counts too, unless it is so far away that nothing would be asked for days.
    pub(super) fn asked_lately(&self, now: SystemTime) -> bool {
        let asked = self.read().asked.map(Duration::from_secs);
        asked.is_some_and(|asked| since_epoch(now).abs_diff(asked) < DAY)
    }

    pub(super) fn note_question(&self, now: SystemTime) -> io::Result<()> {
        self.change(|it| it.asked = Some(since_epoch(now).as_secs()))
    }

    pub(super) fn is_declined(&self, version: ReleaseVersion) -> bool {
        self.read().declined.as_deref() == Some(version.to_string().as_str())
    }

    pub(super) fn note_no(&self, version: ReleaseVersion) -> io::Result<()> {
        self.change(|it| it.declined = Some(version.to_string()))
    }

    /// A file that is missing or damaged remembers nothing.
    fn read(&self) -> Remembered {
        let mut text = Vec::new();
        let read =
            open_regular(&self.file()).and_then(|file| file.take(MAX_BYTES).read_to_end(&mut text));
        read.ok()
            .and_then(|_| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }

    fn change(&self, change: impl FnOnce(&mut Remembered)) -> io::Result<()> {
        let mut remembered = self.read();
        change(&mut remembered);
        self.remove("memory.json.new")?;
        let new = self.dir.join("memory.json.new");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(serde_json::to_string(&remembered)?.as_bytes())?;
        std::fs::rename(&new, self.file())
    }

    /// Removes what a microbox left that was killed while it made the file `name`. Because of the
    /// lock it is nobody's now.
    fn remove(&self, name: &str) -> io::Result<()> {
        match std::fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("memory.json")
    }
}

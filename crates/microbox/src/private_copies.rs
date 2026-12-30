//! The programs that belong to one installation of `microbox`: its own copies of the runtime and
//! of `cosign`, which `install.sh` puts beside it (ADR-0018).
//!
//! Where the program itself lies decides, and nothing else: no option, no policy and no
//! environment variable names another directory. An installation without the directory, such as
//! the CLI image or a `cargo build`, takes both programs from the host.

use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The private copies beside a program. They exist, and only root and the owner of the program
/// can change them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateCopies {
    dir: PathBuf,
}

/// Why private copies are there but not used. There is no way back to the host's programs then:
/// that would hide it.
#[derive(Debug, thiserror::Error)]
pub enum PrivateCopiesError {
    #[error("cannot look for the programs of this installation: {0}")]
    Program(#[source] io::Error),
    #[error("cannot read {path}: {source}")]
    Unreadable { path: PathBuf, source: io::Error },
    #[error("{path} {problem}; install microbox again")]
    Refused { path: PathBuf, problem: String },
}

impl PrivateCopies {
    /// The directory beside the program. No directory for programs has one of this name by
    /// chance, so it also says how `microbox` was installed.
    pub const DIR: &str = "microbox-private";

    /// Those of the running program: beside its file, wherever a link to it lies.
    pub fn of_this_program() -> Result<Option<Self>, PrivateCopiesError> {
        // The kernel's answer, not the caller's: neither `argv` nor `PATH` has a part in it.
        Self::beside(&std::env::current_exe().map_err(PrivateCopiesError::Program)?)
    }

    /// Those beside the file `program`; `None` when it has none.
    pub fn beside(program: &Path) -> Result<Option<Self>, PrivateCopiesError> {
        let dir = program.with_file_name(Self::DIR);
        let found = match fs::symlink_metadata(&dir) {
            Ok(found) => found,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(&dir)(e)),
        };
        if !found.is_dir() {
            return Err(refused(&dir, "is not a directory"));
        }
        let owner = fs::metadata(program)
            .map_err(PrivateCopiesError::Program)?
            .uid();
        only_the_owner_writes(&dir, &found, owner)?;
        for entry in fs::read_dir(&dir).map_err(unreadable(&dir))? {
            let path = entry.map_err(unreadable(&dir))?.path();
            let found = fs::symlink_metadata(&path).map_err(unreadable(&path))?;
            if !found.is_file() {
                return Err(refused(&path, "is not a regular file"));
            }
            only_the_owner_writes(&path, &found, owner)?;
        }
        let copies = Self { dir };
        for program in ["msb", "cosign"] {
            if !copies.dir.join(program).exists() {
                return Err(refused(&copies.dir, &format!("has no `{program}`")));
            }
        }
        Ok(Some(copies))
    }

    /// The runtime. Its library `libkrunfw` lies beside it.
    pub fn msb(&self) -> PathBuf {
        self.dir.join("msb")
    }

    pub fn cosign(&self) -> PathBuf {
        self.dir.join("cosign")
    }
}

/// Whoever owns the program decides what it does anyway, and so does root. In a directory that
/// is open to others, `/tmp` for example, somebody else could put the copies there.
fn only_the_owner_writes(
    path: &Path,
    found: &Metadata,
    owner: u32,
) -> Result<(), PrivateCopiesError> {
    if ![0, owner].contains(&found.uid()) {
        return Err(refused(path, "belongs to another user"));
    }
    if found.mode() & 0o022 != 0 {
        return Err(refused(path, "can be written by other users"));
    }
    Ok(())
}

fn unreadable(path: &Path) -> impl Fn(io::Error) -> PrivateCopiesError + '_ {
    |source| PrivateCopiesError::Unreadable {
        path: path.to_path_buf(),
        source,
    }
}

fn refused(path: &Path, problem: &str) -> PrivateCopiesError {
    PrivateCopiesError::Refused {
        path: path.to_path_buf(),
        problem: problem.to_owned(),
    }
}

//! Which `microbox` can update itself: the one that `install.sh` put in the home directory and that
//! the user gets when typing `microbox`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::ReleaseVersion;
use crate::outcome::ExitCode;
use crate::private_copies::{PrivateCopies, PrivateCopiesError};

/// Below the home directory, as in `install/install.sh`.
const ROOT: &str = ".local/share/microbox";
const LINK: &str = ".local/bin/microbox";

/// What `install.sh` put there for the running program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    version: ReleaseVersion,
    /// The program's own file.
    program: PathBuf,
    link: PathBuf,
    pub(super) cosign: PathBuf,
}

/// Why a `microbox` is not updated by `microbox update`, and what to do instead.
#[derive(Debug, thiserror::Error)]
pub enum NotUpdatable {
    #[error(
        "this microbox was not installed by install.sh, so it does not update itself. In the CLI \
         image or an image with a copy from it: raise the tag and the digest of microbox-cli. A \
         program that you downloaded: download the new one. One that you built: build the new \
         version. The newest release: {}. To install microbox so that it can update itself: {}",
        super::NEWEST,
        super::INSTALL_DOC
    )]
    NotInstalled,
    #[error("only the microbox that {link} leads to can be updated. This one is {program}")]
    NotLinked { link: PathBuf, program: PathBuf },
    #[error("HOME is not an absolute path")]
    NoHome,
    #[error(transparent)]
    Copies(#[from] PrivateCopiesError),
    #[error("cannot look at this installation: {0}")]
    Unreadable(#[source] io::Error),
}

impl NotUpdatable {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Copies(_) => ExitCode::PreflightFailed,
            Self::Unreadable(_) => ExitCode::InternalError,
            Self::NotInstalled | Self::NotLinked { .. } | Self::NoHome => ExitCode::Usage,
        }
    }
}

impl Installation {
    /// The one that the running program belongs to.
    pub fn of_this_program() -> Result<Self, NotUpdatable> {
        let program = std::env::current_exe().map_err(NotUpdatable::Unreadable)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // Every crate of the workspace has one version, the one a release is tagged with.
        Self::of(&program, home.as_deref(), env!("CARGO_PKG_VERSION"))
    }

    /// The one that `program`, of the version `version`, belongs to for the user with this home
    /// directory.
    pub fn of(program: &Path, home: Option<&Path>, version: &str) -> Result<Self, NotUpdatable> {
        let copies = PrivateCopies::beside(program)?.ok_or(NotUpdatable::NotInstalled)?;
        let version = ReleaseVersion::parse(version).ok_or(NotUpdatable::NotInstalled)?;
        let home = home
            .filter(|home| home.is_absolute())
            .ok_or(NotUpdatable::NoHome)?;
        let installation = Self {
            version,
            program: program.to_path_buf(),
            link: home.join(LINK),
            cosign: copies.cosign(),
        };
        // Its own place, and the place that a new version goes beside.
        let place = home.join(ROOT).join(version.to_string()).join("microbox");
        if fs::canonicalize(place).ok().as_deref() != Some(program) {
            return Err(installation.not_linked());
        }
        installation.check_current()?;
        Ok(installation)
    }

    pub fn version(&self) -> ReleaseVersion {
        self.version
    }

    /// The directory of this version. An update leaves it there.
    pub fn dir(&self) -> &Path {
        self.program.parent().unwrap_or(&self.program)
    }

    /// Checks that the user's link leads here now. It does no more once another version is
    /// installed.
    pub(super) fn check_current(&self) -> Result<(), NotUpdatable> {
        if self.leads_to(&self.program) {
            Ok(())
        } else {
            Err(self.not_linked())
        }
    }

    /// Whether the user's link leads to `version` now.
    pub(super) fn is_replaced_by(&self, version: ReleaseVersion) -> bool {
        self.dir()
            .parent()
            .is_some_and(|root| self.leads_to(&root.join(version.to_string()).join("microbox")))
    }

    fn not_linked(&self) -> NotUpdatable {
        NotUpdatable::NotLinked {
            link: self.link.clone(),
            program: self.program.clone(),
        }
    }

    fn leads_to(&self, program: &Path) -> bool {
        fs::canonicalize(&self.link).ok().as_deref() == Some(program)
    }
}

//! A newer release of `microbox`: finds it, offers it and installs it (INV-07, ADR-0020).
//!
//! The question for the newest release says nothing about who asks, and what comes back is not
//! trusted: it is a version number or nothing. The update itself is the `install.sh` of that
//! release, with all its checks. `install.sh` cannot vouch for itself, so it is started only after
//! the `cosign` of this installation found the signature of the release workflow on exactly that
//! tag.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use rustix::io::ioctl_fionread;

use crate::child_env;
use crate::curl::Request;
use crate::image::{SIGNATURE_IDENTITY, verify_blob};
use crate::outcome::ExitCode;
use crate::screen::Screen;
use crate::time::minutes;

mod installation;
mod memory;
mod version;

pub use installation::{Installation, NotUpdatable};
use memory::Memory;
pub use version::ReleaseVersion;

/// GitHub answers with a redirect to the page of the newest release that is no pre-release.
const NEWEST: &str = "https://github.com/pmkDev/agent-microbox/releases/latest";
/// That page, before the version.
const TAG_PAGE: &str = "https://github.com/pmkDev/agent-microbox/releases/tag/v";
/// The files of a release, before the version.
const DOWNLOADS: &str = "https://github.com/pmkDev/agent-microbox/releases/download/v";
/// Who signs a release, before the version. Matched exactly.
const SIGNER: &str =
    "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v";
const INSTALL_DOC: &str = "https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md";

/// Not the version of `curl`, which would say something about the machine.
const ANONYMOUS: [&str; 2] = ["--user-agent", "microbox"];
/// How long a command may wait for the answer when it starts.
const AT_START: Duration = Duration::from_secs(1);
/// How long a user waits who asked for it.
const PATIENT: Duration = Duration::from_secs(30);
/// How long to wait for another microbox that is asking: nearly not at all at the start of a command,
/// longer than its question can take for a user who asked for something.
const LOCK_AT_START: Duration = Duration::from_millis(100);
const LOCK_PATIENT: Duration = Duration::from_secs(3);
/// How often to look what an installation says and whether it has ended.
const LOOK: Duration = Duration::from_millis(20);
/// More than an address or a small file of a release has.
const MAX_ANSWER: u64 = 64 * 1024;
const MAX_FILE: u64 = 1024 * 1024;

/// Updates one installation.
#[derive(Debug, Clone)]
pub struct Updater {
    installation: Installation,
    state_dir: PathBuf,
    curl: PathBuf,
}

/// Why there was no update. What was installed before is unchanged.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("another microbox is looking for an update or installing one")]
    Busy,
    #[error("cannot use the state directory: {0}")]
    State(#[source] io::Error),
    #[error("cannot find out which release is the newest: {0}")]
    Unknown(String),
    #[error("microbox {0} is not newer than this one, so it is not installed")]
    NotNewer(ReleaseVersion),
    #[error(
        "microbox {version} was not installed: {reason}. What to do: \
             {INSTALL_DOC}#when-an-update-is-refused"
    )]
    Refused {
        version: ReleaseVersion,
        reason: String,
    },
    #[error("the installation of microbox {0} failed. What went wrong is above")]
    Failed(ReleaseVersion),
    #[error(transparent)]
    NotUpdatable(#[from] NotUpdatable),
}

impl UpdateError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::NotUpdatable(e) => e.exit_code(),
            _ => ExitCode::InternalError,
        }
    }
}

impl Updater {
    /// Remembers what it has to in `state_dir`.
    pub fn new(installation: Installation, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            installation,
            state_dir: state_dir.into(),
            curl: "curl".into(),
        }
    }

    /// A specific `curl` executable instead of the one on `PATH`.
    pub fn with_curl(mut self, program: impl Into<PathBuf>) -> Self {
        self.curl = program.into();
        self
    }

    pub fn installation(&self) -> &Installation {
        &self.installation
    }

    /// The release to offer when a command starts, if there is one: newer than this one, and not
    /// one that the user did not want. Asks GitHub at most once a day and waits at most a second.
    /// Whatever goes wrong, there is nothing to offer.
    pub fn offer(&self, now: SystemTime) -> Option<ReleaseVersion> {
        let memory = Memory::open(&self.state_dir, LOCK_AT_START).ok()?;
        if memory.asked_lately(now) {
            return None;
        }
        // Before the question: one that fails or is cut off counts too. If it cannot be noted, every
        // command would ask.
        memory.note_question(now).ok()?;
        let newest = self.ask(&memory, AT_START).ok()?;
        (newest > self.installation.version() && !memory.is_declined(newest)).then_some(newest)
    }

    /// The user does not want `version`, so it is not offered again.
    pub fn decline(&self, version: ReleaseVersion) -> Result<(), UpdateError> {
        self.memory()?.note_no(version).map_err(UpdateError::State)
    }

    /// The newest release, asked for now. It can be this one, or an older one.
    pub fn newest(&self, now: SystemTime) -> Result<ReleaseVersion, UpdateError> {
        let memory = self.memory()?;
        memory.note_question(now).map_err(UpdateError::State)?;
        self.ask(&memory, PATIENT).map_err(UpdateError::Unknown)
    }

    /// Installs `version`, which must be newer, beside this one, and moves the user's link to it at
    /// the end. This one stays where it is, for runs that still use it. What the installation says
    /// goes to `screen`.
    pub fn install(&self, version: ReleaseVersion, screen: &Screen) -> Result<(), UpdateError> {
        if version <= self.installation.version() {
            return Err(UpdateError::NotNewer(version));
        }
        let memory = self.memory()?;
        // Somebody may have installed another version while the user thought about it.
        self.installation.check_current()?;
        let refused = |reason| UpdateError::Refused { version, reason };
        let script = self.install_script(version, &memory).map_err(refused)?;
        // Or during the downloads. The script would move the link back from a newer one.
        self.installation.check_current()?;
        screen.say(&format!(
            "installing microbox {version}. Its install.sh says:"
        ));
        let done = run_script(&script, version, screen)
            .map_err(|e| refused(format!("cannot run `/bin/sh` ({e})")))?;
        if done && self.installation.is_replaced_by(version) {
            Ok(())
        } else {
            Err(UpdateError::Failed(version))
        }
    }

    fn memory(&self) -> Result<Memory, UpdateError> {
        Memory::open(&self.state_dir, LOCK_PATIENT).map_err(|e| match e.kind() {
            io::ErrorKind::TimedOut => UpdateError::Busy,
            _ => UpdateError::State(e),
        })
    }

    fn ask(&self, memory: &Memory, timeout: Duration) -> Result<ReleaseVersion, String> {
        // One request: the redirect is the answer and is not followed.
        let args = [
            ANONYMOUS[0],
            ANONYMOUS[1],
            "--output",
            "/dev/null",
            "--write-out",
            "%{redirect_url}",
        ];
        let answer = self.get(NEWEST, &args, MAX_ANSWER, timeout, memory)?;
        let answer = std::fs::read(path_of(&answer)).map_err(|e| e.to_string())?;
        std::str::from_utf8(&answer)
            .ok()
            .and_then(|address| address.strip_prefix(TAG_PAGE))
            .and_then(ReleaseVersion::parse)
            // It is not repeated: anybody can have written it.
            .ok_or_else(|| "GitHub's answer names no release".to_owned())
    }

    /// The `install.sh` of `version`, in a file without a name. Its signature was checked, and that
    /// it installs this version.
    fn install_script(&self, version: ReleaseVersion, memory: &Memory) -> Result<File, String> {
        let download = |name: &str| {
            let url = format!("{DOWNLOADS}{version}/{name}");
            // GitHub sends a download on to another host.
            let args = [ANONYMOUS[0], ANONYMOUS[1], "--location"];
            self.get(&url, &args, MAX_FILE, PATIENT, memory)
                .map_err(|e| format!("cannot download {url}: {e}"))
        };
        let script = download("install.sh")?;
        let signature = download("install.sh.sigstore.json")?;
        verify_blob(
            &self.installation.cosign,
            &path_of(&script),
            &path_of(&signature),
            &format!("{SIGNER}{version}"),
            SIGNATURE_IDENTITY.issuer(),
        )
        .map_err(|e| format!("the signature of its install.sh is not valid: {e}"))?;
        // The workflow signs the program for the same tag too, and only one of the two is a script.
        let text = std::fs::read(path_of(&script)).map_err(|e| e.to_string())?;
        if installs(&text, version) {
            Ok(script)
        } else {
            Err(format!(
                "its install.sh does not install microbox {version}"
            ))
        }
    }

    /// What curl gets from `url`, in a file without a name.
    fn get(
        &self,
        url: &str,
        args: &[&str],
        size: u64,
        timeout: Duration,
        memory: &Memory,
    ) -> Result<File, String> {
        let file = memory.unnamed_file().map_err(|e| e.to_string())?;
        let request = Request {
            program: &self.curl,
            url,
            args,
            size,
            timeout,
        };
        request.run(file.try_clone().map_err(|e| e.to_string())?)?;
        // curl can have ended before the last look at the size.
        match file.metadata() {
            Ok(meta) if meta.len() <= size => Ok(file),
            Ok(_) => Err(format!("it is larger than {size} bytes")),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Runs the `install.sh` of `version`, and says whether it succeeded. Its words stand behind the mark
/// of `screen`: neither they nor those of the programs that it starts pass for `microbox`'s own.
fn run_script(script: &File, version: ReleaseVersion, screen: &Screen) -> io::Result<bool> {
    let (says, words) = io::pipe()?;
    let mut child = child_env::command("/bin/sh")
        .arg(path_of(script))
        .stdin(Stdio::null())
        // stdout belongs to the command that offered the update.
        .stdout(words.try_clone()?)
        .stderr(words)
        .spawn()?;
    let started = Instant::now();
    let mut counted = String::new();
    let mut said = Vec::new();
    loop {
        // Before the look into the pipe: then everything that the script said is in it. Its end is
        // not the end of the pipe, which a program that it left running can hold for good.
        let ended = child.try_wait()?;
        let more = (&says)
            .take(ioctl_fionread(&says)?)
            .read_to_end(&mut said)?;
        if let Some(last) = said.iter().rposition(|byte| *byte == b'\n') {
            let unfinished = said.split_off(last + 1);
            let lines = said[..last].split(|byte| *byte == b'\n');
            lines.for_each(|line| screen.quote(&String::from_utf8_lossy(line)));
            said = unfinished;
        }
        if let Some(status) = ended {
            if !said.is_empty() {
                screen.quote(&String::from_utf8_lossy(&said));
            }
            screen.end_live_line();
            return Ok(status.success());
        }
        let time = minutes(started.elapsed());
        let count = format!("[{time}] installing microbox {version}");
        // What was said took the place of the last one.
        if screen.is_live() && (more > 0 || count != counted) {
            screen.live_line(&count);
            counted = count;
        }
        if more == 0 {
            std::thread::sleep(LOOK);
        }
    }
}

/// Whether `script` is an `install.sh` that names exactly `version` as the one it installs
/// (`install/install.sh`).
fn installs(script: &[u8], version: ReleaseVersion) -> bool {
    let mut versions = script
        .split(|byte| *byte == b'\n')
        .filter(|line| line.starts_with(b"version="));
    script.starts_with(b"#!/bin/sh\n")
        && versions.next() == Some(format!("version='{version}'").as_bytes())
        && versions.next().is_none()
}

/// A path to the open `file`, which has no name, for a program that this one starts.
fn path_of(file: &File) -> String {
    format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd())
}

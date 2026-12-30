//! What setup sees of the machine and does to it, behind an interface: L1 tests put a machine there
//! that does not exist.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::Path;

use rustix::fs::statvfs;

use crate::child_env;
use crate::quoted::run_quoted;
use crate::screen::Screen;

/// The user's machine. KVM, the runtime and the credential store have interfaces of their own.
pub trait Machine {
    /// The text of the file `path` of the system, such as `/proc/meminfo`.
    fn read(&self, path: &str) -> io::Result<String>;

    /// What `program` prints with `args`. Only for calls that change nothing. The error is of the
    /// kind `NotFound` when there is no such program.
    fn output(&self, program: &OsStr, args: &[&str]) -> io::Result<String>;

    /// How many bytes this user can still write to the file system that `dir` is on, or will be on.
    fn free_space(&self, dir: &Path) -> io::Result<u64>;

    /// Runs `argv`, which changes the machine and which the user said yes to. What it says goes to
    /// `screen`. The error is a reason for people.
    fn change(&self, argv: &[String], screen: &Screen) -> Result<(), String>;
}

/// The machine that `microbox` runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThisMachine;

impl Machine for ThisMachine {
    fn read(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn output(&self, program: &OsStr, args: &[&str]) -> io::Result<String> {
        let output = child_env::command(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim().lines().next().unwrap_or("no reason given");
        Err(io::Error::other(format!("{}: {said}", output.status)))
    }

    fn free_space(&self, dir: &Path) -> io::Result<u64> {
        let dir = std::path::absolute(dir)?;
        let mut ancestors = dir.ancestors();
        let there = ancestors.find(|dir| dir.exists()).unwrap_or(&dir);
        let system = statvfs(there)?;
        Ok(system.f_bavail.saturating_mul(system.f_frsize))
    }

    fn change(&self, argv: &[String], screen: &Screen) -> Result<(), String> {
        let (program, args) = argv.split_first().ok_or("there is no command")?;
        let mut command = child_env::command(program);
        command.args(args);
        // No live line: `sudo` can ask for a password there.
        match run_quoted(command, screen, None) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("`{program}` failed. What went wrong is above")),
            Err(e) => Err(format!("cannot run `{program}` ({e})")),
        }
    }
}

/// A command as a user types it.
pub(super) fn typed(argv: &[String]) -> impl fmt::Display {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=+@:,".contains(c);
    let words = argv.iter().map(|word| {
        if !word.is_empty() && word.chars().all(plain) {
            return word.clone();
        }
        format!("'{}'", word.replace('\'', r"'\''"))
    });
    words.collect::<Vec<_>>().join(" ")
}

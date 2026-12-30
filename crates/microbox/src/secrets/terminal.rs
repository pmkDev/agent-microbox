//! Asks on the terminal: for a value without showing it (the `prompt` provider), and questions
//! whose answer may be seen.
//!
//! The question and the answer go through the controlling terminal, never through stdin or stdout,
//! which can be files or pipes. While the user types, the terminal neither echoes nor turns Ctrl-C
//! into a signal: a signal would end microbox with the echo still off. microbox reads the key
//! itself, puts the terminal back and reports the interruption as an error.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use rustix::process::getpgrp;
use rustix::termios::{
    LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios, tcflush, tcgetattr,
    tcgetpgrp, tcgetwinsize, tcsetattr,
};

use super::SecretValue;

const CTRL_C: u8 = 0x03;
const CTRL_D: u8 = 0x04;
const CTRL_U: u8 = 0x15;
const CTRL_BACKSLASH: u8 = 0x1c;
const BACKSPACE: [u8; 2] = [0x08, 0x7f];

/// The terminal the user sits at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    device: PathBuf,
}

impl Default for Terminal {
    /// The controlling terminal of this process.
    fn default() -> Self {
        Self::at("/dev/tty")
    }
}

/// Why no value came from the terminal. Never repeats what was typed.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("there is no terminal to ask on ({0})")]
    Missing(io::Error),
    #[error("interrupted")]
    Interrupted,
    #[error("the terminal was closed")]
    Closed,
    #[error("the terminal failed ({0})")]
    Failed(#[from] io::Error),
    #[error("what was typed is not text")]
    NotText,
}

impl Terminal {
    /// Another terminal device, for tests.
    pub fn at(device: impl Into<PathBuf>) -> Self {
        Self {
            device: device.into(),
        }
    }

    /// Whether this process may ask here now: its process group is the terminal's foreground group.
    /// Job control stops any other one at the question (SIGTTOU), such as `timeout 20 microbox ...`
    /// or one started with `&`. This look itself stops nobody.
    pub fn is_ours(&self) -> bool {
        open(&self.device)
            .and_then(|terminal| Ok(tcgetpgrp(&terminal)?))
            .is_ok_and(|foreground| foreground == getpgrp())
    }

    /// Shows `question` and reads one line without echo. Backspace and Ctrl-U correct it, Enter or
    /// Ctrl-D ends it, Ctrl-C gives up. The terminal is as before when this returns.
    pub fn ask_hidden(&self, question: &str) -> Result<SecretValue, TerminalError> {
        let terminal = open(&self.device).map_err(TerminalError::Missing)?;
        let hidden = Hidden::on(&terminal).map_err(TerminalError::Missing)?;
        (&terminal).write_all(question.as_bytes())?;
        let answer = read_line(&terminal);
        drop(hidden);
        // The user's Enter was not shown either. A terminal that is gone cannot show it.
        let _ = (&terminal).write_all(b"\n");
        String::from_utf8(answer?)
            .map(SecretValue::new)
            .map_err(|_| TerminalError::NotText)
    }
}

impl Terminal {
    /// Shows `question` and reads one line. What was typed before the question stood there is
    /// dropped: it cannot be meant as the answer. `question` must be safe to show
    /// ([`crate::screen`]).
    pub(crate) fn ask(&self, question: &str) -> Result<String, TerminalError> {
        let terminal = open(&self.device).map_err(TerminalError::Missing)?;
        tcflush(&terminal, QueueSelector::IFlush).map_err(io::Error::from)?;
        (&terminal).write_all(question.as_bytes())?;
        let answer = read_line(&terminal)?;
        Ok(String::from_utf8_lossy(&answer).trim().to_owned())
    }

    /// Shows `text`, which must be safe to show.
    pub(crate) fn show(&self, text: &str) -> Result<(), TerminalError> {
        let terminal = open(&self.device).map_err(TerminalError::Missing)?;
        Ok((&terminal).write_all(text.as_bytes())?)
    }

    /// How many columns the terminal has, 80 if it does not say.
    pub(crate) fn columns(&self) -> usize {
        open(&self.device)
            .and_then(|terminal| Ok(tcgetwinsize(&terminal)?))
            .map(|size| usize::from(size.ws_col))
            .ok()
            .filter(|&columns| columns > 0)
            .unwrap_or(80)
    }
}

/// Opens `device` without making it the controlling terminal of a process that has none.
fn open(device: &Path) -> io::Result<File> {
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok(File::from(rustix::fs::open(device, flags, Mode::empty())?))
}

/// Echo, line editing and signal keys are off until this is dropped, a panic included.
struct Hidden<'a> {
    terminal: &'a File,
    before: Termios,
}

impl<'a> Hidden<'a> {
    fn on(terminal: &'a File) -> io::Result<Self> {
        let before = tcgetattr(terminal)?;
        let mut hidden = before.clone();
        hidden.local_modes &= !(LocalModes::ECHO
            | LocalModes::ECHONL
            | LocalModes::ICANON
            | LocalModes::ISIG
            | LocalModes::IEXTEN);
        // Every read returns as soon as there is one byte.
        hidden.special_codes[SpecialCodeIndex::VMIN] = 1;
        hidden.special_codes[SpecialCodeIndex::VTIME] = 0;
        let guard = Self { terminal, before };
        tcsetattr(terminal, OptionalActions::Flush, &hidden)?;
        Ok(guard)
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        // `Flush` drops what is typed but not read, such as the rest of a pasted text: it must not
        // end up, visible, in the shell.
        let _ = tcsetattr(self.terminal, OptionalActions::Flush, &self.before);
    }
}

fn read_line(mut terminal: &File) -> Result<Vec<u8>, TerminalError> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let mut byte = [0];
        match terminal.read(&mut byte) {
            Ok(0) => return Err(TerminalError::Closed),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        match byte[0] {
            b'\n' | b'\r' | CTRL_D => return Ok(line),
            CTRL_C | CTRL_BACKSLASH => return Err(TerminalError::Interrupted),
            CTRL_U => line.clear(),
            key if BACKSPACE.contains(&key) => {
                // One character, which can be several bytes.
                while line.pop().is_some_and(|b| b & 0xc0 == 0x80) {}
            }
            other => line.push(other),
        }
    }
}

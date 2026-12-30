//! Runs a program that changes something for the user, in the user's sight: what it says stands
//! behind the mark of the [`Screen`], so neither its words nor those of the programs that it starts
//! pass for `microbox`'s own.

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::io::ioctl_fionread;

use crate::screen::Screen;
use crate::time::minutes;

/// How often to look what the program says and whether it has ended.
const LOOK: Duration = Duration::from_millis(20);

/// Runs `command` to its end and says whether it succeeded. It gets no stdin. `doing`: what a live
/// line says next to the time, for a program that asks nothing on the terminal itself.
pub(crate) fn run_quoted(
    mut command: Command,
    screen: &Screen,
    doing: Option<&str>,
) -> io::Result<bool> {
    let (says, words) = io::pipe()?;
    let mut child = command
        .stdin(Stdio::null())
        // stdout belongs to the command that the user typed.
        .stdout(words.try_clone()?)
        .stderr(words)
        .spawn()?;
    // It holds the other end of the pipe.
    drop(command);
    let started = Instant::now();
    let mut counted = String::new();
    let mut said = Vec::new();
    loop {
        // Before the look into the pipe: then everything that the program said is in it. Its end is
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
        if let Some(doing) = doing.filter(|_| screen.is_live()) {
            let count = format!("[{}] {doing}", minutes(started.elapsed()));
            // What was said took the place of the last one.
            if more > 0 || count != counted {
                screen.live_line(&count);
                counted = count;
            }
        }
        if more == 0 {
            std::thread::sleep(LOOK);
        }
    }
}

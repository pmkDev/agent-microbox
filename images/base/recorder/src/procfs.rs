//! What `/proc` says about live processes.

use std::collections::HashSet;
use std::fs;

/// Every process that still runs.
pub(crate) fn running() -> std::io::Result<HashSet<u32>> {
    let mut running = HashSet::new();
    for entry in fs::read_dir("/proc")? {
        let name = entry?.file_name();
        if let Some(pid) = name.to_str().and_then(|n| n.parse().ok())
            && alive(pid)
        {
            running.insert(pid);
        }
    }
    Ok(running)
}

/// Whether `pid` still runs. A process whose main thread has ended shows as a zombie, but it is
/// one only when no other thread is left.
fn alive(pid: u32) -> bool {
    let mut missing = 0;
    loop {
        match look(pid) {
            // The kernel is removing the thread it looked at: the process is reaped, or another
            // thread starts a program and becomes the main one. That passes by itself.
            Some(('X', _) | ('Z', 0)) => {}
            // The first look at a process can fail in that same moment, because `/proc` then still
            // knows it under the old thread. Looking again a few times rules that out.
            None if missing < 4 => missing += 1,
            None | Some(('Z', 1)) => return false,
            Some(_) => return true,
        }
    }
}

/// The state letter of `pid`'s main thread and how many threads the process has. In one read: in
/// between two, another thread can take the main one's place.
fn look(pid: u32) -> Option<(char, u32)> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // The program's name in front may hold spaces and brackets.
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    // `num_threads` is field 20, the state field 3.
    Some((state, fields.nth(16)?.parse().ok()?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::process::{Child, Command};
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::programs;

    /// Starts `program`. One at a time: a file that another test's child still has open for
    /// writing cannot be started.
    fn spawn(name: &str, program: &[u8]) -> (Child, PathBuf) {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap();
        let path = std::env::temp_dir().join(format!("microbox-{name}-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new();
        let file = file.write(true).create(true).truncate(true).mode(0o755);
        std::io::Write::write_all(&mut file.open(&path).unwrap(), program).unwrap();
        (Command::new(&path).spawn().unwrap(), path)
    }

    #[test]
    fn a_process_that_starts_a_program_from_another_thread_is_alive_all_the_time() {
        let (mut child, path) = spawn("again", &programs::leaderless_again());
        let looks = 50_000;
        let dead = (0..looks).filter(|_| !super::alive(child.id())).count();
        let ended = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(ended, None);
        assert_eq!(dead, 0, "of {looks} looks");
    }

    #[test]
    fn a_process_is_alive_from_the_first_look_on() {
        // Only the first look at a process can miss it, because `/proc` keeps the entry it found.
        // So every look needs a new process.
        let mut hidden = 0;
        for _ in 0..1_000 {
            let (mut child, path) = spawn("first", &programs::leaderless_again());
            std::thread::sleep(Duration::from_millis(1));
            hidden += u32::from(!super::running().unwrap().contains(&child.id()));
            child.kill().unwrap();
            child.wait().unwrap();
            std::fs::remove_file(&path).unwrap();
        }
        assert_eq!(hidden, 0, "of 1000 processes");
    }

    #[test]
    fn a_process_is_alive_until_its_last_thread_ended() {
        let (mut child, path) = spawn("leaderless", &programs::leaderless());
        std::thread::sleep(Duration::from_millis(500));
        let look = super::look(child.id());
        let alive = super::running().unwrap().contains(&child.id());
        assert_eq!(look, Some(('Z', 2)), "the main thread has ended");
        // Not waited for yet, so what is left at the end is a real zombie.
        std::thread::sleep(Duration::from_secs(3));
        let after = super::running().unwrap().contains(&child.id());
        assert_eq!(child.wait().unwrap().code(), Some(7));
        std::fs::remove_file(&path).unwrap();
        assert!(alive);
        assert!(!after);
    }
}

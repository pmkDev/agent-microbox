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
    match state(pid) {
        None | Some('X') => false,
        Some('Z') => other_threads(pid),
        Some(_) => true,
    }
}

/// The state letter of `pid`.
fn state(pid: u32) -> Option<char> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // The program's name in front may hold spaces and brackets.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.trim_start().chars().next()
}

fn other_threads(pid: u32) -> bool {
    let own = pid.to_string();
    fs::read_dir(format!("/proc/{pid}/task")).is_ok_and(|threads| {
        threads
            .flatten()
            .any(|thread| thread.file_name() != own.as_str())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;
    use std::time::Duration;

    use crate::programs;

    #[test]
    fn a_process_is_alive_until_its_last_thread_ended() {
        let path = std::env::temp_dir().join(format!("microbox-leaderless-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new();
        let file = file.write(true).create(true).truncate(true).mode(0o755);
        std::io::Write::write_all(&mut file.open(&path).unwrap(), &programs::leaderless()).unwrap();
        let mut child = Command::new(&path).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let state = super::state(child.id());
        let alive = super::running().unwrap().contains(&child.id());
        assert_eq!(state, Some('Z'), "the main thread has ended");
        // Not waited for yet, so what is left at the end is a real zombie.
        std::thread::sleep(Duration::from_secs(3));
        let after = super::running().unwrap().contains(&child.id());
        assert_eq!(child.wait().unwrap().code(), Some(7));
        std::fs::remove_file(&path).unwrap();
        assert!(alive);
        assert!(!after);
    }
}

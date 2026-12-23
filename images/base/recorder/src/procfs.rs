//! What `/proc` says about live processes.

use std::fs;

/// The state letter and the parent of `pid`.
fn stat(pid: u32) -> Option<(char, u32)> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // The program's name in front may hold spaces and brackets.
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    Some((fields.next()?.chars().next()?, fields.next()?.parse().ok()?))
}

pub(crate) fn parent_of(pid: u32) -> Option<u32> {
    stat(pid).map(|(_, parent)| parent)
}

/// Whether `pid` still runs; a zombie does not.
pub(crate) fn alive(pid: u32) -> bool {
    stat(pid).is_some_and(|(state, _)| !matches!(state, 'Z' | 'X'))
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
        let stat = super::stat(child.id()).unwrap();
        let alive = super::alive(child.id());
        assert_eq!(stat.0, 'Z', "the main thread has ended");
        // Not waited for yet, so what is left at the end is a real zombie.
        std::thread::sleep(Duration::from_secs(3));
        let after = super::alive(child.id());
        assert_eq!(child.wait().unwrap().code(), Some(7));
        std::fs::remove_file(&path).unwrap();
        assert!(alive);
        assert!(!after);
    }
}

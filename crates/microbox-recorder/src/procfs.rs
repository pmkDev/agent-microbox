//! What `/proc` says about live processes.

use std::fs;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};

/// How long the agent's remaining processes may take to end.
const KILL_PATIENCE: Duration = Duration::from_secs(5);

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

/// Ends every process that does not run as root and returns how many are left. In a box those
/// are the agent's. Repeated, because a process may fork while this looks.
pub(crate) fn end_unprivileged() -> u64 {
    let deadline = Instant::now() + KILL_PATIENCE;
    loop {
        let pids = unprivileged();
        if pids.is_empty() || Instant::now() >= deadline {
            return pids.len() as u64;
        }
        for pid in pids {
            // It may have ended meanwhile.
            let _ = kill_process(pid, Signal::KILL);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn unprivileged() -> Vec<Pid> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        // The owner of the directory can be root for a process that is not dumpable.
        .filter(|&pid| alive(pid) && runs_as(pid).is_some_and(|uid| uid != 0))
        .filter_map(|pid| Pid::from_raw(pid.try_into().ok()?))
        .collect()
}

/// The real user id of `pid`.
fn runs_as(pid: u32) -> Option<u32> {
    let status = fs::read(format!("/proc/{pid}/status")).ok()?;
    String::from_utf8_lossy(&status)
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

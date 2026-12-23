//! What root arranges around the agent before it exists, so that the recording stays true: its
//! processes stay together in one control group and in the box's one pid namespace.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where the runtime mounts the cgroup v2 hierarchy in a box.
const CGROUPS: &str = "/sys/fs/cgroup";
const MAX_PID_NAMESPACES: &str = "/proc/sys/user/max_pid_namespaces";
/// How long the agent's processes may take to end.
const KILL_PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
#[error("cannot {what} ({}): {why}", path.display())]
pub struct AgentError {
    what: &'static str,
    path: PathBuf,
    why: std::io::Error,
}

fn failed<'a>(what: &'static str, path: &'a Path) -> impl Fn(std::io::Error) -> AgentError + 'a {
    move |why| AgentError {
        what,
        path: path.to_owned(),
        why,
    }
}

/// Makes the kernel refuse every new pid namespace, also inside a user namespace of the agent's
/// own; only root can allow them again. The kernel reports a fork with the child's pid *as the
/// parent's namespace sees it*. With one namespace in the box that is the pid all other records
/// use; with more, an agent could name any process it likes as its child.
pub(crate) fn forbid_pid_namespaces() -> Result<(), AgentError> {
    let path = Path::new(MAX_PID_NAMESPACES);
    match fs::write(path, "0") {
        // Without user namespaces the agent, which has no capabilities, can create none.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        written => written.map_err(failed("forbid pid namespaces", path))?,
    }
    let set = fs::read_to_string(path).map_err(failed("read the limit", path))?;
    if set.trim() == "0" {
        Ok(())
    } else {
        let why = std::io::Error::other(format!("the kernel kept {}", set.trim()));
        Err(failed("forbid pid namespaces", path)(why))
    }
}

/// The control group that holds every process the agent's command starts. A process joins its
/// parent's group when it is forked, and only root may move one.
#[derive(Debug)]
pub(crate) struct AgentGroup {
    dir: PathBuf,
}

impl AgentGroup {
    /// Creates the group below this process's own, so the runtime's limits keep applying.
    pub fn create() -> Result<Self, AgentError> {
        let own = own_group()?;
        let dir = own.join("microbox-agent");
        fs::create_dir(&dir).map_err(failed("create the agent's control group", &dir))?;
        Ok(Self { dir })
    }

    /// Runs `start` with this process inside the group, so that a child is in it from its
    /// first instruction on. This process must not have other threads that start processes.
    pub fn start_inside<T>(&self, start: impl FnOnce() -> T) -> Result<T, AgentError> {
        let own = own_group()?;
        join(&self.dir)?;
        let started = start();
        join(&own)?;
        Ok(started)
    }

    /// Ends every process in the group and returns how many are left, normally 0. The kernel
    /// keeps the count: once it says the group is empty, nobody is left who could fork.
    pub fn end(&self) -> Result<u64, AgentError> {
        self.end_within(KILL_PATIENCE)
    }

    fn end_within(&self, patience: Duration) -> Result<u64, AgentError> {
        let deadline = Instant::now() + patience;
        loop {
            let kill = self.dir.join("cgroup.kill");
            fs::write(&kill, "1").map_err(failed("end the agent's processes", &kill))?;
            if !self.populated()? {
                return Ok(0);
            }
            if Instant::now() >= deadline {
                let procs = self.dir.join("cgroup.procs");
                let left = fs::read_to_string(&procs)
                    .map_err(failed("count the agent's processes", &procs))?;
                // The kernel said there is one, even if it is gone from the list by now.
                return Ok((left.lines().count() as u64).max(1));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn populated(&self) -> Result<bool, AgentError> {
        let events = self.dir.join("cgroup.events");
        let text = fs::read_to_string(&events).map_err(failed("read", &events))?;
        // Anything but a clear no counts as yes.
        Ok(!text.lines().any(|line| line == "populated 0"))
    }
}

/// The directory of the group this process is in.
fn own_group() -> Result<PathBuf, AgentError> {
    let path = Path::new("/proc/self/cgroup");
    let text = fs::read_to_string(path).map_err(failed("read the own control group", path))?;
    let own = text
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .ok_or_else(|| {
            let why = std::io::Error::other("the kernel has no cgroup v2");
            failed("read the own control group", path)(why)
        })?;
    Ok(Path::new(CGROUPS).join(own))
}

/// Moves this process into the group `dir`.
fn join(dir: &Path) -> Result<(), AgentError> {
    let procs = dir.join("cgroup.procs");
    fs::write(&procs, "0").map_err(failed("join a control group", &procs))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A directory in place of a control group whose processes do not end: a real one cannot be
    /// made to do that.
    #[test]
    fn processes_that_do_not_end_are_counted() {
        let dir = std::env::temp_dir().join(format!("microbox-agent-group-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let group = AgentGroup { dir: dir.clone() };
        let end = || group.end_within(Duration::from_millis(20));
        fs::write(dir.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        fs::write(dir.join("cgroup.procs"), "12\n13\n").unwrap();
        assert_eq!(end().unwrap(), 2);
        fs::write(dir.join("cgroup.procs"), "").unwrap();
        assert_eq!(end().unwrap(), 1);
        fs::write(dir.join("cgroup.events"), "populated 0\nfrozen 0\n").unwrap();
        assert_eq!(end().unwrap(), 0);
        fs::remove_dir_all(&dir).unwrap();
        assert!(end().is_err());
    }
}

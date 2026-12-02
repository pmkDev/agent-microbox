//! The fixed commands the adapter runs inside a box, and the names and host paths of boxes.
//!
//! Nothing here interpolates a value into a shell script: the agent's task is passed as one
//! argument, the scripts are constants.

use std::path::{Path, PathBuf};

use microbox::{AgentCommand, BoxId, RuntimeError};

/// Every agent command runs through this entrypoint of the microbox images: it trusts the
/// runtime CA and drops to the unprivileged user `agent` (images/README.md).
pub const ENTRYPOINT: &str = "/usr/local/bin/microbox-entrypoint";

/// The guest directory the workspace is copied into and the agent runs in.
pub const WORKSPACE: &str = "/workspace";

/// The level the runtime logs at. Denials appear only as debug lines (ADR-0003).
pub const RUNTIME_LOG_LEVEL: &str = "debug";

const BOX_NAME_PREFIX: &str = "microbox-";

/// A command inside the box: program, arguments, working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
}

/// The agent's task: `<entrypoint> /bin/sh -c <task>` in the workspace.
pub fn agent_command(task: &AgentCommand) -> GuestCommand {
    GuestCommand {
        program: ENTRYPOINT.to_owned(),
        args: vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            task.as_str().to_owned(),
        ],
        cwd: WORKSPACE.to_owned(),
    }
}

/// Copy-in, run as root with the workspace tar archive on stdin (ADR-0009). Keeps the archive
/// as the root-only baseline for the patch, then unpacks it into the workspace for the agent.
const COPY_IN_SCRIPT: &str = "set -eu
umask 077
mkdir -p /var/lib/microbox
cat > /var/lib/microbox/base.tar
umask 022
mkdir -p /workspace
tar -x -f /var/lib/microbox/base.tar -C /workspace
if id agent >/dev/null 2>&1; then chown -R agent:agent /workspace; fi
";

/// Patch collection, run as root after the agent exited (INV-31): `git diff --binary` of the
/// workspace against the baseline archive. The git directory lives outside the workspace and
/// only the repository's own config is read, so nothing the agent wrote configures git; the
/// output is untrusted on the host anyway. Needs git in the image.
const COLLECT_PATCH_SCRIPT: &str = "set -eu
export GIT_DIR=/var/lib/microbox/baseline.git GIT_CONFIG_NOSYSTEM=1 HOME=/var/lib/microbox
export GIT_AUTHOR_NAME=microbox GIT_AUTHOR_EMAIL=microbox@invalid
export GIT_COMMITTER_NAME=microbox GIT_COMMITTER_EMAIL=microbox@invalid
g() { git -c safe.directory='*' -c core.hooksPath=/dev/null -c core.fsmonitor=false \"$@\"; }
rm -rf \"$GIT_DIR\" /var/lib/microbox/base
mkdir -p /var/lib/microbox/base
tar -x -f /var/lib/microbox/base.tar -C /var/lib/microbox/base
g init -q
GIT_WORK_TREE=/var/lib/microbox/base g add -A -f
base=$(g commit-tree -m base \"$(g write-tree)\")
GIT_WORK_TREE=/workspace g add -A
g diff --cached --binary --no-ext-diff --no-textconv --no-color \"$base\"
";

/// The copy-in command; the archive goes to its stdin.
pub fn copy_in_command() -> GuestCommand {
    shell(COPY_IN_SCRIPT)
}

/// The patch collection command; the patch comes from its stdout.
pub fn collect_patch_command() -> GuestCommand {
    shell(COLLECT_PATCH_SCRIPT)
}

fn shell(script: &str) -> GuestCommand {
    GuestCommand {
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), script.to_owned()],
        cwd: "/".to_owned(),
    }
}

/// A fresh sandbox name: `microbox-` and 16 lowercase hex digits.
pub fn new_box_name() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    // RandomState is seeded from the OS per process; the counter and the clock make names of
    // one process distinct. Names need to be unique, not secret.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    hasher.write_u32(std::process::id());
    format!("{BOX_NAME_PREFIX}{:016x}", hasher.finish())
}

/// The sandbox name behind `id`. Only names this adapter hands out are accepted: an id read
/// back from the state directory must not lead to another sandbox or another path.
pub fn box_name(id: &BoxId) -> Result<&str, RuntimeError> {
    let name = id.as_str();
    let valid = name.strip_prefix(BOX_NAME_PREFIX).is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if valid {
        Ok(name)
    } else {
        Err(RuntimeError::new(format!(
            "`{}` is not a box id of this adapter",
            name.escape_debug()
        )))
    }
}

/// The runtime home of the box `name` (a name from [`box_name`]): `<msb home>/mb/<hex>`. Each
/// box gets its own catalog database, sandbox directory and TLS CA there, so that all of it,
/// the secret values the runtime persists included, goes away with the box (INV-23). Kept
/// short because the runtime derives Unix socket paths from it.
pub fn box_home(msb_home: &Path, name: &str) -> PathBuf {
    let hex = name.strip_prefix(BOX_NAME_PREFIX).unwrap_or(name);
    msb_home.join("mb").join(hex)
}

/// The host-side runtime log of the sandbox `name` in its runtime home `home`.
pub fn runtime_log_path(home: &Path, name: &str) -> PathBuf {
    home.join("sandboxes")
        .join(name)
        .join("logs")
        .join("runtime.log")
}

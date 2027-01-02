//! The fixed commands the adapter runs inside a box, and the names and host paths of boxes.
//!
//! Nothing here interpolates a value into a shell script: the agent's task is passed as one
//! argument, the scripts are constants. The one script that is put together, an agent's launcher,
//! has only what a recipe compiled into the CLI says.

use std::path::{Path, PathBuf};

use microbox::{AgentCommand, AgentRecipe, BoxId, CopyIn, RuntimeError, Toolchain};

use crate::plan::HostServicePlan;

/// Every agent command runs through this entrypoint of the microbox images: it trusts the
/// runtime CA and drops to the unprivileged user `agent` (images/README.md).
pub const ENTRYPOINT: &str = "/usr/local/bin/microbox-entrypoint";

/// The guest directory the workspace is copied into and the agent runs in.
pub const WORKSPACE: &str = "/workspace";

/// Every toolchain bundle gets the directory `<name>/<version>` below this one, for itself
/// alone, so any bundles combine (ADR-0013). A bundle is built for this path.
pub const TOOLCHAINS: &str = "/opt/microbox/toolchains";

/// Every agent bundle gets the directory `<name>/<version>` below this one (ADR-0017).
pub const AGENTS: &str = "/opt/microbox/agents";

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

/// The agent's task: `<entrypoint> <program> <arguments>` in the workspace. With a host service the
/// entrypoint gets `--record-processes <port>` first, and the box's process recorder reports
/// every program the agent starts to that service (ADR-0014).
pub fn agent_command(task: &AgentCommand, host_service: Option<&HostServicePlan>) -> GuestCommand {
    as_agent(&[], task, host_service)
}

/// The agent's task in a box with toolchains: as [`agent_command`], with their programs first
/// on `PATH`.
pub fn agent_command_with_toolchains(
    task: &AgentCommand,
    host_service: Option<&HostServicePlan>,
) -> GuestCommand {
    let start = ["/bin/sh", "-c", WITH_TOOLCHAINS_SCRIPT, "sh"];
    as_agent(&start, task, host_service)
}

/// `task` behind the entrypoint and `start`, recorded when there is a host service.
fn as_agent(
    start: &[&str],
    task: &AgentCommand,
    host_service: Option<&HostServicePlan>,
) -> GuestCommand {
    let mut args = Vec::new();
    if let Some(service) = host_service {
        args.extend(["--record-processes".to_owned(), service.port.to_string()]);
    }
    args.extend(start.iter().map(|&arg| arg.to_owned()));
    args.extend_from_slice(task.argv());
    GuestCommand {
        program: ENTRYPOINT.to_owned(),
        args,
        cwd: WORKSPACE.to_owned(),
    }
}

/// Runs its arguments as the task, after putting the toolchains on `PATH`.
const WITH_TOOLCHAINS_SCRIPT: &str = ". /etc/profile.d/microbox-toolchains.sh
exec \"$@\"
";

/// How a toolchain and an agent bundle are unpacked, as root with the gzip tar archive on stdin
/// and the bundle's directory as the first argument. Whatever the archive says, the result
/// belongs to root, only root can write it, and nothing in it is set-id; anything but files,
/// directories and symlinks (a device, for example) fails the copy.
const UNPACK_BUNDLE_SCRIPT: &str = r#"set -eu
umask 022
mkdir -p "$1"
tar -x -z -o -f - -C "$1"
special=$(find "$1" ! -type f ! -type d ! -type l)
[ -z "$special" ] || { echo 'the bundle holds a special file' >&2; exit 1; }
chown -R -h root:root "$1"
chmod -R u-s,g-s,go-w "$1"
"#;

/// Toolchain copy-in, after [`UNPACK_BUNDLE_SCRIPT`] (INV-04, ADR-0013). The profile script puts
/// every toolchain on `PATH`; it is a file so that login shells, which reset `PATH`, read it too.
/// It also reads `etc/microbox-env.sh` of a bundle that has one, for what `PATH` cannot say.
const TOOLCHAIN_PATH_SCRIPT: &str = r#"mkdir -p /etc/profile.d
cat > /etc/profile.d/microbox-toolchains.sh <<'EOF'
for dir in /opt/microbox/toolchains/*/*/bin; do
  case ":$PATH:" in
    *":$dir:"*) ;;
    *) PATH="$dir:$PATH" ;;
  esac
done
export PATH
for dir in /opt/microbox/toolchains/*/*/etc/microbox-env.sh; do
  [ ! -f "$dir" ] || . "$dir"
done
unset dir
EOF
"#;

/// Agent bundle copy-in, after [`UNPACK_BUNDLE_SCRIPT`] (INV-06, ADR-0017): checks that the
/// program `$2` is there, then writes the launcher `$3` with the content `$4` and the settings
/// `$5` with the content `$6`. Both belong to root, and everyone can read them and enter their
/// directories. What the image has in their place goes first: it could be a link that leads
/// elsewhere. A link in place of a directory fails the copy: the agent might own what is there.
const AGENT_FILES_SCRIPT: &str = r#"[ -f "$1/$2" ] && [ -x "$1/$2" ] || { echo "the bundle holds no program $2" >&2; exit 1; }
root_file() {
  dir=$(dirname "$2")
  [ ! -L "$dir" ] || { echo "$dir is a link" >&2; exit 1; }
  install -d -o root -g root -m 0755 "$dir"
  rm -rf "$2"
  printf '%s' "$3" > "$2"
  chown root:root "$2"
  chmod "$1" "$2"
}
root_file 0755 "$3" "$4"
root_file 0644 "$5" "$6"
"#;

/// Packages copy-in, run as root with the tar archive on stdin (INV-05). The host wrote the
/// archive: only files and directories, no set-id bits, no paths that lead elsewhere. The agent
/// owns the result and may change it; it is a copy. It lies outside the workspace, so that it never
/// ends up in the patch.
const COPY_IN_PACKAGES_SCRIPT: &str = "set -eu
umask 022
mkdir -p /opt/microbox/packages
tar -x -o -f - -C /opt/microbox/packages
if id agent >/dev/null 2>&1; then chown -R -h agent:agent /opt/microbox/packages; fi
";

/// The directory of `toolchain` in the box.
pub fn toolchain_dir(toolchain: &Toolchain) -> String {
    format!("{TOOLCHAINS}/{}/{}", toolchain.name(), toolchain.version())
}

/// The directory of an agent bundle in the box.
pub fn agent_dir(recipe: &AgentRecipe) -> String {
    format!("{AGENTS}/{}/{}", recipe.name, recipe.version)
}

/// The script that starts the agent's program with the environment of its recipe. A link to the
/// program would do without one.
fn launcher(recipe: &AgentRecipe) -> String {
    let mut script = String::from("#!/bin/sh\n");
    for (name, value) in recipe.env {
        script.push_str(&format!("export {name}='{value}'\n"));
    }
    script.push_str(&format!(
        "exec '{}/{}' \"$@\"\n",
        agent_dir(recipe),
        recipe.program
    ));
    script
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

/// The copy-in command for `what`; the archive goes to its stdin.
pub fn copy_in_command(what: CopyIn<'_>) -> GuestCommand {
    match what {
        CopyIn::Workspace => shell(COPY_IN_SCRIPT),
        CopyIn::Toolchain(toolchain) => {
            let mut command = shell(&format!("{UNPACK_BUNDLE_SCRIPT}{TOOLCHAIN_PATH_SCRIPT}"));
            command
                .args
                .extend(["sh".to_owned(), toolchain_dir(toolchain)]);
            command
        }
        CopyIn::Agent(recipe) => {
            let mut command = shell(&format!("{UNPACK_BUNDLE_SCRIPT}{AGENT_FILES_SCRIPT}"));
            command.args.extend([
                "sh".to_owned(),
                agent_dir(recipe),
                recipe.program.to_owned(),
                format!("/usr/local/bin/{}", recipe.command),
                launcher(recipe),
                recipe.settings.path.to_owned(),
                recipe.settings.content.to_owned(),
            ]);
            command
        }
        CopyIn::Packages => shell(COPY_IN_PACKAGES_SCRIPT),
    }
}

/// The patch collection command; the patch comes from its stdout.
pub fn collect_patch_command() -> GuestCommand {
    shell(COLLECT_PATCH_SCRIPT)
}

/// The image's login state scan (INV-24), run as root right after start, before copy-in and
/// before the agent runs: one `find` over the root filesystem (other filesystems, `/proc`,
/// `/sys`, `/dev` and the runtime channel `/.msb` excluded) for the files and directories of
/// [`microbox::LOGIN_STATE_FILES`] and [`microbox::LOGIN_STATE_DIRS`], links included, and
/// the account configs of [`microbox::ACCOUNT_CONFIGS`] that hold one of their markers. Prints
/// one absolute path per hit. Built only from those constants, never from run input.
pub fn login_state_command() -> GuestCommand {
    let mut script = String::from(
        "set -u\ncommand -v find >/dev/null || { echo 'find is missing' >&2; exit 3; }\n\
         f() { find / -xdev \\( -path /proc -o -path /sys -o -path /dev -o -path /.msb \\) \
         -prune -o \"$@\"; }\n",
    );
    let mut paths: Vec<String> = microbox::LOGIN_STATE_FILES
        .iter()
        .map(|file| format!("-path '*/{file}'"))
        .collect();
    paths.extend(
        microbox::LOGIN_STATE_DIRS
            .iter()
            .map(|dir| format!("-path '*/{dir}/*'")),
    );
    script.push_str(&format!(
        "f \\( -type f -o -type l \\) \\( {} \\) -print 2>/dev/null\n",
        paths.join(" -o ")
    ));
    for (config, markers) in microbox::ACCOUNT_CONFIGS {
        let patterns: Vec<String> = markers.iter().map(|m| format!("-e '{m}'")).collect();
        script.push_str(&format!(
            "f -type f -name '{config}' -exec grep -l -F {} {{}} + 2>/dev/null\n",
            patterns.join(" ")
        ));
    }
    script.push_str("exit 0\n");
    shell(&script)
}

/// The paths a [`login_state_command`] printed: one per non-empty line, control characters
/// replaced, so guest-chosen names cannot forge output lines or terminal sequences.
pub fn parse_login_state(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect()
        })
        .collect()
}

fn shell(script: &str) -> GuestCommand {
    GuestCommand {
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), script.to_owned()],
        cwd: "/".to_owned(),
    }
}

/// A fresh sandbox name: `microbox-` and 8 lowercase hex digits. That is enough to tell boxes
/// apart that exist at the same time, and more would make every path below [`box_home`] longer.
/// If a name is in use after all, the box does not start: its lock file is there already.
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
    format!("{BOX_NAME_PREFIX}{:08x}", hasher.finish() >> 32)
}

/// The sandbox name behind `id`. Only names this adapter hands out are accepted: an id read
/// back from the state directory must not lead to another sandbox or another path. Up to 0.4.0
/// a name had 16 digits; what such a version left is still cleaned up.
pub fn box_name(id: &BoxId) -> Result<&str, RuntimeError> {
    let name = id.as_str();
    let valid = name.strip_prefix(BOX_NAME_PREFIX).is_some_and(|hex| {
        [8, 16].contains(&hex.len())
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

/// The runtime home of the box `name` (a name from [`box_name`]): `<boxes>/<hex>`. Each
/// box gets its own catalog database, sandbox directory and TLS CA there, so that all of it,
/// the secret values the runtime persists included, goes away with the box (INV-23). Kept
/// short because the runtime derives Unix socket paths from it ([`LONGEST_BOXES_DIR`]).
pub fn box_home(boxes: &Path, name: &str) -> PathBuf {
    let hex = name.strip_prefix(BOX_NAME_PREFIX).unwrap_or(name);
    boxes.join(hex)
}

/// How many bytes the path of the directory of all box homes can have. The longest socket path
/// that the runtime makes from it is `<boxes>/<box>/run/sandboxes/<24 hex digits>/control.sock`,
/// and Linux allows 107 bytes for one.
pub const LONGEST_BOXES_DIR: usize =
    107 - "/01234567/run/sandboxes/0123456789abcdef01234567/control.sock".len();

/// The lock file guarding the runtime home of box `name`: `<boxes>/<hex>.lock`. The
/// adapter creates and locks it before it creates the home and holds it while the box lives in
/// this process ([`microbox::OwnerLock`]).
pub fn box_lock(boxes: &Path, name: &str) -> PathBuf {
    let hex = name.strip_prefix(BOX_NAME_PREFIX).unwrap_or(name);
    boxes.join(format!("{hex}.lock"))
}

/// Boxes whose runtime home (or lock file) exists in `boxes` but whose lock no live
/// process holds: what a killed CLI left behind (INV-23). Only names of this adapter count;
/// anything else in there is ignored. In name order.
pub fn abandoned_boxes(boxes: &Path) -> std::io::Result<Vec<BoxId>> {
    let entries = match std::fs::read_dir(boxes) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names = std::collections::BTreeSet::new();
    for entry in entries {
        let file_name = entry?.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let hex = file_name.strip_suffix(".lock").unwrap_or(file_name);
        let name = format!("{BOX_NAME_PREFIX}{hex}");
        if box_name(&BoxId::new(name.as_str())).is_ok() {
            names.insert(name);
        }
    }
    let mut abandoned = Vec::new();
    for name in names {
        // Claimed only to look; the lock goes again at once. Destroy removes the lock file.
        if microbox::OwnerLock::claim_abandoned(&box_lock(boxes, &name))?.is_some() {
            abandoned.push(BoxId::new(name));
        }
    }
    Ok(abandoned)
}

/// The host-side runtime log of the sandbox `name` in its runtime home `home`.
pub fn runtime_log_path(home: &Path, name: &str) -> PathBuf {
    home.join("sandboxes")
        .join(name)
        .join("logs")
        .join("runtime.log")
}

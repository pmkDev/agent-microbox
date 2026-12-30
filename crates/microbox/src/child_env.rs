//! The environment of every process the CLI starts (git, hooks, keepassxc-cli, secret-tool,
//! cosign, curl, the `install.sh` of an update, the programs of `microbox setup`).
//!
//! Changing the CLI's own environment is `unsafe` in Rust 2024, which this workspace forbids, so a
//! secret read by the `env` provider stays in the process environment. Instead, no child inherits
//! that environment: every child starts from an empty one plus a short allowlist of variables
//! (INV-22). A secret may not be read from an allowlisted variable (rejected at load time), so no
//! child ever sees a loaded value. `secret-tool` alone gets two more, so that it finds the session
//! bus (`secrets::keyring`).

use std::ffi::OsStr;
use std::process::Command;

/// The only variables a child process gets from the CLI's environment.
pub(crate) const ALLOWED: [&str; 6] = ["PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR"];

/// A command for `program` with an empty environment plus those of `keep` (each must be in
/// [`ALLOWED`]) that the CLI's environment has.
pub(crate) fn command_keeping(program: impl AsRef<OsStr>, keep: &[&str]) -> Command {
    with_allowed(
        program,
        keep.iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (*key, value))),
    )
}

/// A command for `program` with an empty environment plus those of `vars` whose name is in
/// [`ALLOWED`]. The one place that clears a child's environment; every child starts here.
pub(crate) fn with_allowed<K, V>(
    program: impl AsRef<OsStr>,
    vars: impl IntoIterator<Item = (K, V)>,
) -> Command
where
    K: AsRef<str>,
    V: AsRef<OsStr>,
{
    let mut cmd = Command::new(program);
    cmd.env_clear();
    for (key, value) in vars {
        if ALLOWED.contains(&key.as_ref()) {
            cmd.env(key.as_ref(), value);
        }
    }
    cmd
}

/// A command for `program` with an empty environment plus the [`ALLOWED`] variables.
pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    command_keeping(program, &ALLOWED)
}

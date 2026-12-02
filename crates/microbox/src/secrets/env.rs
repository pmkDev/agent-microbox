//! The CLI's environment as the `env` provider sees it.
//!
//! Rust 2024 makes changing the process environment `unsafe`, and this workspace forbids
//! `unsafe` code. So the CLI takes a snapshot of its environment once, at start, and the `env`
//! provider removes each value it reads from that snapshot. Every process the secrets module
//! starts gets only the allowlisted variables of the snapshot ([`HostEnv::command`]), never the
//! inherited environment, so no child sees a value read by the `env` provider.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::process::Command;

use super::SecretValue;

/// A snapshot of environment variables. `Debug` shows the names only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostEnv {
    vars: BTreeMap<String, String>,
}

impl HostEnv {
    /// The current process environment. Variables that are not valid Unicode are left out.
    pub fn from_process() -> Self {
        Self::from_vars(std::env::vars())
    }

    /// An environment holding exactly `vars`.
    pub fn from_vars<K: Into<String>, V: Into<String>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            vars: vars
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// Removes `name` and returns its value.
    pub(crate) fn take(&mut self, name: &str) -> Option<SecretValue> {
        self.vars.remove(name).map(SecretValue::new)
    }

    /// A command for `program` with the allowlisted variables (`PATH`, `HOME`, locale, `TMPDIR`)
    /// of this snapshot and nothing inherited.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(
            self.vars
                .iter()
                .filter(|(k, _)| crate::child_env::ALLOWED.contains(&k.as_str())),
        );
        command
    }
}

impl fmt::Debug for HostEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostEnv")
            .field("names", &self.vars.keys().collect::<Vec<_>>())
            .finish()
    }
}

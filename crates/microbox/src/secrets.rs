//! Secrets on the host: providers, placeholders and the redactor (ADR-0006).
//!
//! The policy names secrets by reference only ([`SecretEntry`]). Right before a box starts, the
//! providers turn those references into values ([`SecretProviders::load`]). Each value travels to
//! the runtime in a [`SecretBinding`] together with a per-run placeholder, the only thing the
//! guest ever sees (INV-20). A [`Redactor`] that knows every loaded value filters every event,
//! error message and summary (INV-22). No type here prints a value in its `Debug` output.

mod env;
mod keepassxc;
mod keyring;
mod redactor;
mod terminal;

use std::collections::BTreeMap;
use std::fmt;

use crate::policy::{Hostname, SecretEntry, SecretSource};

pub use env::HostEnv;
pub use keepassxc::{Keepassxc, KeepassxcUnlock};
pub use keyring::Keyring;
pub(crate) use keyring::NoAnswer;
pub use redactor::Redactor;
pub use terminal::{Terminal, TerminalError};

/// Shortest value the CLI accepts. Shorter values could not be redacted without destroying
/// ordinary text.
const MIN_VALUE_LEN: usize = 8;

/// A secret value. Never printed: `Debug` shows `SecretValue(<redacted>)` and there is no
/// `Display`. [`SecretValue::expose`] is the only way to the text.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The real value. Only the runtime adapter and the redactor need it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// One loaded secret as the runtime receives it: the guest-side variable `name` holds
/// `placeholder`; the runtime substitutes `value` for it only in `headers` of requests to `hosts`
/// (INV-20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretBinding {
    pub name: String,
    pub placeholder: String,
    pub value: SecretValue,
    pub hosts: Vec<Hostname>,
    pub headers: Vec<String>,
}

/// The environment the guest sees for `bindings`: each secret's name with its placeholder, never
/// a value (INV-20).
pub fn guest_env(bindings: &[SecretBinding]) -> Vec<(String, String)> {
    bindings
        .iter()
        .map(|b| (b.name.clone(), b.placeholder.clone()))
        .collect()
}

/// A secret could not be loaded. Never carries a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("secret `{name}`: environment variable `{var}` is not set")]
    EnvMissing { name: String, var: String },
    #[error("secret `{name}`: {problem}")]
    BadValue { name: String, problem: String },
    #[error(
        "secret `{name}` references keepassxc, but no KeePassXC database is configured \
         (`--keepassxc-db`)"
    )]
    NoKeepassxcDatabase { name: String },
    #[error("keepassxc: {0}")]
    Keepassxc(String),
    #[error("secret `{name}` in the credential store: {problem}")]
    Keyring { name: String, problem: String },
    #[error(
        "secret `{name}`: microbox does not store the token of a Claude subscription, because \
         Anthropic does not allow that to other programs \
         (https://code.claude.com/docs/en/legal-and-compliance). Let each run ask for it: \
         `microbox run --profile llm-anthropic --secret-source CLAUDE_CODE_OAUTH_TOKEN=prompt`"
    )]
    SubscriptionToken { name: String },
    #[error("cannot ask for secret `{name}`: {problem}")]
    Prompt { name: String, problem: String },
    #[error("`--secret-source` names `{0}`, which the effective policy does not have")]
    UnknownOverride(String),
}

/// Where values come from, as configured on this host for this run.
#[derive(Debug, Clone, Default)]
pub struct SecretProviders {
    /// The CLI's environment. Values read by the `env` provider are removed from it, and
    /// processes the CLI starts get this environment, not the CLI's own (see [`HostEnv`]).
    pub env: HostEnv,
    /// The KeePassXC database, if the user configured one.
    pub keepassxc: Option<Keepassxc>,
    /// The credential store of the desktop.
    pub keyring: Keyring,
    /// Where the user is asked for a value (`prompt`). `None`: nobody is asked in this run.
    pub terminal: Option<Terminal>,
    /// Host-side choice of a different source for a secret the policy defines (e.g. a local
    /// KeePassXC entry instead of the profile's `env`). Hosts, headers and reason stay as the
    /// policy says.
    pub source_overrides: BTreeMap<String, SecretSource>,
}

impl SecretProviders {
    /// Loads the value of every entry, each with a fresh placeholder. KeePassXC is unlocked at
    /// most once, for all its entries together. What asks the user comes last, when everything
    /// else is there.
    pub fn load(&mut self, entries: &[SecretEntry]) -> Result<Vec<SecretBinding>, SecretError> {
        if let Some(name) = self
            .source_overrides
            .keys()
            .find(|name| !entries.iter().any(|e| &e.name == *name))
        {
            return Err(SecretError::UnknownOverride(name.clone()));
        }
        let sources: Vec<&SecretSource> = entries
            .iter()
            .map(|e| self.source_overrides.get(&e.name).unwrap_or(&e.source))
            .collect();

        // Values from the environment first, so no process started below (keepassxc-cli,
        // secret-tool) inherits them.
        let mut env_values: BTreeMap<String, SecretValue> = BTreeMap::new();
        for (entry, source) in entries.iter().zip(&sources) {
            if let SecretSource::Env { var } = source {
                if env_values.contains_key(var) {
                    continue;
                }
                let value = self.env.take(var).ok_or_else(|| SecretError::EnvMissing {
                    name: entry.name.clone(),
                    var: var.clone(),
                })?;
                env_values.insert(var.clone(), value);
            }
        }

        let mut own_values: BTreeMap<&str, SecretValue> = BTreeMap::new();
        let from = |wanted: SecretSource| {
            let all = entries.iter().zip(&sources);
            all.filter(move |(_, source)| ***source == wanted)
                .map(|(entry, _)| entry)
        };
        for entry in from(SecretSource::Keyring) {
            let value = self
                .keyring
                .read(&self.env, &entry.name)
                .map_err(|e| match e {
                    SecretError::Keyring { name, problem } => SecretError::Keyring {
                        name,
                        problem: format!(
                            "{problem}. The sources `prompt` and `env` need no credential store"
                        ),
                    },
                    other => other,
                })?;
            own_values.insert(&entry.name, value);
        }

        let keepassxc_entries: Vec<String> = sources
            .iter()
            .filter_map(|source| match source {
                SecretSource::Keepassxc { entry } => Some(entry.clone()),
                _ => None,
            })
            .collect();
        let mut keepassxc_values: BTreeMap<String, SecretValue> = BTreeMap::new();
        if !keepassxc_entries.is_empty() {
            let Some(keepassxc) = &self.keepassxc else {
                let name = entries
                    .iter()
                    .zip(&sources)
                    .find(|(_, s)| matches!(s, SecretSource::Keepassxc { .. }))
                    .map(|(e, _)| e.name.clone())
                    .unwrap_or_default();
                return Err(SecretError::NoKeepassxcDatabase { name });
            };
            let values = keepassxc.read(&self.env, &keepassxc_entries)?;
            keepassxc_values.extend(keepassxc_entries.into_iter().zip(values));
        }

        for entry in from(SecretSource::Prompt) {
            own_values.insert(&entry.name, self.ask(entry)?);
        }

        let mut bindings = Vec::with_capacity(entries.len());
        for (entry, source) in entries.iter().zip(&sources) {
            let value = match source {
                SecretSource::Env { var } => env_values.get(var),
                SecretSource::Keepassxc { entry } => keepassxc_values.get(entry),
                SecretSource::Keyring | SecretSource::Prompt => own_values.get(&*entry.name),
            }
            .cloned()
            .ok_or_else(|| SecretError::BadValue {
                name: entry.name.clone(),
                problem: "no value was read".to_owned(),
            })?;
            check_value(&entry.name, &value)?;
            bindings.push(SecretBinding {
                name: entry.name.clone(),
                placeholder: placeholder(&entry.name),
                value,
                hosts: entry.hosts.clone(),
                headers: entry.headers.clone(),
            });
        }
        Ok(bindings)
    }

    /// Asks for the value of `entry` on the terminal.
    fn ask(&self, entry: &SecretEntry) -> Result<SecretValue, SecretError> {
        let name = &entry.name;
        let failed = |problem: String| SecretError::Prompt {
            name: name.clone(),
            problem,
        };
        // Nobody can be asked: say what else gives the value.
        let nobody = |why: &str| {
            let stored = if keyring::takes(name) {
                format!("`--secret-source {name}=keyring` or ")
            } else {
                String::new()
            };
            failed(format!(
                "{why}. Another source can give it, for example {stored}`--secret-source \
                 {name}=env`"
            ))
        };
        let terminal = self.terminal.as_ref().ok_or_else(|| {
            nobody("nobody is asked with `--json` or when the variable CI is set")
        })?;
        let hosts: Vec<&str> = entry.hosts.iter().map(Hostname::as_str).collect();
        let question = format!(
            "{name} (sent only to {}, not shown while you type): ",
            hosts.join(", ")
        );
        terminal.ask_hidden(&question).map_err(|e| match e {
            TerminalError::Missing(_) => nobody(&e.to_string()),
            _ => failed(e.to_string()),
        })
    }
}

/// `value` without the line break that `echo` or a text file leaves at its end.
fn without_line_break(value: SecretValue) -> SecretValue {
    let text = value.expose().trim_end_matches(['\n', '\r']);
    if text.len() == value.expose().len() {
        return value;
    }
    SecretValue::new(text)
}

/// A value must be usable in an HTTP header and long enough to redact.
fn check_value(name: &str, value: &SecretValue) -> Result<(), SecretError> {
    let bad = |problem: &str| {
        Err(SecretError::BadValue {
            name: name.to_owned(),
            problem: problem.to_owned(),
        })
    };
    let v = value.expose();
    if v.is_empty() {
        return bad("the value is empty");
    }
    if v.chars().any(char::is_control) {
        return bad("the value contains control characters (e.g. a line break)");
    }
    if v.chars().count() < MIN_VALUE_LEN {
        return bad("the value is too short to be redacted reliably (minimum 8 characters)");
    }
    Ok(())
}

/// A fresh placeholder for `name`: unique per load, unrelated to the value.
fn placeholder(name: &str) -> String {
    use std::hash::{BuildHasher, RandomState};
    // Each RandomState is seeded per thread from the OS and then incremented, so every call
    // yields a different value.
    let random = RandomState::new().hash_one(name);
    format!(
        "microbox-placeholder-{}-{random:016x}",
        name.to_ascii_lowercase()
    )
}

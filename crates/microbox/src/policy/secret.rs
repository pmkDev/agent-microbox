//! Secret entries: references to host-side values, bound to hosts and headers (ADR-0006).

use std::fmt;

use serde::Serialize;

use super::Hostname;

/// Where the host fetches a secret's value from. Never the value itself (INV-21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// An environment variable of the CLI process (`env` or `env:<VAR>`).
    Env { var: String },
    /// The password of an entry in a KeePassXC database (`keepassxc:<entry path>`).
    Keepassxc { entry: String },
}

impl SecretSource {
    /// Parses a `source` reference. `secret` is the secret's name, the default variable of `env`.
    pub fn parse(source: &str, secret: &str) -> Result<Self, String> {
        let reject = |why: &str| Err(format!("secret `{secret}`: `source` {why}"));
        let (provider, reference) = match source.split_once(':') {
            Some((provider, reference)) => (provider, Some(reference)),
            None => (source, None),
        };
        match (provider, reference) {
            ("env", var) if crate::child_env::ALLOWED.contains(&var.unwrap_or(secret)) => reject(
                "must not read a variable that child processes inherit (PATH, HOME, LANG, \
                 LC_ALL, LC_CTYPE, TMPDIR)",
            ),
            ("env", None) => Ok(Self::Env {
                var: secret.to_owned(),
            }),
            ("env", Some(var)) => {
                if is_env_name(var) {
                    Ok(Self::Env {
                        var: var.to_owned(),
                    })
                } else {
                    reject("`env:<VAR>` needs an upper-case variable name (A-Z, 0-9, _)")
                }
            }
            ("keepassxc", Some(entry)) => {
                if entry.trim().is_empty() {
                    reject("`keepassxc:<entry>` needs an entry path")
                } else if entry
                    .chars()
                    .any(|c| c == '"' || c == '\\' || c.is_control())
                {
                    reject(
                        "`keepassxc:<entry>` must not contain quotes, backslashes or control characters",
                    )
                } else {
                    Ok(Self::Keepassxc {
                        entry: entry.to_owned(),
                    })
                }
            }
            _ => reject("must be `env`, `env:<VAR>` or `keepassxc:<entry>`"),
        }
    }
}

impl fmt::Display for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env { var } => write!(f, "env:{var}"),
            Self::Keepassxc { entry } => write!(f, "keepassxc:{entry}"),
        }
    }
}

impl Serialize for SecretSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// One secret the box may use: its name (the guest-side variable that holds the placeholder),
/// where the value comes from, and the hosts and headers it is substituted for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretEntry {
    pub name: String,
    pub source: SecretSource,
    pub hosts: Vec<Hostname>,
    pub headers: Vec<String>,
    pub reason: String,
    /// Where the entry comes from: `profile:<name>` or `project`.
    pub origin: String,
}

/// An environment variable name: `[A-Z_][A-Z0-9_]*`.
pub(super) fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// An HTTP header name (RFC 9110 token).
pub(super) fn is_header_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

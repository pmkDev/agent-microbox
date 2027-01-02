//! Which key Claude Code works with. The kind decides the profile, and a project policy decides
//! neither.

use crate::policy::{ProjectPolicy, SecretSource};
use crate::screen::message;
use crate::secrets::{SecretProviders, Terminal};

use super::ClaudeError;

/// The profiles that open the model's API to Claude Code, one for each kind of key.
pub(crate) const KEY_PROFILES: [&str; 2] = [Kind::ApiKey.profile(), Kind::Subscription.profile()];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A key of the Anthropic API.
    ApiKey,
    /// The token of the user's own Claude subscription. microbox never stores it.
    Subscription,
}

impl Kind {
    /// The name of the secret, which is also the variable it is read from.
    const fn secret(self) -> &'static str {
        match self {
            Self::ApiKey => "ANTHROPIC_API_KEY",
            Self::Subscription => "CLAUDE_CODE_OAUTH_TOKEN",
        }
    }

    const fn profile(self) -> &'static str {
        match self {
            Self::ApiKey => "llm-anthropic-key",
            Self::Subscription => "llm-anthropic",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::ApiKey => "Anthropic API key",
            Self::Subscription => "Claude subscription token",
        }
    }
}

/// The name under which an API key is stored. A subscription token never is.
pub(crate) const STORED_KEY: &str = Kind::ApiKey.secret();

const KINDS: [Kind; 2] = [Kind::ApiKey, Kind::Subscription];

/// The key a run uses, and where its value comes from. Never holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeKey {
    kind: Kind,
    source: SecretSource,
}

impl ClaudeKey {
    /// The first key there is: `ANTHROPIC_API_KEY` in the environment, `CLAUDE_CODE_OAUTH_TOKEN`
    /// in the environment, an API key in the credential store. The first two in the order Claude
    /// Code itself takes them. `Err` says why the credential store gave none.
    pub fn find(secrets: &SecretProviders) -> Result<Self, String> {
        if let Some(key) = Self::in_environment(secrets) {
            return Ok(key);
        }
        // The value is dropped here; the run reads it again when it needs it.
        match secrets.keyring.read(&secrets.env, Kind::ApiKey.secret()) {
            Ok(_) => Ok(Self {
                kind: Kind::ApiKey,
                source: SecretSource::Keyring,
            }),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The key in the environment, which wins over a stored one.
    pub(crate) fn in_environment(secrets: &SecretProviders) -> Option<Self> {
        let kind = KINDS.into_iter().find(|&kind| is_set(secrets, kind))?;
        let var = kind.secret().to_owned();
        Some(Self {
            kind,
            source: SecretSource::Env { var },
        })
    }

    /// Asks which kind of key the user has. The run asks for the key itself, without showing it,
    /// when it needs it. `why`: why the credential store gave none. Only somebody who stored a key
    /// is told that.
    pub(super) fn ask(
        secrets: &SecretProviders,
        terminal: &Terminal,
        why: &str,
    ) -> Result<Self, ClaudeError> {
        let stored = secrets.keyring.has(&secrets.env, STORED_KEY);
        let why = match stored {
            Ok(true) => message("", why, Some(terminal.columns())),
            _ => String::new(),
        };
        let next_time = match stored {
            Ok(_) => "`microbox key store ANTHROPIC_API_KEY` stores it for the next time.",
            Err(_) => {
                "It cannot be stored right now, so each run asks for it. `microbox setup` says \
                 whether this machine can keep one."
            }
        };
        terminal.show(&format!(
            "microbox: Claude Code needs a key, and there is none in the environment.\n\
             {why}\
             \x20 1  I have an Anthropic API key. {next_time}\n\
             \x20 2  I have the token of my Claude subscription, from `claude setup-token`. \
             microbox does not store it.\n"
        ))?;
        let kind = match terminal
            .ask("Which one? You type the key itself later. [1/2, Enter to stop] ")
            .as_deref()
        {
            Ok("1") => Kind::ApiKey,
            Ok("2") => Kind::Subscription,
            _ => return Err(ClaudeError::NoKeyChosen),
        };
        Ok(Self {
            kind,
            source: SecretSource::Prompt,
        })
    }

    /// The profile that goes with the key.
    pub fn profile(&self) -> &'static str {
        self.kind.profile()
    }

    /// The name of the secret in that profile.
    pub(super) fn secret(&self) -> &'static str {
        self.kind.secret()
    }

    pub(super) fn source(&self) -> &SecretSource {
        &self.source
    }

    /// Which key it is and where it comes from, for the user.
    pub(crate) fn describe(&self, secrets: &SecretProviders) -> String {
        let name = self.kind.name();
        let secret = self.secret();
        let from = match self.source {
            SecretSource::Env { .. } => format!("{secret} in the environment"),
            SecretSource::Keyring => format!("{secret} in the credential store"),
            _ => "asked for in a moment".to_owned(),
        };
        let unused = KINDS
            .iter()
            .filter(|&&kind| kind != self.kind && is_set(secrets, kind))
            .map(|kind| format!(" {} is set too and is not used.", kind.secret()));
        format!(
            "key: {name}, {from}; profile {}.{}",
            self.profile(),
            unused.collect::<String>()
        )
    }
}

fn is_set(secrets: &SecretProviders, kind: Kind) -> bool {
    let value = secrets.env.get(kind.secret());
    value.is_some_and(|value| !value.is_empty())
}

/// Refuses a project policy that has a secret of its own for one of the keys: with it, the policy
/// could send the user's key to a host it chose. Which profile a policy names plays no part here.
pub(super) fn leave_keys_alone(policy: &ProjectPolicy) -> Result<(), ClaudeError> {
    let is_key = |name: &str| KINDS.iter().any(|kind| kind.secret() == name);
    let taken = policy.secrets().iter().find(|entry| {
        is_key(&entry.name) || matches!(&entry.source, SecretSource::Env { var } if is_key(var))
    });
    match taken {
        Some(entry) => Err(ClaudeError::KeyInPolicy {
            secret: entry.name.clone(),
        }),
        None => Ok(()),
    }
}

//! Profiles and the effective policy.
//!
//! Walking skeleton: only the built-in `offline` profile exists. Loading profiles from
//! `profiles/*.toml` and merging a project policy from the base commit is ticket 03.

use std::fmt;
use std::str::FromStr;

/// A reviewed policy building block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    /// No egress at all. The default.
    #[default]
    Offline,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Offline => "offline",
        }
    }

    /// The effective policy this profile yields on its own.
    pub fn effective_policy(self) -> EffectivePolicy {
        match self {
            Profile::Offline => EffectivePolicy {
                egress_allow: Vec::new(),
            },
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The name does not match any known profile.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown profile `{0}` (known: offline)")]
pub struct UnknownProfile(pub String);

impl FromStr for Profile {
    type Err = UnknownProfile;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "offline" => Ok(Profile::Offline),
            other => Err(UnknownProfile(other.to_owned())),
        }
    }
}

/// The rules one run is held to. Egress is default-deny: only listed hostnames are reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePolicy {
    /// Allowed egress hostnames. Empty means no egress.
    pub egress_allow: Vec<String>,
}

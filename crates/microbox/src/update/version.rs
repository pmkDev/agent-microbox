//! The version of a release.

use std::fmt;

/// A release `X.Y.Z`, ordered as Semantic Versioning does. Pre-releases do not exist here: the
/// release workflow takes no tag of another form, and nobody is offered one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion([u32; 3]);

impl ReleaseVersion {
    /// Parses exactly three numbers, without leading zeros and without anything around them.
    pub fn parse(text: &str) -> Option<Self> {
        let number = |part: &str| {
            let plain = part.bytes().all(|b| b.is_ascii_digit())
                && !(part.len() > 1 && part.starts_with('0'));
            plain.then(|| part.parse().ok()).flatten()
        };
        let mut parts = text.split('.');
        let version = Self([
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        ]);
        parts.next().is_none().then_some(version)
    }

    /// Where its release notes are.
    pub fn notes(self) -> String {
        format!("{}{self}", super::TAG_PAGE)
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

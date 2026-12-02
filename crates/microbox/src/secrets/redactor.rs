//! The redactor: replaces every known secret value with `[redacted:<NAME>]` (INV-22).

use std::fmt;

use super::{SecretBinding, SecretValue};

/// Knows the loaded secret values of a run and removes them from text. Every event line, error
/// message and summary passes through it before it is written or printed. `Debug` shows the
/// secret names only.
#[derive(Clone, Default)]
pub struct Redactor {
    /// (text to find, replacement), longest first so a value containing another is replaced
    /// whole.
    patterns: Vec<(String, String)>,
}

impl Redactor {
    /// A redactor for the values of `bindings`.
    pub fn new(bindings: &[SecretBinding]) -> Self {
        Self::from_values(bindings.iter().map(|b| (b.name.as_str(), &b.value)))
    }

    /// A redactor for named values.
    pub fn from_values<'a>(values: impl IntoIterator<Item = (&'a str, &'a SecretValue)>) -> Self {
        let mut patterns = Vec::new();
        for (name, value) in values {
            let raw = value.expose();
            if raw.is_empty() {
                continue;
            }
            let replacement = format!("[redacted:{name}]");
            patterns.push((raw.to_owned(), replacement.clone()));
            // The form the value takes inside a JSON string, e.g. in an event line.
            let escaped = serde_json::to_string(raw).unwrap_or_default();
            let escaped = escaped
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or_default();
            if !escaped.is_empty() && escaped != raw {
                patterns.push((escaped.to_owned(), replacement));
            }
        }
        patterns.sort_by_key(|p| std::cmp::Reverse(p.0.len()));
        Self { patterns }
    }

    /// `text` with every known value replaced.
    pub fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (needle, replacement) in &self.patterns {
            if text.contains(needle.as_str()) {
                text = text.replace(needle.as_str(), replacement);
            }
        }
        text
    }

    /// Whether the redactor knows no value at all.
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&str> = self.patterns.iter().map(|(_, r)| r.as_str()).collect();
        names.dedup();
        f.debug_struct("Redactor")
            .field("replaces", &names)
            .finish()
    }
}

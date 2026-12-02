//! Rejects token-shaped strings anywhere in a policy file (INV-21).
//!
//! Config holds secret references, never values. A string that looks like a credential is
//! rejected before the typed schema runs, so neither the value nor a parser error quoting it ever
//! reaches an event or error message.

/// Prefixes of well-known credential formats.
const TOKEN_PREFIXES: [&str; 18] = [
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxa-",
    "xoxb-",
    "xoxp-",
    "xoxs-",
    "AKIA",
    "ASIA",
    "AIza",
];

/// Whether `s` looks like a credential rather than a name, hostname, reference or prose.
pub(super) fn looks_like_token(s: &str) -> bool {
    let s = s.trim();
    if s.contains("-----BEGIN") {
        return true;
    }
    let one_word = !s.chars().any(char::is_whitespace);
    if one_word && s.len() >= 16 {
        // JSON Web Tokens: base64url header, payload and signature separated by dots.
        if s.starts_with("eyJ") && s.matches('.').count() == 2 {
            return true;
        }
        if !s.contains('.') && TOKEN_PREFIXES.iter().any(|p| s.starts_with(p)) {
            return true;
        }
    }
    // Generic high-entropy material: one long segment mixing letters and digits. Names, paths
    // and hostnames consist of short segments.
    s.split(|c: char| matches!(c, '-' | '_' | '/' | '.' | ':') || c.is_whitespace())
        .any(|segment| {
            segment.len() >= 20
                && segment.chars().any(|c| c.is_ascii_digit())
                && segment.chars().any(|c| c.is_ascii_alphabetic())
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '='))
        })
}

/// Walks every key and string value of a parsed TOML document. Returns the dotted path of the
/// first token-shaped string, never the string itself.
pub(super) fn find_token(table: &toml::Table) -> Option<String> {
    fn walk(value: &toml::Value, path: &str) -> Option<String> {
        match value {
            toml::Value::String(s) => looks_like_token(s).then(|| path.to_owned()),
            toml::Value::Array(items) => items
                .iter()
                .enumerate()
                .find_map(|(i, v)| walk(v, &format!("{path}[{i}]"))),
            toml::Value::Table(table) => walk_table(table, path),
            _ => None,
        }
    }
    fn walk_table(table: &toml::Table, prefix: &str) -> Option<String> {
        table.iter().find_map(|(key, value)| {
            if looks_like_token(key) {
                return Some(if prefix.is_empty() {
                    "a key".to_owned()
                } else {
                    format!("a key in `{prefix}`")
                });
            }
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            walk(value, &path)
        })
    }
    walk_table(table, "")
}

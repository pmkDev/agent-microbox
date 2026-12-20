//! Hostname rules: the only kind of egress rule there is (INV-10, INV-14).

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use serde::Serialize;

/// A validated, fully qualified, lowercase hostname. Never a wildcard, IP address, CIDR range,
/// `all` or a runtime rule string such as `allow@dns`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Hostname(String);

impl Hostname {
    /// Validates `s` as a hostname rule. The error explains why the rule is not allowed.
    pub fn parse(s: &str) -> Result<Self, String> {
        let reject = |why: &str| Err(format!("egress rule `{s}` is not allowed: {why}"));
        if s.eq_ignore_ascii_case("all") {
            return reject("egress is default-deny; list each hostname");
        }
        if s.contains('@') {
            // `allow@dns` and similar runtime rule strings; a blanket DNS allow would let any
            // name resolve (INV-14, ADR-0010).
            return reject("runtime rule strings such as `allow@dns` are rejected; list hostnames");
        }
        if s.contains('*') {
            return reject("wildcards are rejected; list each hostname");
        }
        if s.contains('/') {
            return reject("CIDR ranges and paths are rejected; list hostnames");
        }
        if s.parse::<Ipv4Addr>().is_ok() || s.trim_matches(['[', ']']).parse::<Ipv6Addr>().is_ok() {
            return reject("IP addresses are rejected; list hostnames");
        }
        if s.contains(':') {
            return reject("ports and schemes are rejected; give the bare hostname");
        }
        if s.is_empty() || s.len() > 253 {
            return reject("a hostname has 1 to 253 characters");
        }
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            return reject("hostnames are written in lowercase");
        }
        let labels: Vec<&str> = s.split('.').collect();
        if labels.len() < 2 {
            return reject("give a fully qualified hostname such as `api.example.com`");
        }
        for label in &labels {
            let valid = !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-');
            if !valid {
                return reject("each label has 1 to 63 characters of a-z, 0-9 and inner hyphens");
            }
        }
        if labels
            .last()
            .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
        {
            return reject("IP addresses are rejected; list hostnames");
        }
        Ok(Self(s.to_owned()))
    }

    /// Validates `s` as a hostname in a policy file: like [`Hostname::parse`], and never the
    /// runtime's host alias or a name below its domain. The host is reached only through a
    /// profile's host service, never by a hostname rule or a secret binding (ADR-0012).
    pub(super) fn parse_rule(s: &str) -> Result<Self, String> {
        let host = Self::parse(s)?;
        if super::host_service::is_host_alias(host.as_str()) {
            return Err(format!(
                "egress rule `{s}` is not allowed: the host is reached only through a profile's \
                 `[host_service]`, never by a hostname rule or a secret binding (ADR-0012)"
            ));
        }
        Ok(host)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

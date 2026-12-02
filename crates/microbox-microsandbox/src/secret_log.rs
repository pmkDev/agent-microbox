//! Secret violations from the host-side runtime log (ADR-0003, INV-50).
//!
//! microsandbox 0.8.4 logs a placeholder sent where its secret is not bound as a `WARN` line of
//! `microsandbox_network::engine::secrets::handler`, with the fields `action`, `secret_env_var`,
//! `placeholder`, `protocol`, `sni`, `host`, … in this order. Fields from `sni` on are chosen by
//! the guest. A line counts only when everything up to and including the placeholder matches
//! exactly and names a secret of this box with its placeholder; the destination must be a
//! well-formed hostname or IP, otherwise it is reported as `unknown`.

use std::net::IpAddr;

use microbox::{Hostname, SecretViolation};

const PREFIX: &str = "WARN microsandbox_network::engine::secrets::handler: secret violation: \
                      placeholder detected where substitution or passthrough is not permitted \
                      action=";

/// A secret of the box, as the parser needs it: never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRef {
    pub name: String,
    pub placeholder: String,
}

/// The secret violations among `lines`, in order.
pub fn parse_secret_violations(lines: &[String], secrets: &[SecretRef]) -> Vec<SecretViolation> {
    lines
        .iter()
        .filter_map(|line| parse_line(line, secrets))
        .collect()
}

fn parse_line(line: &str, secrets: &[SecretRef]) -> Option<SecretViolation> {
    let (timestamp, rest) = line.split_once(' ')?;
    if !is_timestamp(timestamp) {
        return None;
    }
    let rest = rest.trim_start_matches(' ').strip_prefix(PREFIX)?;
    let (_action, rest) = rest.split_once(" secret_env_var=")?;
    let (name, rest) = rest.split_once(" placeholder=")?;
    let (placeholder, rest) = rest.split_once(" protocol=")?;
    let secret = secrets
        .iter()
        .find(|s| s.name == name && s.placeholder == placeholder)?;
    let (_protocol, rest) = rest.split_once(" sni=")?;
    let (sni, rest) = rest.split_once(" host=")?;
    let host = rest.split(' ').next().unwrap_or_default();
    let destination = destination(sni)
        .or_else(|| destination(host))
        .unwrap_or_else(|| "unknown".to_owned());
    Some(SecretViolation {
        secret: secret.name.clone(),
        destination,
        observed_at: timestamp.to_owned(),
    })
}

fn destination(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    if let Ok(ip) = value.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    Hostname::parse(value).ok().map(|h| h.as_str().to_owned())
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction]Z`, as the runtime writes it.
fn is_timestamp(value: &str) -> bool {
    let Some(value) = value.strip_suffix('Z') else {
        return false;
    };
    let (main, fraction) = value.split_once('.').unwrap_or((value, ""));
    let shape = main.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        10 => b == b'T',
        13 | 16 => b == b':',
        _ => b.is_ascii_digit(),
    });
    shape && main.len() == 19 && fraction.bytes().all(|b| b.is_ascii_digit())
}

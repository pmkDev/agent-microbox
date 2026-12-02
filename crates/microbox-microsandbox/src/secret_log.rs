//! Secret violations from the host-side runtime log (ADR-0003, INV-50).
//!
//! microsandbox 0.8.4 logs a placeholder sent where its secret is not bound as a `WARN` line of
//! `microsandbox_network::engine::secrets::handler`, recorded by the L2 contract test as
//!
//! ```text
//! <ts>  WARN microsandbox_network::engine::secrets::handler: secret violation: placeholder
//! detected where substitution or passthrough is not permitted action=block-and-log
//! secret_env_var=<NAME> placeholder=<placeholder> …
//! ```
//!
//! followed by further fields (`protocol`, `sni`, `host`, … per the 0.8.4 sources; chosen by the
//! guest from `sni` on). For TLS, the runtime then ends the proxy task with
//! `TLS proxy task ended dst=<ip>:<port> guest_dst=… error=secret violation: …`.
//!
//! A line counts only when everything up to and including the placeholder matches exactly and
//! names a secret of this box with its placeholder. The destination is the `sni` field, else the
//! `host` field, else the address of the next proxy task the runtime ended for a secret
//! violation, else `unknown`; it must be a well-formed hostname or IP address.

use std::net::{IpAddr, SocketAddr};

use microbox::{Hostname, SecretViolation};

const PREFIX: &str = "WARN microsandbox_network::engine::secrets::handler: secret violation: \
                      placeholder detected where substitution or passthrough is not permitted \
                      action=";

const TASK_ENDED: &str =
    "DEBUG microsandbox_network::engine::tls::proxy: TLS proxy task ended dst=";

/// A secret of the box, as the parser needs it: never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRef {
    pub name: String,
    pub placeholder: String,
}

/// The secret violations among `lines`, in order.
pub fn parse_secret_violations(lines: &[String], secrets: &[SecretRef]) -> Vec<SecretViolation> {
    let mut claimed = vec![false; lines.len()];
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(warning) = parse_warning(line, secrets) else {
            continue;
        };
        let destination = warning.destination.or_else(|| {
            let (j, ip) = lines
                .iter()
                .enumerate()
                .skip(i + 1)
                .filter(|(j, _)| !claimed[*j])
                .find_map(|(j, l)| task_ended_for_violation(l).map(|ip| (j, ip)))?;
            claimed[j] = true;
            Some(ip.to_string())
        });
        found.push(SecretViolation {
            secret: warning.secret,
            destination: destination.unwrap_or_else(|| "unknown".to_owned()),
            observed_at: warning.observed_at,
        });
    }
    found
}

struct Warning {
    secret: String,
    destination: Option<String>,
    observed_at: String,
}

fn parse_warning(line: &str, secrets: &[SecretRef]) -> Option<Warning> {
    let (timestamp, rest) = line.split_once(' ')?;
    if !is_timestamp(timestamp) {
        return None;
    }
    let rest = rest.trim_start_matches(' ').strip_prefix(PREFIX)?;
    let (_action, rest) = rest.split_once(" secret_env_var=")?;
    let (name, rest) = rest.split_once(" placeholder=")?;
    let (placeholder, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let secret = secrets
        .iter()
        .find(|s| s.name == name && s.placeholder == placeholder)?;
    // The first occurrence of each key wins. Values from `sni` on are guest-chosen; they can at
    // worst name a different destination, which the guest chose anyway.
    let rest = format!(" {rest}");
    let field = |key: &str| {
        let value = rest.split_once(&format!(" {key}="))?.1;
        destination(value.split(' ').next().unwrap_or_default())
    };
    Some(Warning {
        secret: secret.name.clone(),
        destination: field("sni").or_else(|| field("host")),
        observed_at: timestamp.to_owned(),
    })
}

/// The destination address of `TLS proxy task ended dst=<ip>:<port> … error=secret violation…`.
fn task_ended_for_violation(line: &str) -> Option<IpAddr> {
    let (timestamp, rest) = line.split_once(' ')?;
    if !is_timestamp(timestamp) {
        return None;
    }
    let rest = rest.strip_prefix(TASK_ENDED)?;
    let (dst, rest) = rest.split_once(' ')?;
    let dst: SocketAddr = dst.parse().ok()?;
    let (_guest_dst, error) = rest.split_once(" error=")?;
    error.starts_with("secret violation").then_some(dst.ip())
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

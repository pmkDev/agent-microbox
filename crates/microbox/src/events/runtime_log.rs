//! Parser from host-side runtime-log lines to egress events (ADR-0003, INV-50).
//!
//! The runtime (microsandbox 0.8.7) enforces egress and reports what it refused only as
//! debug-level tracing lines in its host-side `runtime.log`. This parser turns the lines it
//! recognises into [`EgressEvent`]s and ignores everything else.
//!
//! Parts of these lines are chosen by the guest (the names it looks up, the SNI it sends, the
//! addresses it connects to). The parser therefore accepts a line only when its whole structure
//! matches a known format exactly, and every guest-chosen value must be a well-formed hostname or
//! socket address. Anything else yields no event: a guest cannot forge an event by planting text
//! in a value. Guest-side logs are never fed to this parser.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

use serde::Serialize;

/// Two identical DNS denial lines closer together than this are one query. microsandbox 0.8.7
/// logs every denied query twice with the same timestamp (0.8.4: a few microseconds apart);
/// separate queries for the same name (A and AAAA, retries) are tens of milliseconds apart.
const DNS_DUPLICATE_WINDOW_MICROS: u64 = 1_000;

const DNS_TARGET: &str = "microsandbox_network::engine::dns::forwarder";
const TCP_TARGET: &str = "microsandbox_network::engine::tcp::proxy";
const DENY_TARGET: &str = "microsandbox_network::engine::tcp::deny";
const TLS_TARGET: &str = "microsandbox_network::engine::tls::proxy";

/// What the runtime refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialKind {
    /// A DNS lookup of a name the policy does not allow (the guest got NXDOMAIN).
    Dns,
    /// A TCP connection (with or without TLS) to a destination the policy does not allow.
    Tcp,
}

impl DenialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DenialKind::Dns => "dns",
            DenialKind::Tcp => "tcp",
        }
    }
}

/// A request the runtime refused and logged. Serialized as the body of a `denial` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Denial {
    pub kind: DenialKind,
    /// Hostname if known (DNS query, SNI, or a name for the IP), otherwise the IP address.
    pub destination: String,
    /// Destination IP of a TCP denial.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<IpAddr>,
    /// Destination port of a TCP denial.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// When the runtime logged it, verbatim from the runtime log (RFC 3339 UTC).
    pub observed_at: String,
}

/// A TLS connection the runtime allowed and intercepted (ADR-0010). Serialized as the body of an
/// `egress_allowed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EgressAllowed {
    /// The allowed hostname (SNI).
    pub destination: String,
    pub ip: IpAddr,
    pub port: u16,
    /// When the runtime logged it, verbatim from the runtime log (RFC 3339 UTC).
    pub observed_at: String,
}

/// One event recognised in the runtime log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressEvent {
    Denial(Denial),
    Allowed(EgressAllowed),
}

/// Turns runtime-log lines into egress events. Keeps the state needed across lines: the IP→name
/// map and the DNS denials that may still get their duplicate line.
#[derive(Debug, Default)]
pub struct RuntimeLogParser {
    names: HashMap<IpAddr, String>,
    /// Name → (date, microsecond of day) of the last DNS denial still waiting for its duplicate.
    unpaired_dns: HashMap<String, (String, u64)>,
}

impl RuntimeLogParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that `ip` was the answer to a DNS lookup of `name`. Later TCP denials that carry
    /// only `ip` get `name` as their destination; earlier events are not renamed.
    ///
    /// Only DNS answers may name an IP, never a guest-chosen SNI. microsandbox 0.8.7 does not log
    /// DNS answers, so today the caller has to supply them (docs/limits.md). A malformed name is
    /// ignored.
    pub fn learn_name(&mut self, ip: IpAddr, name: &str) {
        if let Some(name) = hostname(name) {
            self.names.insert(ip, name.to_owned());
        }
    }

    /// Parses every line, in order, and returns the events they produce.
    pub fn parse_lines<'a>(
        &mut self,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Vec<EgressEvent> {
        lines
            .into_iter()
            .filter_map(|line| self.parse_line(line))
            .collect()
    }

    /// Parses one line. Returns `None` for unrecognised lines and for the runtime's duplicate DNS
    /// denial lines.
    pub fn parse_line(&mut self, line: &str) -> Option<EgressEvent> {
        let line = Line::parse(line)?;
        match line.target {
            DNS_TARGET => self.dns(&line),
            TCP_TARGET => self.tcp(&line),
            DENY_TARGET => tls_denied(&line, "TLS egress denied by default policy sni="),
            TLS_TARGET => tls(&line),
            _ => None,
        }
    }

    /// `TCP egress denied by domain policy dst=<ip>:<port> source="sni"|"cache"` or
    /// `TCP egress denied by strict hostname policy sni="<name>" dst=<ip>:<port>`.
    fn tcp(&self, line: &Line<'_>) -> Option<EgressEvent> {
        let (sni, dst) = if let Some(rest) = line
            .message
            .strip_prefix("TCP egress denied by domain policy dst=")
        {
            let (dst, source) = rest.split_once(' ')?;
            if !matches!(source, "source=\"sni\"" | "source=\"cache\"") {
                return None;
            }
            (None, socket_addr(dst)?)
        } else {
            let rest = line
                .message
                .strip_prefix("TCP egress denied by strict hostname policy sni=\"")?;
            let (sni, dst) = rest.split_once("\" dst=")?;
            (Some(hostname(sni)?), socket_addr(dst)?)
        };
        let destination = match sni {
            Some(name) => name.to_owned(),
            None => self
                .names
                .get(&dst.ip())
                .cloned()
                .unwrap_or_else(|| dst.ip().to_string()),
        };
        Some(EgressEvent::Denial(Denial {
            kind: DenialKind::Tcp,
            destination,
            ip: Some(dst.ip()),
            port: Some(dst.port()),
            observed_at: line.ts.to_owned(),
        }))
    }

    fn dns(&mut self, line: &Line<'_>) -> Option<EgressEvent> {
        let name = line
            .message
            .strip_prefix("DNS query denied by network policy domain=")?;
        let name = hostname(name)?;
        let at = (line.date.to_owned(), line.micros_of_day);
        let duplicate = self.unpaired_dns.get(name).is_some_and(|(date, micros)| {
            *date == at.0 && at.1.abs_diff(*micros) <= DNS_DUPLICATE_WINDOW_MICROS
        });
        if duplicate {
            self.unpaired_dns.remove(name);
            return None;
        }
        self.unpaired_dns.insert(name.to_owned(), at);
        Some(EgressEvent::Denial(Denial {
            kind: DenialKind::Dns,
            destination: name.to_owned(),
            ip: None,
            port: None,
            observed_at: line.ts.to_owned(),
        }))
    }
}

/// `<message><name> dst=<ip>:<port>`: a refused TLS connection, a TCP denial naming the SNI. The
/// runtime has two messages for it: `TLS egress denied by domain policy sni=` when the policy does
/// not allow the SNI, and `TLS egress denied by default policy sni=` when no rule can allow the
/// address, whatever the SNI. Without an SNI it writes the address in its place.
fn tls_denied(line: &Line<'_>, message: &str) -> Option<EgressEvent> {
    let (sni, dst) = line.message.strip_prefix(message)?.split_once(" dst=")?;
    let dst = socket_addr(dst)?;
    let is_address = sni.parse() == Ok(dst.ip());
    let sni = if is_address { sni } else { hostname(sni)? };
    Some(EgressEvent::Denial(Denial {
        kind: DenialKind::Tcp,
        destination: sni.to_owned(),
        ip: Some(dst.ip()),
        port: Some(dst.port()),
        observed_at: line.ts.to_owned(),
    }))
}

/// `TLS intercept sni=<name> dst=<ip>:<port>` followed by further `key=value` fields
/// (0.8.7: `guest_dst=<ip>:<port>`), or a TLS denial ([`tls_denied`]).
fn tls(line: &Line<'_>) -> Option<EgressEvent> {
    if line.message.starts_with("TLS egress denied ") {
        return tls_denied(line, "TLS egress denied by domain policy sni=");
    }
    let rest = line.message.strip_prefix("TLS intercept ")?;
    let mut fields = rest.split(' ');
    let sni = hostname(fields.next()?.strip_prefix("sni=")?)?;
    let dst = socket_addr(fields.next()?.strip_prefix("dst=")?)?;
    let well_formed = |field: &str| {
        field.split_once('=').is_some_and(|(key, value)| {
            !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                && !value.is_empty()
                && !value.contains('"')
        })
    };
    if !fields.all(well_formed) {
        return None;
    }
    Some(EgressEvent::Allowed(EgressAllowed {
        destination: sni.to_owned(),
        ip: dst.ip(),
        port: dst.port(),
        observed_at: line.ts.to_owned(),
    }))
}

/// The fixed structure of a runtime tracing line: `<ts> DEBUG <target>: <message>`.
struct Line<'a> {
    ts: &'a str,
    date: &'a str,
    micros_of_day: u64,
    target: &'a str,
    message: &'a str,
}

impl<'a> Line<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let (ts, rest) = line.split_once(' ')?;
        let (date, micros_of_day) = timestamp(ts)?;
        let rest = rest.strip_prefix("DEBUG ")?;
        let (target, message) = rest.split_once(": ")?;
        Some(Self {
            ts,
            date,
            micros_of_day,
            target,
            message,
        })
    }
}

/// Validates `YYYY-MM-DDTHH:MM:SS.f+Z` (1 to 9 fraction digits) and returns the date and the
/// microsecond of the day.
fn timestamp(ts: &str) -> Option<(&str, u64)> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (date, time) = ts.split_once('T')?;
    let time = time.strip_suffix('Z')?;
    let mut d = date.split('-');
    let (y, m, day) = (d.next()?, d.next()?, d.next()?);
    if d.next().is_some() || y.len() != 4 || m.len() != 2 || day.len() != 2 {
        return None;
    }
    if !(digits(y) && digits(m) && digits(day)) {
        return None;
    }
    let (hms, fraction) = time.split_once('.')?;
    if !digits(fraction) || fraction.len() > 9 {
        return None;
    }
    let mut t = hms.split(':');
    let (h, min, s) = (t.next()?, t.next()?, t.next()?);
    if t.next().is_some() || [h, min, s].iter().any(|p| p.len() != 2 || !digits(p)) {
        return None;
    }
    let num = |p: &str| p.parse::<u64>().ok();
    let (h, min, s) = (num(h)?, num(min)?, num(s)?);
    if h > 23 || min > 59 || s > 60 {
        return None;
    }
    let micros: u64 = format!("{fraction:0<6}")[..6].parse().ok()?;
    Some((date, ((h * 60 + min) * 60 + s) * 1_000_000 + micros))
}

/// `<ipv4>:<port>` or `[<ipv6>]:<port>`.
fn socket_addr(s: &str) -> Option<SocketAddr> {
    s.parse().ok()
}

/// A well-formed DNS hostname: 1 to 253 bytes of letters, digits, `-`, `_` and `.`.
fn hostname(s: &str) -> Option<&str> {
    let ok = !s.is_empty()
        && s.len() <= 253
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then_some(s)
}

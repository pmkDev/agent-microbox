//! The host service: the one typed exception to "hostname rules only" (ADR-0012, INV-10).
//!
//! A profile may open exactly one TCP port on the host's loopback, reached by the box as
//! [`HOST_SERVICE_NAME`]`:<port>`, with TLS terminated by the runtime and the upstream verified
//! against a CA certificate read from a file on the host. The entry names no host, address or
//! range, so no IP, CIDR or wildcard rule becomes possible; a project policy cannot set it
//! (INV-12); no secret can be bound to it, so the runtime substitutes nothing on it.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

/// The name under which a box reaches the host service. The runtime resolves it to its gateway
/// and forwards connections to the host's loopback.
pub const HOST_SERVICE_NAME: &str = "host.microsandbox.internal";

/// The domain of the runtime's host alias: no hostname rule may name it or a name below it.
const HOST_ALIAS_DOMAIN: &str = "microsandbox.internal";

/// Ports a host service may not use, with the reason.
const RESERVED_PORTS: [(u16, &str); 3] = [
    (
        53,
        "a host rule on the DNS port would let every name resolve over TCP (INV-14)",
    ),
    (
        443,
        "it is the port of intercepted HTTPS to allowed hostnames; pick another one",
    ),
    (
        853,
        "a host rule on the DNS-over-TLS port would let every name resolve (INV-14)",
    ),
];

/// One service on the host's loopback that the box may reach (ADR-0012).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostService {
    /// The TCP port, the same on the host's loopback and at [`HOST_SERVICE_NAME`].
    pub port: u16,
    /// The CA the runtime verifies the service's certificate against, for this upstream only.
    pub upstream_ca: UpstreamCa,
    pub reason: String,
    /// Where the entry comes from: `profile:<name>`.
    pub origin: String,
}

/// Where the host reads the host service's CA certificate from. A reference, never the
/// certificate itself; inline PEM is rejected as token-shaped (INV-21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamCa {
    /// A PEM file on the host (`file:<absolute path>`).
    File(PathBuf),
}

impl UpstreamCa {
    /// Parses an `upstream_ca` reference.
    pub fn parse(s: &str) -> Result<Self, String> {
        let reject = |why: &str| Err(format!("host service: `upstream_ca` {why}"));
        let Some(path) = s.strip_prefix("file:") else {
            return reject("must be `file:<absolute path>` of a PEM certificate on the host");
        };
        if path.chars().any(char::is_control) {
            return reject("must not contain control characters");
        }
        let path = Path::new(path);
        if !path.is_absolute() {
            return reject("needs an absolute path (`file:/...`)");
        }
        if path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return reject("must not contain `.` or `..` components");
        }
        Ok(Self::File(path.to_owned()))
    }

    /// The file on the host that holds the certificate.
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path) => path,
        }
    }
}

impl fmt::Display for UpstreamCa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => write!(f, "file:{}", path.display()),
        }
    }
}

impl Serialize for UpstreamCa {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Validates a host service port: 1 to 65535, not a reserved one.
pub(super) fn port(raw: i64) -> Result<u16, String> {
    let port = u16::try_from(raw)
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("host service: `port` {raw} is not a TCP port (1 to 65535)"))?;
    match RESERVED_PORTS.iter().find(|(p, _)| *p == port) {
        Some((_, why)) => Err(format!("host service: port {port} is not allowed: {why}")),
        None => Ok(port),
    }
}

/// Whether `host` is the runtime's host alias or a name below its domain. Such a name is never
/// an egress hostname or a secret host: the host is reached only through [`HostService`].
pub(super) fn is_host_alias(host: &str) -> bool {
    host == HOST_ALIAS_DOMAIN || host.ends_with(&format!(".{HOST_ALIAS_DOMAIN}"))
}

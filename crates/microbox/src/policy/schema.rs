//! The TOML schema of profiles and project policies. Unknown keys are errors (INV-10).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::host_service::{self, HostService, UpstreamCa};
pub(super) use super::limits::RawLimits;
use super::secret::{SecretEntry, SecretSource, is_env_name, is_header_name};
use super::token_shape::find_token;
use super::{AllowEntry, Hostname, PolicyError, ToolchainEntry, invalid};
use crate::hooks::{HookCommand, Hooks};
use crate::toolchain::Toolchain;

/// The keys a `[secrets.<NAME>]` entry may have.
const SECRET_KEYS: [&str; 4] = ["source", "hosts", "headers", "reason"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileFile {
    #[serde(default)]
    pub(super) egress: ProfileEgress,
    pub(super) host_service: Option<RawHostService>,
    #[serde(default)]
    pub(super) secrets: BTreeMap<String, RawSecretEntry>,
    #[serde(default)]
    pub(super) hooks: RawHooks,
    #[serde(default)]
    pub(super) limits: RawLimits,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileEgress {
    #[serde(default)]
    pub(super) allow: Vec<RawAllowEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectFile {
    #[serde(default)]
    pub(super) profiles: Vec<String>,
    #[serde(default)]
    pub(super) egress: ProjectEgress,
    #[serde(default)]
    pub(super) toolchains: BTreeMap<String, RawToolchain>,
    /// Only to reject it with a clear message: a project policy cannot open a host service.
    pub(super) host_service: Option<toml::Value>,
    #[serde(default)]
    pub(super) secrets: BTreeMap<String, RawSecretEntry>,
    #[serde(default)]
    pub(super) hooks: RawHooks,
    #[serde(default)]
    pub(super) limits: RawLimits,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectEgress {
    #[serde(default)]
    pub(super) allow: Vec<RawAllowEntry>,
    #[serde(default)]
    pub(super) exclude: Vec<String>,
}

/// `[toolchains.<name>]`: a version to pick and why; nothing that says where it comes from.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawToolchain {
    version: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAllowEntry {
    host: String,
    reason: Option<String>,
}

/// `[host_service]` of a profile: a port, a CA reference and a reason; no host, address or range.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawHostService {
    port: Option<i64>,
    upstream_ca: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSecretEntry {
    source: Option<String>,
    hosts: Option<Vec<String>>,
    headers: Option<Vec<String>>,
    reason: Option<String>,
}

/// Parses a policy file. Token-shaped strings and secret values are rejected before the typed
/// schema runs, so no parser error can quote them (INV-21).
/// `[hooks]`: one list of hooks per lifecycle event (INV-13).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawHooks {
    #[serde(default)]
    pre_start: Vec<RawHook>,
    #[serde(default)]
    on_violation: Vec<RawHook>,
}

/// One hook: an argv list, never a shell string.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    command: Vec<String>,
}

pub(super) fn parse<T: DeserializeOwned>(origin: &str, text: &str) -> Result<T, PolicyError> {
    let table: toml::Table =
        toml::from_str(text).map_err(|e| invalid(origin, e.to_string().trim_end().to_owned()))?;
    if let Some(path) = find_token(&table) {
        return Err(invalid(
            origin,
            format!(
                "{path} holds a token-shaped string; config holds secret references, never \
                 values (INV-21)"
            ),
        ));
    }
    if let Some(toml::Value::Table(secrets)) = table.get("secrets") {
        for (name, entry) in secrets {
            let toml::Value::Table(entry) = entry else {
                continue;
            };
            if let Some(key) = entry.keys().find(|k| !SECRET_KEYS.contains(&k.as_str())) {
                return Err(invalid(
                    origin,
                    format!(
                        "`secrets.{name}.{key}` is not allowed: config holds secret references \
                         (`source`), never values (INV-21); allowed keys: {}",
                        SECRET_KEYS.join(", ")
                    ),
                ));
            }
        }
    }
    toml::from_str(text).map_err(|e| invalid(origin, e.to_string().trim_end().to_owned()))
}

/// Validates raw secret entries: a reference, at least one host and header, and a reason.
pub(super) fn secret_entries(
    origin: &str,
    entry_origin: &str,
    raw: BTreeMap<String, RawSecretEntry>,
) -> Result<Vec<SecretEntry>, PolicyError> {
    raw.into_iter()
        .map(|(name, entry)| {
            let fail = |m: String| invalid(origin, m);
            if !is_env_name(&name) {
                return Err(fail(format!(
                    "secret name `{name}` must be an upper-case variable name (A-Z, 0-9, _)"
                )));
            }
            let missing = |key: &str| fail(format!("secret `{name}` needs `{key}`"));
            let source = entry.source.ok_or_else(|| missing("source"))?;
            let source = SecretSource::parse(&source, &name).map_err(fail)?;
            let hosts = entry.hosts.ok_or_else(|| missing("hosts"))?;
            if hosts.is_empty() {
                return Err(fail(format!(
                    "secret `{name}` needs at least one entry in `hosts`"
                )));
            }
            let hosts = hosts
                .iter()
                .map(|h| Hostname::parse_rule(h).map_err(fail))
                .collect::<Result<Vec<_>, _>>()?;
            let headers = entry.headers.ok_or_else(|| missing("headers"))?;
            if headers.is_empty() {
                return Err(fail(format!(
                    "secret `{name}` needs at least one entry in `headers`"
                )));
            }
            if let Some(bad) = headers.iter().find(|h| !is_header_name(h)) {
                return Err(fail(format!(
                    "secret `{name}`: `{bad}` is not a valid HTTP header name"
                )));
            }
            let reason = entry.reason.unwrap_or_default().trim().to_owned();
            if reason.is_empty() {
                return Err(fail(format!("secret `{name}` needs a non-empty `reason`")));
            }
            Ok(SecretEntry {
                name,
                source,
                hosts,
                headers,
                reason,
                origin: entry_origin.to_owned(),
            })
        })
        .collect()
}

/// Validates raw allow entries: hostname rules only, each with a non-empty reason (INV-12).
pub(super) fn allow_entries(
    origin: &str,
    entry_origin: &str,
    raw: Vec<RawAllowEntry>,
) -> Result<Vec<AllowEntry>, PolicyError> {
    raw.into_iter()
        .map(|entry| {
            let host = Hostname::parse_rule(&entry.host).map_err(|m| invalid(origin, m))?;
            let reason = entry.reason.unwrap_or_default().trim().to_owned();
            if reason.is_empty() {
                return Err(invalid(
                    origin,
                    format!("allow entry `{host}` needs a non-empty `reason`"),
                ));
            }
            Ok(AllowEntry {
                host,
                reason,
                origin: entry_origin.to_owned(),
            })
        })
        .collect()
}

/// Validates the toolchains a project policy picks, each with a non-empty reason (INV-12).
/// Whether a version exists is decided by the pinned bundles, not here.
pub(super) fn toolchains(
    origin: &str,
    raw: BTreeMap<String, RawToolchain>,
) -> Result<Vec<ToolchainEntry>, PolicyError> {
    raw.into_iter()
        .map(|(name, entry)| {
            let missing = |what: &str| invalid(origin, format!("toolchain `{name}` needs {what}"));
            let version = entry.version.ok_or_else(|| missing("`version`"))?;
            let toolchain = Toolchain::new(&name, &version).map_err(|m| invalid(origin, m))?;
            let reason = entry.reason.unwrap_or_default().trim().to_owned();
            if reason.is_empty() {
                return Err(missing("a non-empty `reason`"));
            }
            Ok(ToolchainEntry {
                toolchain,
                reason: Some(reason),
                origin: "project".to_owned(),
            })
        })
        .collect()
}

/// Validates a profile's host service: a valid port, a CA file reference and a reason (ADR-0012).
pub(super) fn host_service(
    origin: &str,
    entry_origin: &str,
    raw: Option<RawHostService>,
) -> Result<Option<HostService>, PolicyError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let fail = |m: String| invalid(origin, m);
    let port = raw
        .port
        .ok_or_else(|| fail("host service needs `port`".to_owned()))?;
    let port = host_service::port(port).map_err(fail)?;
    let upstream_ca = raw.upstream_ca.ok_or_else(|| {
        fail("host service needs `upstream_ca` (`file:<absolute path>`)".to_owned())
    })?;
    let upstream_ca = UpstreamCa::parse(&upstream_ca).map_err(fail)?;
    let reason = raw.reason.unwrap_or_default().trim().to_owned();
    if reason.is_empty() {
        return Err(fail("host service needs a non-empty `reason`".to_owned()));
    }
    Ok(Some(HostService {
        port,
        upstream_ca,
        reason,
        origin: entry_origin.to_owned(),
    }))
}

/// Validates the configured hooks; `entry_origin` is recorded with each of them.
pub(super) fn hooks(origin: &str, entry_origin: &str, raw: RawHooks) -> Result<Hooks, PolicyError> {
    let validate = |list: Vec<RawHook>| {
        list.into_iter()
            .map(|h| HookCommand::new(h.command, entry_origin).map_err(|m| invalid(origin, m)))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(Hooks::new(
        validate(raw.pre_start)?,
        validate(raw.on_violation)?,
    ))
}

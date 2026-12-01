//! The TOML schema of profiles and project policies. Unknown keys are errors (INV-10).

use serde::Deserialize;
use serde::de::DeserializeOwned;

pub(super) use super::limits::RawLimits;
use super::{AllowEntry, Hostname, PolicyError, invalid};
use crate::hooks::{HookCommand, Hooks};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileFile {
    #[serde(default)]
    pub(super) egress: ProfileEgress,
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAllowEntry {
    host: String,
    reason: Option<String>,
}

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
    toml::from_str(text).map_err(|e| invalid(origin, e.to_string().trim_end().to_owned()))
}

/// Validates raw allow entries: hostname rules only, each with a non-empty reason (INV-12).
pub(super) fn allow_entries(
    origin: &str,
    entry_origin: &str,
    raw: Vec<RawAllowEntry>,
) -> Result<Vec<AllowEntry>, PolicyError> {
    raw.into_iter()
        .map(|entry| {
            let host = Hostname::parse(&entry.host).map_err(|m| invalid(origin, m))?;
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

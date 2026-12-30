//! The `[limits]` section of profiles and the project policy (INV-12, user story 41).
//!
//! Each key sets one limit of [`Limits`], either as a plain value or as
//! `{ value = …, reason = "…" }`. A value above the limit in force before it (the spec default,
//! or what the selected profiles set) needs a non-empty `reason`; narrowing needs none.
//! `parallel_boxes` is a host setting and cannot be set by policy.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{PolicyError, invalid};
use crate::limits::Limits;

/// One limit as written in TOML: a plain value or a value with a reason.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawLimit<T> {
    Plain(T),
    WithReason(RawLimitWithReason<T>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawLimitWithReason<T> {
    value: T,
    reason: Option<String>,
}

/// The `[limits]` table. Unknown keys are errors.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawLimits {
    vcpus: Option<RawLimit<u64>>,
    memory_mib: Option<RawLimit<u64>>,
    disk_mib: Option<RawLimit<u64>>,
    setup: Option<RawLimit<String>>,
    wall_clock: Option<RawLimit<String>>,
    idle: Option<RawLimit<String>>,
    egress_bytes_per_sec: Option<RawLimit<u64>>,
    patch_bytes: Option<RawLimit<u64>>,
    packages_bytes: Option<RawLimit<u64>>,
}

/// A limit a policy may set, in canonical order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LimitName {
    Vcpus,
    MemoryMib,
    DiskMib,
    Setup,
    WallClock,
    Idle,
    EgressBytesPerSec,
    PatchBytes,
    PackagesBytes,
}

impl LimitName {
    fn as_str(self) -> &'static str {
        match self {
            LimitName::Vcpus => "vcpus",
            LimitName::MemoryMib => "memory_mib",
            LimitName::DiskMib => "disk_mib",
            LimitName::Setup => "setup",
            LimitName::WallClock => "wall_clock",
            LimitName::Idle => "idle",
            LimitName::EgressBytesPerSec => "egress_bytes_per_sec",
            LimitName::PatchBytes => "patch_bytes",
            LimitName::PackagesBytes => "packages_bytes",
        }
    }

    /// The limit's value in `limits`, durations in milliseconds.
    fn get(self, limits: &Limits) -> u64 {
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        match self {
            LimitName::Vcpus => u64::from(limits.vcpus),
            LimitName::MemoryMib => limits.memory_mib,
            LimitName::DiskMib => limits.disk_mib,
            LimitName::Setup => ms(limits.setup),
            LimitName::WallClock => ms(limits.wall_clock),
            LimitName::Idle => ms(limits.idle),
            LimitName::EgressBytesPerSec => limits.egress_bytes_per_sec,
            LimitName::PatchBytes => limits.patch_bytes,
            LimitName::PackagesBytes => limits.packages_bytes,
        }
    }

    fn set(self, limits: &mut Limits, value: u64) {
        match self {
            // Parsing rejects vCPU counts beyond u32.
            LimitName::Vcpus => limits.vcpus = u32::try_from(value).unwrap_or(u32::MAX),
            LimitName::MemoryMib => limits.memory_mib = value,
            LimitName::DiskMib => limits.disk_mib = value,
            LimitName::Setup => limits.setup = Duration::from_millis(value),
            LimitName::WallClock => limits.wall_clock = Duration::from_millis(value),
            LimitName::Idle => limits.idle = Duration::from_millis(value),
            LimitName::EgressBytesPerSec => limits.egress_bytes_per_sec = value,
            LimitName::PatchBytes => limits.patch_bytes = value,
            LimitName::PackagesBytes => limits.packages_bytes = value,
        }
    }
}

/// One validated limit setting of a profile or the project policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct LimitSetting {
    #[serde(rename = "limit")]
    name: LimitName,
    /// The value; durations in milliseconds.
    value: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// `profile:<name>` or `project`.
    origin: String,
}

impl LimitSetting {
    /// Name and value for people, beside the one of `without`, the limits that apply without this
    /// setting.
    pub(super) fn describe(&self, without: &Limits) -> String {
        let shown = |value: u64| match self.name {
            LimitName::Setup | LimitName::WallClock | LimitName::Idle => match value {
                ms if ms % 3_600_000 == 0 => format!("{}h", ms / 3_600_000),
                ms if ms % 60_000 == 0 => format!("{}m", ms / 60_000),
                ms => format!("{}s", ms / 1_000),
            },
            _ => value.to_string(),
        };
        format!(
            "{} {} (default {}){}",
            self.name.as_str(),
            shown(self.value),
            shown(self.name.get(without)),
            if self.raises(without) { ", RAISED" } else { "" }
        )
    }

    pub(super) fn raises(&self, without: &Limits) -> bool {
        self.value > self.name.get(without)
    }

    pub(super) fn lowers(&self, without: &Limits) -> bool {
        self.value < self.name.get(without)
    }

    pub(super) fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
}

/// Parses `[limits]`: values must be positive, durations like `90s`, `30m`, `2h`; a given
/// `reason` must not be blank. Whether a reason is required is decided when merging.
pub(super) fn settings(
    origin: &str,
    entry_origin: &str,
    raw: RawLimits,
) -> Result<Vec<LimitSetting>, PolicyError> {
    let mut out = Vec::new();
    let mut push = |name: LimitName, value: u64, reason: Option<String>| {
        if value == 0 {
            return Err(invalid(
                origin,
                format!("limit `{}` must be positive", name.as_str()),
            ));
        }
        let reason = match reason.map(|r| r.trim().to_owned()) {
            Some(r) if r.is_empty() => {
                return Err(invalid(
                    origin,
                    format!("limit `{}` has an empty `reason`", name.as_str()),
                ));
            }
            other => other,
        };
        out.push(LimitSetting {
            name,
            value,
            reason,
            origin: entry_origin.to_owned(),
        });
        Ok(())
    };
    let split = |raw: RawLimit<u64>| match raw {
        RawLimit::Plain(v) => (v, None),
        RawLimit::WithReason(r) => (r.value, r.reason),
    };
    let duration = |name: LimitName, raw: RawLimit<String>| {
        let (text, reason) = match raw {
            RawLimit::Plain(v) => (v, None),
            RawLimit::WithReason(r) => (r.value, r.reason),
        };
        parse_duration_ms(&text)
            .map(|ms| (ms, reason))
            .ok_or_else(|| {
                invalid(
                    origin,
                    format!(
                        "limit `{}`: `{text}` is not a duration like `90s`, `30m` or `2h`",
                        name.as_str()
                    ),
                )
            })
    };

    if let Some(raw) = raw.vcpus {
        let (v, r) = split(raw);
        if u32::try_from(v).is_err() {
            return Err(invalid(origin, "limit `vcpus` is out of range"));
        }
        push(LimitName::Vcpus, v, r)?;
    }
    for (name, raw) in [
        (LimitName::MemoryMib, raw.memory_mib),
        (LimitName::DiskMib, raw.disk_mib),
        (LimitName::EgressBytesPerSec, raw.egress_bytes_per_sec),
        (LimitName::PatchBytes, raw.patch_bytes),
        (LimitName::PackagesBytes, raw.packages_bytes),
    ] {
        if let Some(raw) = raw {
            let (v, r) = split(raw);
            push(name, v, r)?;
        }
    }
    for (name, raw) in [
        (LimitName::Setup, raw.setup),
        (LimitName::WallClock, raw.wall_clock),
        (LimitName::Idle, raw.idle),
    ] {
        if let Some(raw) = raw {
            let (v, r) = duration(name, raw)?;
            push(name, v, r)?;
        }
    }
    out.sort_by_key(|s| s.name);
    Ok(out)
}

fn parse_duration_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    let unit_at = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(unit_at);
    let n: u64 = number.parse().ok()?;
    let factor = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(factor)
}

/// Applies the settings of one layer (a profile or the project policy) onto `current`, the
/// limits in force so far. Raising a limit above `current` needs a reason (INV-12): a project
/// policy cannot undo a profile's narrowing without one. Later settings replace earlier ones in
/// `merged`.
pub(super) fn merge_layer(
    origin: &str,
    current: &mut Limits,
    merged: &mut Vec<LimitSetting>,
    layer: &[LimitSetting],
) -> Result<(), PolicyError> {
    for setting in layer {
        let before = setting.name.get(current);
        if setting.value > before && setting.reason.is_none() {
            return Err(invalid(
                origin,
                format!(
                    "raising limit `{}` above {before} needs a non-empty `reason`",
                    setting.name.as_str()
                ),
            ));
        }
        setting.name.set(current, setting.value);
        merged.retain(|s| s.name != setting.name);
        merged.push(setting.clone());
    }
    merged.sort_by_key(|s| s.name);
    Ok(())
}

/// `base` with every setting applied.
pub(super) fn apply(settings: &[LimitSetting], mut base: Limits) -> Limits {
    for setting in settings {
        setting.name.set(&mut base, setting.value);
    }
    base
}

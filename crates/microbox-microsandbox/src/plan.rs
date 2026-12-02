//! What the adapter asks microsandbox for, derived from a [`BoxSpec`]. Plain data without SDK
//! types, so the translation is testable without KVM; [`crate::sdk`] turns it into SDK calls.

use std::time::Duration;

use microbox::{BootImage, BoxSpec, RuntimeError, SecretValue};

/// How much longer than the wall-clock limit the runtime lets a box live. The host enforces the
/// wall clock itself (INV-40); this is only a backstop for a host that is gone.
pub const LIFETIME_BACKSTOP: Duration = Duration::from_secs(60);

/// One box as microsandbox has to create it.
#[derive(Debug, Clone)]
pub struct BoxPlan {
    /// The sandbox name, also the [`microbox::BoxId`].
    pub name: String,
    /// Image reference to boot: `<repository>@sha256:<hex>` for a verified image, the
    /// `--dev-image` reference otherwise.
    pub image: String,
    /// Hostnames the egress policy allows, as exact domain rules in policy order. Everything
    /// else is denied, DNS included (INV-10, INV-14). Never IP, CIDR or `allow@dns` rules.
    pub allowed_hosts: Vec<String>,
    /// TLS interception: on whenever a hostname is allowed or a secret is bound (INV-15).
    pub tls_intercept: bool,
    pub cpus: u8,
    pub memory_mib: u32,
    pub disk_mib: u32,
    pub egress_bytes_per_sec: u64,
    /// Runtime-side lifetime limit: the wall clock, rounded up to seconds, plus
    /// [`LIFETIME_BACKSTOP`].
    pub max_duration: Duration,
    pub secrets: Vec<SecretPlan>,
    /// The secret-related guest environment: names with placeholders, never values (INV-20).
    pub guest_env: Vec<(String, String)>,
}

/// One secret: the runtime substitutes `value` for `placeholder` only in `headers` of requests
/// to `hosts`. `Debug` never shows the value.
#[derive(Debug, Clone)]
pub struct SecretPlan {
    pub name: String,
    pub placeholder: String,
    pub value: SecretValue,
    pub hosts: Vec<String>,
    pub headers: Vec<String>,
}

impl BoxPlan {
    /// The plan for `spec` under the sandbox name `name`. Limits the runtime cannot express are
    /// refused, never truncated.
    pub fn new(spec: &BoxSpec, name: &str) -> Result<Self, RuntimeError> {
        let limits = &spec.limits;
        let cpus = u8::try_from(limits.vcpus)
            .ok()
            .filter(|&c| c > 0)
            .ok_or_else(|| {
                RuntimeError::new(format!(
                    "vcpus limit {} is outside what microsandbox supports (1..=255)",
                    limits.vcpus
                ))
            })?;
        let memory_mib = mib("memory", limits.memory_mib)?;
        let disk_mib = mib("disk", limits.disk_mib)?;
        let wall_clock_secs = limits
            .wall_clock
            .as_secs()
            .saturating_add(u64::from(limits.wall_clock.subsec_nanos() > 0));
        let max_duration = Duration::from_secs(wall_clock_secs)
            .checked_add(LIFETIME_BACKSTOP)
            .ok_or_else(|| RuntimeError::new("wall-clock limit too large"))?;

        let allowed_hosts: Vec<String> = spec
            .policy
            .egress_allow()
            .iter()
            .map(|entry| entry.host.as_str().to_owned())
            .collect();
        let secrets: Vec<SecretPlan> = spec
            .secrets
            .iter()
            .map(|b| SecretPlan {
                name: b.name.clone(),
                placeholder: b.placeholder.clone(),
                value: b.value.clone(),
                hosts: b.hosts.iter().map(|h| h.as_str().to_owned()).collect(),
                headers: b.headers.clone(),
            })
            .collect();
        let image = match &spec.image {
            BootImage::Verified(image) => image.to_string(),
            BootImage::Dev(reference) => reference.clone(),
        };
        Ok(Self {
            name: name.to_owned(),
            image,
            tls_intercept: !allowed_hosts.is_empty() || !secrets.is_empty(),
            allowed_hosts,
            cpus,
            memory_mib,
            disk_mib,
            egress_bytes_per_sec: limits.egress_bytes_per_sec,
            max_duration,
            guest_env: spec.guest_env(),
            secrets,
        })
    }
}

fn mib(what: &str, value: u64) -> Result<u32, RuntimeError> {
    u32::try_from(value).map_err(|_| {
        RuntimeError::new(format!(
            "{what} limit of {value} MiB is more than microsandbox supports"
        ))
    })
}

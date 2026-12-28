//! What the adapter asks microsandbox for, derived from a [`BoxSpec`]. Plain data without SDK
//! types, so the translation is testable without KVM; [`crate::sdk`] turns it into SDK calls.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use microbox::{BootImage, BoxSpec, ImageArchive, RuntimeError, SecretValue};

/// How much longer than the setup and wall-clock limits together the runtime lets a box live.
/// The host enforces both itself (INV-40); this is only a backstop for a host that is gone.
/// The runtime counts from the VM's boot, the host's wall clock from the agent's start, so the
/// backstop must cover the setup limit too (#24).
pub const LIFETIME_BACKSTOP: Duration = Duration::from_secs(60);

/// The largest host service CA file the adapter accepts.
const MAX_CA_FILE: u64 = 1024 * 1024;

/// One box as microsandbox has to create it.
#[derive(Debug, Clone)]
pub struct BoxPlan {
    /// The sandbox name, also the [`microbox::BoxId`].
    pub name: String,
    /// Image reference to boot: `<repository>@sha256:<hex>` for a verified image, the
    /// `--dev-image` reference otherwise.
    pub image: String,
    /// The checked copy of `image` from the image store. The runtime then boots this one and
    /// downloads nothing (ADR-0015).
    pub image_archive: Option<ImageArchive>,
    /// Hostnames the egress policy allows, as exact domain rules in policy order. Everything
    /// else is denied, DNS included (INV-10, INV-14). Never IP, CIDR or `allow@dns` rules.
    pub allowed_hosts: Vec<String>,
    /// The one port on the host's loopback the box may reach as [`microbox::HOST_SERVICE_NAME`],
    /// if the policy opens a host service (ADR-0012). Never a hostname rule.
    pub host_service: Option<HostServicePlan>,
    /// TLS interception: on whenever a hostname is allowed, a host service is open or a secret
    /// is bound (INV-15).
    pub tls_intercept: bool,
    pub cpus: u8,
    pub memory_mib: u32,
    pub disk_mib: u32,
    pub egress_bytes_per_sec: u64,
    /// Runtime-side lifetime limit, counted from the VM's boot: the setup limit plus the wall
    /// clock, each rounded up to seconds, plus [`LIFETIME_BACKSTOP`].
    pub max_duration: Duration,
    pub secrets: Vec<SecretPlan>,
    /// The secret-related guest environment: names with placeholders, never values (INV-20).
    pub guest_env: Vec<(String, String)>,
}

/// The host service as the runtime has to open it: a host-group TCP allow for `port` only, TLS
/// interception on `port`, and `ca_cert` (a PEM file on the host) trusted for the upstream
/// [`microbox::HOST_SERVICE_NAME`] only (ADR-0012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostServicePlan {
    pub port: u16,
    pub ca_cert: PathBuf,
}

impl HostServicePlan {
    /// Fails unless `ca_cert` holds a PEM certificate and no private key, so that a wrong
    /// reference stops the box start instead of reaching the runtime. Called right before the
    /// box is created.
    pub fn check_ca_file(&self) -> Result<(), RuntimeError> {
        let path = &self.ca_cert;
        let fail = |why: String| {
            RuntimeError::new(format!(
                "host service CA {}: {why} (ADR-0012)",
                path.display()
            ))
        };
        let file = std::fs::File::open(path).map_err(|e| fail(format!("cannot open it: {e}")))?;
        let mut text = String::new();
        file.take(MAX_CA_FILE + 1)
            .read_to_string(&mut text)
            .map_err(|e| fail(format!("cannot read it as text: {e}")))?;
        if text.len() as u64 > MAX_CA_FILE {
            return Err(fail(format!("it is larger than {MAX_CA_FILE} bytes")));
        }
        if text.contains("PRIVATE KEY") {
            return Err(fail(
                "it holds a private key; give the CA certificate only".to_owned(),
            ));
        }
        if !text.contains("-----BEGIN CERTIFICATE-----") {
            return Err(fail("it holds no PEM certificate".to_owned()));
        }
        Ok(())
    }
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
        let secs_up = |d: Duration| d.as_secs().checked_add(u64::from(d.subsec_nanos() > 0));
        let max_duration = secs_up(limits.setup)
            .zip(secs_up(limits.wall_clock))
            .and_then(|(setup, wall)| setup.checked_add(wall))
            .and_then(|secs| Duration::from_secs(secs).checked_add(LIFETIME_BACKSTOP))
            .ok_or_else(|| RuntimeError::new("setup and wall-clock limits too large"))?;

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
        let host_service = spec.policy.host_service().map(|service| HostServicePlan {
            port: service.port,
            ca_cert: service.upstream_ca.path().to_owned(),
        });
        let (image, image_archive) = match &spec.image {
            BootImage::Verified(image) => (image.to_string(), None),
            BootImage::Stored { image, archive } => (image.to_string(), Some(archive.clone())),
            BootImage::Dev(reference) => (reference.clone(), None),
        };
        Ok(Self {
            name: name.to_owned(),
            image,
            image_archive,
            tls_intercept: !allowed_hosts.is_empty()
                || host_service.is_some()
                || !secrets.is_empty(),
            allowed_hosts,
            host_service,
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

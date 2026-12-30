//! Profiles, the project policy and the effective policy of a run (ADR-0004, ADR-0010).
//!
//! Profiles are reviewed TOML files in this repository (`profiles/*.toml`), compiled into the
//! binary. The project policy (`.microbox.toml`) lives in the consuming repository and is read
//! from the base commit object, never from a working tree (INV-11). Both are validated at load
//! time: unknown keys, wildcards, IP and CIDR rules, `all` and `allow@dns` are rejected (INV-10,
//! INV-14), every allow entry needs a `reason` (INV-12). The effective policy enables TLS
//! interception whenever it allows a hostname or a host service (INV-15). Secret entries are
//! references bound to hosts and headers; token-shaped strings anywhere in a policy file are
//! rejected (INV-21). A profile may open one host service, the only egress that is not a
//! hostname rule (ADR-0012); a project policy cannot.

mod approval;
mod base_commit;
mod host;
mod host_service;
mod limits;
mod schema;
mod secret;
mod token_shape;

use std::path::PathBuf;

use serde::Serialize;

pub(crate) use approval::Approval;
pub use approval::{ApprovalError, ApprovedPolicy, PolicyReview};
pub use host::Hostname;
pub use host_service::{HOST_SERVICE_NAME, HostService, UpstreamCa};
pub use secret::{SecretEntry, SecretName, SecretSource};

use crate::hooks::{HookCommand, HookKind, Hooks};
use crate::limits::Limits;
use crate::toolchain::Toolchain;
use limits::LimitSetting;

/// File name of the project policy in a consuming repository.
pub const PROJECT_POLICY_FILE: &str = ".microbox.toml";

/// The profiles compiled into this binary, by name.
const BUILTIN_PROFILES: [(&str, &str); 4] = [
    (
        "offline",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../profiles/offline.toml"
        )),
    ),
    (
        "llm-anthropic",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../profiles/llm-anthropic.toml"
        )),
    ),
    (
        "llm-anthropic-key",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../profiles/llm-anthropic-key.toml"
        )),
    ),
    (
        "amp-forwarder",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../profiles/amp-forwarder.toml"
        )),
    ),
];

/// The profile used when neither the command line nor the project policy selects one.
pub const DEFAULT_PROFILE: &str = "offline";

/// Names of all known profiles.
pub fn profile_names() -> impl Iterator<Item = &'static str> {
    BUILTIN_PROFILES.iter().map(|(name, _)| *name)
}

/// A policy file was rejected, or the project policy could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// A profile or project policy does not satisfy the schema or a load-time rule.
    #[error("{origin}: {message}")]
    Invalid { origin: String, message: String },
    /// A selected profile does not exist.
    #[error(
        "unknown profile `{0}` (known: offline, llm-anthropic, llm-anthropic-key, amp-forwarder)"
    )]
    UnknownProfile(String),
    /// A secret the effective policy references could not be loaded on this host.
    #[error(transparent)]
    Secret(#[from] crate::secrets::SecretError),
    /// The project policy could not be read from the base commit.
    #[error("cannot read {PROJECT_POLICY_FILE} from base commit `{rev}`: {message}")]
    BaseCommit { rev: String, message: String },
}

/// One opened hostname with its justification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AllowEntry {
    pub host: Hostname,
    pub reason: String,
    /// Where the entry comes from: `profile:<name>` or `project`.
    pub origin: String,
}

/// One toolchain of the run (INV-04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainEntry {
    pub toolchain: Toolchain,
    /// Always present in a project policy; the caller of a run gives none.
    pub reason: Option<String>,
    /// Who picked it: `caller` or `project`.
    pub origin: String,
}

impl Serialize for ToolchainEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct View<'a> {
            name: &'a str,
            version: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            reason: &'a Option<String>,
            origin: &'a str,
        }
        View {
            name: self.toolchain.name(),
            version: self.toolchain.version(),
            reason: &self.reason,
            origin: &self.origin,
        }
        .serialize(serializer)
    }
}

/// A reviewed policy building block from `profiles/*.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    name: String,
    egress_allow: Vec<AllowEntry>,
    host_service: Option<HostService>,
    secrets: Vec<SecretEntry>,
    hooks: Hooks,
    limits: Vec<LimitSetting>,
}

impl Profile {
    /// Parses and validates a profile. A limit it raises above the spec default needs a
    /// `reason`.
    pub fn from_toml(name: &str, text: &str) -> Result<Self, PolicyError> {
        let origin = format!("profile `{name}`");
        let file: schema::ProfileFile = schema::parse(&origin, text)?;
        let entry_origin = format!("profile:{name}");
        let egress_allow = schema::allow_entries(&origin, &entry_origin, file.egress.allow)?;
        let host_service = schema::host_service(&origin, &entry_origin, file.host_service)?;
        let secrets = schema::secret_entries(&origin, &entry_origin, file.secrets)?;
        let hooks = schema::hooks(&origin, &entry_origin, file.hooks)?;
        let limits = limits::settings(&origin, &entry_origin, file.limits)?;
        limits::merge_layer(&origin, &mut Limits::default(), &mut Vec::new(), &limits)?;
        Ok(Self {
            name: name.to_owned(),
            egress_allow,
            host_service,
            secrets,
            hooks,
            limits,
        })
    }

    /// A profile compiled into this binary.
    pub fn builtin(name: &str) -> Result<Self, PolicyError> {
        let (name, text) = BUILTIN_PROFILES
            .iter()
            .find(|(n, _)| *n == name)
            .ok_or_else(|| PolicyError::UnknownProfile(name.to_owned()))?;
        Self::from_toml(name, text)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The hooks this profile configures for `kind`.
    pub fn hooks(&self, kind: HookKind) -> &[HookCommand] {
        self.hooks.get(kind)
    }
}

/// The project policy of a consuming repository (`.microbox.toml`).
///
/// It can select profiles, narrow them (`egress.exclude`), add allow entries with a reason and
/// pick toolchains with a reason. It has no way to remove a restriction a profile sets, or to
/// say where a toolchain comes from (INV-12, INV-04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPolicy {
    profiles: Vec<String>,
    toolchains: Vec<ToolchainEntry>,
    egress_allow: Vec<AllowEntry>,
    egress_exclude: Vec<Hostname>,
    secrets: Vec<SecretEntry>,
    hooks: Hooks,
    limits: Vec<LimitSetting>,
    commit: Option<String>,
    /// Where the policy was read from, for error messages.
    origin: String,
}

impl ProjectPolicy {
    /// Parses and validates a project policy.
    pub fn from_toml(text: &str) -> Result<Self, PolicyError> {
        Self::parse(PROJECT_POLICY_FILE, text, None)
    }

    /// Reads the project policy from the base commit object in `base.repo` (INV-11).
    ///
    /// Only git's object database is consulted; the working tree is never read. `Ok(None)` means
    /// the base commit has no project policy.
    pub fn from_base_commit(base: &BaseCommit) -> Result<Option<Self>, PolicyError> {
        base_commit::read_file(base, PROJECT_POLICY_FILE)?
            .map(|(commit, text)| Self::parse_committed(&text, commit))
            .transpose()
    }

    /// `text` as the project policy of `commit`.
    fn parse_committed(text: &str, commit: String) -> Result<Self, PolicyError> {
        let origin = format!("{PROJECT_POLICY_FILE} at {commit}");
        Self::parse(&origin, text, Some(commit))
    }

    fn parse(origin: &str, text: &str, commit: Option<String>) -> Result<Self, PolicyError> {
        let file: schema::ProjectFile = schema::parse(origin, text)?;
        if file.host_service.is_some() {
            return Err(invalid(
                origin,
                "`host_service` is not allowed in a project policy: only a reviewed profile can \
                 open a path to the host (INV-12, ADR-0012)",
            ));
        }
        let egress_allow = schema::allow_entries(origin, "project", file.egress.allow)?;
        let secrets = schema::secret_entries(origin, "project", file.secrets)?;
        let hooks = schema::hooks(origin, "project", file.hooks)?;
        let egress_exclude = file
            .egress
            .exclude
            .iter()
            .map(|h| Hostname::parse_rule(h).map_err(|m| invalid(origin, m)))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(host) = egress_exclude
            .iter()
            .find(|h| egress_allow.iter().any(|e| &e.host == *h))
        {
            return Err(invalid(
                origin,
                format!("`{host}` is both allowed and excluded"),
            ));
        }
        let limits = limits::settings(origin, "project", file.limits)?;
        let toolchains = schema::toolchains(origin, file.toolchains)?;
        Ok(Self {
            profiles: file.profiles,
            toolchains,
            egress_allow,
            egress_exclude,
            secrets,
            hooks,
            limits,
            commit,
            origin: origin.to_owned(),
        })
    }

    /// The secrets of its own, next to those of the profiles.
    pub(crate) fn secrets(&self) -> &[SecretEntry] {
        &self.secrets
    }

    /// The commit this policy was read from, if it came from a base commit.
    pub fn commit(&self) -> Option<&str> {
        self.commit.as_deref()
    }
}

/// Where the base commit of a run lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseCommit {
    /// A directory inside the git repository.
    pub repo: PathBuf,
    /// Any revision that names a commit (`origin/main`, a SHA, ...).
    pub rev: String,
}

/// What the caller asks the policy to be built from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicyRequest {
    /// Profiles selected on the command line.
    pub profiles: Vec<String>,
    /// The base commit to read the project policy from. `None`: no project policy.
    pub base: Option<BaseCommit>,
    /// A project policy that was read and approved already ([`PolicyReview`]). It applies as it
    /// was approved, and nothing is read from `base`.
    pub approved: Option<ApprovedPolicy>,
    /// Toolchains the caller of the run asks for, next to those of the project policy.
    pub toolchains: Vec<Toolchain>,
}

/// The rules one run is held to: profiles merged with the project policy.
///
/// Egress is default-deny: only the listed hostnames (and a profile's host service,
/// ADR-0012) are reachable. Constructed only by
/// [`EffectivePolicy::build`], [`EffectivePolicy::from_profiles`] and [`EffectivePolicy::resolve`],
/// so every entry is validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePolicy {
    profiles: Vec<String>,
    egress_allow: Vec<AllowEntry>,
    host_service: Option<HostService>,
    secrets: Vec<SecretEntry>,
    hooks: Hooks,
    /// Limits set by the profiles and the project policy, the last setting of each limit.
    limits: Vec<LimitSetting>,
    toolchains: Vec<ToolchainEntry>,
    project_policy: Option<ProjectPolicyRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProjectPolicyRef {
    commit: Option<String>,
}

impl EffectivePolicy {
    /// Reads the project policy from the base commit, if any, and merges it with the profiles
    /// and the caller's toolchains.
    pub fn resolve(request: &PolicyRequest) -> Result<Self, PolicyError> {
        let project = match (&request.approved, &request.base) {
            (Some(approved), _) => Some(approved.policy().clone()),
            (None, Some(base)) => ProjectPolicy::from_base_commit(base)?,
            (None, None) => None,
        };
        let mut policy = Self::build(&request.profiles, project.as_ref())?;
        for toolchain in &request.toolchains {
            policy.add_toolchain(toolchain)?;
        }
        Ok(policy)
    }

    /// Adds a toolchain the caller asks for. A box holds one version of a toolchain, so another
    /// version than the one already picked is an error: neither wins silently.
    fn add_toolchain(&mut self, toolchain: &Toolchain) -> Result<(), PolicyError> {
        let picked = self
            .toolchains
            .iter()
            .find(|e| e.toolchain.name() == toolchain.name());
        match picked {
            Some(entry) if entry.toolchain == *toolchain => Ok(()),
            Some(entry) => Err(invalid(
                "toolchains",
                format!(
                    "the caller asks for `{toolchain}`, but `{}` is already picked by: {}",
                    entry.toolchain, entry.origin
                ),
            )),
            None => {
                self.toolchains.push(ToolchainEntry {
                    toolchain: toolchain.clone(),
                    reason: None,
                    origin: "caller".to_owned(),
                });
                Ok(())
            }
        }
    }

    /// Merges the selected profiles (command line first, then the project policy's) with the
    /// project policy. Without any selection the `offline` profile applies.
    pub fn build(
        profiles: &[String],
        project: Option<&ProjectPolicy>,
    ) -> Result<Self, PolicyError> {
        let mut loaded: Vec<Profile> = Vec::new();
        for name in profiles {
            if !loaded.iter().any(|p| &p.name == name) {
                loaded.push(Profile::builtin(name)?);
            }
        }
        Self::from_profiles(loaded, project)
    }

    /// Merges `profiles`, then the built-in profiles the project policy selects, with the
    /// project policy, like [`EffectivePolicy::build`]. Without any profile `offline` applies.
    ///
    /// `run()` only ever uses built-in profiles ([`EffectivePolicy::resolve`]); this exists for
    /// tests that need a profile with other values, such as the adapter's contract test.
    pub fn from_profiles(
        profiles: Vec<Profile>,
        project: Option<&ProjectPolicy>,
    ) -> Result<Self, PolicyError> {
        let mut loaded: Vec<Profile> = Vec::new();
        for profile in profiles {
            if !loaded.iter().any(|p| p.name == profile.name) {
                loaded.push(profile);
            }
        }
        for name in project.into_iter().flat_map(|p| p.profiles.iter()) {
            if !loaded.iter().any(|p| &p.name == name) {
                loaded.push(Profile::builtin(name)?);
            }
        }
        if loaded.is_empty() {
            loaded.push(Profile::builtin(DEFAULT_PROFILE)?);
        }
        let names: Vec<String> = loaded.iter().map(|p| p.name.clone()).collect();

        let mut egress_allow: Vec<AllowEntry> = Vec::new();
        let mut host_service: Option<HostService> = None;
        let mut secrets: Vec<SecretEntry> = Vec::new();
        let mut hooks = Hooks::default();
        let mut current_limits = Limits::default();
        let mut limit_settings = Vec::new();
        for profile in loaded {
            let name = &profile.name;
            if let Some(service) = profile.host_service {
                if let Some(first) = &host_service {
                    return Err(invalid(
                        &format!("profile `{name}`"),
                        format!(
                            "a run has at most one host service, and {} already opens one \
                             (ADR-0012)",
                            first.origin
                        ),
                    ));
                }
                host_service = Some(service);
            }
            hooks.merge(&profile.hooks);
            limits::merge_layer(
                &format!("profile `{name}`"),
                &mut current_limits,
                &mut limit_settings,
                &profile.limits,
            )?;
            for entry in profile.egress_allow {
                if !egress_allow.iter().any(|e| e.host == entry.host) {
                    egress_allow.push(entry);
                }
            }
            for entry in profile.secrets {
                if !secrets.iter().any(|s| s.name == entry.name) {
                    secrets.push(entry);
                }
            }
        }

        if let Some(project) = project {
            limits::merge_layer(
                &project.origin,
                &mut current_limits,
                &mut limit_settings,
                &project.limits,
            )?;
            for host in &project.egress_exclude {
                let before = egress_allow.len();
                egress_allow.retain(|e| &e.host != host);
                if egress_allow.len() == before {
                    return Err(invalid(
                        &project.origin,
                        format!(
                            "`egress.exclude` names `{host}`, which no selected profile allows"
                        ),
                    ));
                }
            }
            for entry in &project.egress_allow {
                if !egress_allow.iter().any(|e| e.host == entry.host) {
                    egress_allow.push(entry.clone());
                }
            }
            // Narrowing egress narrows the profiles' secret bindings with it.
            for secret in &mut secrets {
                secret
                    .hosts
                    .retain(|h| egress_allow.iter().any(|e| &e.host == h));
            }
            secrets.retain(|s| !s.hosts.is_empty());
            for entry in &project.secrets {
                if let Some(existing) = secrets.iter().find(|s| s.name == entry.name) {
                    return Err(invalid(
                        &project.origin,
                        format!(
                            "secret `{}` is already defined by {}; a project policy cannot \
                             redefine it",
                            entry.name, existing.origin
                        ),
                    ));
                }
                if let Some(host) = entry
                    .hosts
                    .iter()
                    .find(|h| !egress_allow.iter().any(|e| &e.host == *h))
                {
                    return Err(invalid(
                        &project.origin,
                        format!(
                            "secret `{}` is bound to `{host}`, which the effective policy does \
                             not allow",
                            entry.name
                        ),
                    ));
                }
                secrets.push(entry.clone());
            }
            hooks.merge(&project.hooks);
        }

        Ok(Self {
            profiles: names,
            egress_allow,
            host_service,
            secrets,
            hooks,
            limits: limit_settings,
            toolchains: project.map(|p| p.toolchains.clone()).unwrap_or_default(),
            project_policy: project.map(|p| ProjectPolicyRef {
                commit: p.commit.clone(),
            }),
        })
    }

    /// Names of the merged profiles, in selection order.
    pub fn profiles(&self) -> &[String] {
        &self.profiles
    }

    /// Allowed egress hostnames with their reasons. Empty means no egress.
    pub fn egress_allow(&self) -> &[AllowEntry] {
        &self.egress_allow
    }

    /// The one service on the host's loopback the box may reach, if a profile opens it
    /// (ADR-0012). No secret is ever bound to it.
    pub fn host_service(&self) -> Option<&HostService> {
        self.host_service.as_ref()
    }

    /// Secret entries of the run: references with their bound hosts and headers, no values.
    pub fn secrets(&self) -> &[SecretEntry] {
        &self.secrets
    }

    /// Whether the runtime intercepts TLS: always when a hostname is allowed or a host service
    /// is open (INV-15, ADR-0010, ADR-0012).
    pub fn tls_interception(&self) -> bool {
        !self.egress_allow.is_empty() || self.host_service.is_some()
    }

    /// The hooks run for `kind`: those of the selected profiles, then the project policy's
    /// (INV-13).
    pub fn hooks(&self, kind: HookKind) -> &[HookCommand] {
        self.hooks.get(kind)
    }

    /// The limits of a run: `base` (the spec defaults in the CLI) with every limit the profiles
    /// and the project policy set. Raises were checked against the spec defaults at load time.
    pub fn limits_over(&self, base: Limits) -> Limits {
        limits::apply(&self.limits, base)
    }

    /// The toolchains of the run, at most one version of each.
    pub fn toolchains(&self) -> &[ToolchainEntry] {
        &self.toolchains
    }

    /// The commit the project policy was read from, if a project policy applies.
    pub fn project_policy_commit(&self) -> Option<&str> {
        self.project_policy.as_ref()?.commit.as_deref()
    }
}

impl Serialize for EffectivePolicy {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct View<'a> {
            profiles: &'a [String],
            project_policy: &'a Option<ProjectPolicyRef>,
            egress_allow: &'a [AllowEntry],
            #[serde(skip_serializing_if = "Option::is_none")]
            host_service: &'a Option<HostService>,
            tls_interception: bool,
            secrets: &'a [SecretEntry],
            #[serde(skip_serializing_if = "Hooks::is_empty")]
            hooks: &'a Hooks,
            #[serde(skip_serializing_if = "<[LimitSetting]>::is_empty")]
            limits: &'a [LimitSetting],
            #[serde(skip_serializing_if = "<[ToolchainEntry]>::is_empty")]
            toolchains: &'a [ToolchainEntry],
        }
        View {
            profiles: &self.profiles,
            project_policy: &self.project_policy,
            egress_allow: &self.egress_allow,
            host_service: &self.host_service,
            tls_interception: self.tls_interception(),
            secrets: &self.secrets,
            hooks: &self.hooks,
            limits: &self.limits,
            toolchains: &self.toolchains,
        }
        .serialize(serializer)
    }
}

fn invalid(origin: &str, message: impl Into<String>) -> PolicyError {
    PolicyError::Invalid {
        origin: origin.to_owned(),
        message: message.into(),
    }
}
